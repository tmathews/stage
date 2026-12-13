//! Plays clips on a skeleton: a crossfading base track plus masked layers.
//!
//! The base track carries the full-body motion. Layers sit on top, each with
//! a weight and optionally limited to one joint's subtree, so a gesture can
//! play over an arm while the base keeps walking.

use std::sync::Arc;

use crate::math::Mat4;

use super::clip::{Clip, ClipBinding};
use super::morph::MorphWeights;
use super::skeleton::{Pose, Skeleton};

/// A clip in play.
#[derive(Clone, Debug)]
struct Track {
    clip: Arc<Clip>,
    binding: ClipBinding,
    time: f32,
    looping: bool,
    fade: f32,
    age: f32,
}

impl Track {
    fn fade_in(&self) -> f32 {
        if self.fade <= 0.0 {
            1.0
        } else {
            (self.age / self.fade).min(1.0)
        }
    }

    fn ended(&self) -> bool {
        !self.looping && self.time >= self.clip.duration
    }
}

/// A stack of tracks, oldest first, each fading in over those below it.
/// Keeping the stack rather than a single previous track makes a crossfade
/// interrupted by another one blend smoothly instead of popping.
#[derive(Clone, Debug, Default)]
struct Mixer {
    tracks: Vec<Track>,
}

impl Mixer {
    fn play(&mut self, skeleton: &Skeleton, clip: &Arc<Clip>, fade: f32, looping: bool) {
        self.tracks.push(Track {
            binding: clip.bind(skeleton),
            clip: clip.clone(),
            time: 0.0,
            looping,
            fade,
            age: 0.0,
        });
    }

    fn update(&mut self, dt: f32) {
        for t in &mut self.tracks {
            t.age += dt;
            t.time += dt;
            let d = t.clip.duration;
            if t.looping && d > 0.0 {
                t.time = t.time.rem_euclid(d);
            } else {
                t.time = t.time.min(d);
            }
        }
        // Tracks beneath a fully faded-in one no longer show.
        if let Some(top) = self.tracks.iter().rposition(|t| t.fade_in() >= 1.0) {
            self.tracks.drain(..top);
        }
    }

    /// Blends every track into `pose`. `fade_out` makes one-shots ease out
    /// over their fade time before ending, which layers want and the base
    /// track does not (it holds the last frame).
    fn apply(&self, pose: &mut Pose, morphs: &mut MorphWeights, fade_out: bool) {
        for t in &self.tracks {
            let mut w = t.fade_in();
            if fade_out && !t.looping && t.fade > 0.0 {
                w = w.min(((t.clip.duration - t.time) / t.fade).clamp(0.0, 1.0));
            }
            if w > 0.0 {
                t.clip.sample(&t.binding, t.time, w, pose);
                t.clip.sample_morphs(t.time, w, morphs);
            }
        }
    }
}

/// A clip track over the base motion, see [`Animator::add_layer`].
#[derive(Clone, Debug)]
pub struct Layer {
    mixer: Mixer,
    mask: Option<Vec<bool>>,
    weight: f32,
    target: f32,
    rate: f32,
}

impl Layer {
    /// The current blend weight over the layers beneath.
    pub fn weight(&self) -> f32 {
        self.weight
    }
}

/// Plays clips on one skeleton and produces its pose, skinning matrices and
/// morph weights.
#[derive(Clone, Debug)]
pub struct Animator {
    skeleton: Skeleton,
    base: Mixer,
    layers: Vec<Layer>,
    pose: Pose,
    scratch: Pose,
    morphs: MorphWeights,
    layer_morphs: MorphWeights,
}

impl Animator {
    /// Starts at the rest pose. The skeleton is copied, so the animator can
    /// live apart from the model it came from.
    pub fn new(skeleton: &Skeleton) -> Self {
        let pose = skeleton.rest_pose();
        Self {
            skeleton: skeleton.clone(),
            base: Mixer::default(),
            layers: Vec::new(),
            scratch: pose.clone(),
            pose,
            morphs: MorphWeights::new(),
            layer_morphs: MorphWeights::new(),
        }
    }

    pub fn skeleton(&self) -> &Skeleton {
        &self.skeleton
    }

    /// Loops `clip` on the base track, crossfading from what played over
    /// `fade` seconds.
    pub fn play(&mut self, clip: &Arc<Clip>, fade: f32) {
        self.base.play(&self.skeleton, clip, fade, true);
    }

    /// Plays `clip` once on the base track, then holds its last frame.
    pub fn play_once(&mut self, clip: &Arc<Clip>, fade: f32) {
        self.base.play(&self.skeleton, clip, fade, false);
    }

    /// The newest base clip and its time in seconds.
    pub fn current(&self) -> Option<(&Clip, f32)> {
        self.base.tracks.last().map(|t| (&*t.clip, t.time))
    }

    /// Whether the newest base clip is a one-shot that has reached its end.
    pub fn finished(&self) -> bool {
        self.base.tracks.last().is_some_and(Track::ended)
    }

    /// Adds a layer above the existing ones and returns its index. With
    /// `mask_root`, the layer moves only that joint and its descendants; an
    /// unknown name is an error so a typo does not silently move the whole
    /// body.
    pub fn add_layer(&mut self, mask_root: Option<&str>, weight: f32) -> Result<usize, String> {
        let mask = match mask_root {
            Some(name) => {
                let root = self
                    .skeleton
                    .find(name)
                    .ok_or_else(|| format!("no joint named {name:?}"))?;
                Some(self.skeleton.subtree(root))
            }
            None => None,
        };
        self.layers.push(Layer {
            mixer: Mixer::default(),
            mask,
            weight,
            target: weight,
            rate: 0.0,
        });
        Ok(self.layers.len() - 1)
    }

    pub fn layer(&self, layer: usize) -> &Layer {
        &self.layers[layer]
    }

    /// Loops `clip` on a layer, crossfading within it.
    pub fn play_layer(&mut self, layer: usize, clip: &Arc<Clip>, fade: f32) {
        self.layers[layer]
            .mixer
            .play(&self.skeleton, clip, fade, true);
    }

    /// Plays `clip` once on a layer. It fades in and out over `fade`
    /// seconds, so the joints return to the motion beneath.
    pub fn play_layer_once(&mut self, layer: usize, clip: &Arc<Clip>, fade: f32) {
        self.layers[layer]
            .mixer
            .play(&self.skeleton, clip, fade, false);
    }

    /// Moves a layer's weight to `weight` over `seconds`.
    pub fn fade_layer(&mut self, layer: usize, weight: f32, seconds: f32) {
        let l = &mut self.layers[layer];
        l.target = weight;
        if seconds <= 0.0 {
            l.weight = weight;
            l.rate = 0.0;
        } else {
            l.rate = (weight - l.weight).abs() / seconds;
        }
    }

    /// Advances time by `dt` seconds and re-evaluates the pose.
    pub fn update(&mut self, dt: f32) {
        self.base.update(dt);
        for l in &mut self.layers {
            l.mixer.update(dt);
            l.mixer.tracks.retain(|t| !t.ended());
            let step = l.rate * dt;
            l.weight = if l.weight < l.target {
                (l.weight + step).min(l.target)
            } else {
                (l.weight - step).max(l.target)
            };
        }
        self.evaluate();
    }

    fn evaluate(&mut self) {
        for (p, j) in self.pose.joints.iter_mut().zip(self.skeleton.joints()) {
            *p = j.rest;
        }
        self.morphs.clear();
        self.base.apply(&mut self.pose, &mut self.morphs, false);

        for l in &self.layers {
            if l.weight <= 0.0 || l.mixer.tracks.is_empty() {
                continue;
            }
            self.scratch.joints.clone_from(&self.pose.joints);
            self.layer_morphs.clone_from(&self.morphs);
            l.mixer
                .apply(&mut self.scratch, &mut self.layer_morphs, true);
            for (i, (p, s)) in self
                .pose
                .joints
                .iter_mut()
                .zip(&self.scratch.joints)
                .enumerate()
            {
                if l.mask.as_ref().is_none_or(|m| m[i]) {
                    *p = p.lerp(s, l.weight);
                }
            }
            for (name, w) in self.layer_morphs.iter() {
                self.morphs.blend(name, w, l.weight);
            }
        }
    }

    /// The evaluated local pose.
    pub fn pose(&self) -> &Pose {
        &self.pose
    }

    /// The evaluated morph weights, by target name.
    pub fn morph_weights(&self) -> &MorphWeights {
        &self.morphs
    }

    /// Fills `out` with one skinning matrix per joint.
    pub fn skinning_matrices(&self, out: &mut Vec<Mat4>) {
        out.resize(self.skeleton.len(), Mat4::IDENTITY);
        self.skeleton.skinning_matrices(&self.pose, out);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::math::Vec3;
    use crate::model::clip::{Channel, Interpolation, Keys};
    use crate::model::skeleton::{Joint, Transform};

    fn rig() -> Skeleton {
        let j = |name: &str, parent| Joint {
            name: name.into(),
            parent,
            rest: Transform::IDENTITY,
            inverse_bind: Mat4::IDENTITY,
        };
        let joints = vec![
            j("root", None),
            j("arm", Some(0)),
            j("hand", Some(1)),
            j("leg", Some(0)),
        ];
        Skeleton::new("rig", joints).unwrap().0
    }

    /// A clip that holds every listed joint at `offset`.
    fn hold(joints: &[&str], offset: Vec3, duration: f32) -> Arc<Clip> {
        let channels = joints
            .iter()
            .map(|j| Channel {
                joint: (*j).into(),
                interpolation: Interpolation::Step,
                times: vec![0.0, duration],
                keys: Keys::Translation(vec![offset, offset]),
            })
            .collect();
        let mut c = Clip {
            name: "hold".into(),
            channels,
            ..Clip::default()
        };
        c.update_duration();
        Arc::new(c)
    }

    fn x(a: &Animator, joint: &str) -> f32 {
        a.pose().joints[a.skeleton().find(joint).unwrap()]
            .translation
            .x
    }

    #[test]
    fn crossfade_weights_ramp_linearly() {
        let all = ["root", "arm", "hand", "leg"];
        let a = hold(&all, Vec3::X * 0.0, 10.0);
        let b = hold(&all, Vec3::X * 4.0, 10.0);
        let mut anim = Animator::new(&rig());
        anim.play(&a, 0.0);
        anim.update(0.1);
        assert_eq!(x(&anim, "arm"), 0.0);
        anim.play(&b, 1.0);
        anim.update(0.25);
        assert!((x(&anim, "arm") - 1.0).abs() < 1e-5, "{}", x(&anim, "arm"));
        anim.update(0.5);
        assert!((x(&anim, "arm") - 3.0).abs() < 1e-5);
        anim.update(0.5);
        assert_eq!(x(&anim, "arm"), 4.0);
        // The faded-out track is dropped once covered.
        assert_eq!(anim.base.tracks.len(), 1);
    }

    #[test]
    fn one_shot_holds_and_reports_finished() {
        let mut anim = Animator::new(&rig());
        anim.play_once(&hold(&["arm"], Vec3::X, 1.0), 0.0);
        anim.update(0.5);
        assert!(!anim.finished());
        anim.update(2.0);
        assert!(anim.finished());
        assert_eq!(anim.current().unwrap().1, 1.0);
        assert_eq!(x(&anim, "arm"), 1.0);
    }

    #[test]
    fn looping_wraps_time() {
        let mut anim = Animator::new(&rig());
        anim.play(&hold(&["arm"], Vec3::X, 1.0), 0.0);
        anim.update(2.5);
        assert!((anim.current().unwrap().1 - 0.5).abs() < 1e-5);
    }

    #[test]
    fn masked_layer_moves_only_its_subtree() {
        let all = ["root", "arm", "hand", "leg"];
        let mut anim = Animator::new(&rig());
        anim.play(&hold(&all, Vec3::X, 10.0), 0.0);
        let arm = anim.add_layer(Some("arm"), 0.5).unwrap();
        anim.play_layer(arm, &hold(&all, Vec3::X * 3.0, 10.0), 0.0);
        anim.update(0.1);
        assert_eq!(x(&anim, "root"), 1.0);
        assert_eq!(x(&anim, "leg"), 1.0);
        assert_eq!(x(&anim, "arm"), 2.0);
        assert_eq!(x(&anim, "hand"), 2.0);

        anim.fade_layer(arm, 0.0, 1.0);
        anim.update(0.5);
        assert!((anim.layer(arm).weight() - 0.25).abs() < 1e-6);
        anim.update(0.5);
        assert_eq!(anim.layer(arm).weight(), 0.0);
        assert_eq!(x(&anim, "arm"), 1.0);
        assert!(anim.add_layer(Some("wing"), 1.0).is_err());
    }

    #[test]
    fn layer_one_shot_returns_to_base() {
        let mut anim = Animator::new(&rig());
        anim.play(&hold(&["arm"], Vec3::X, 10.0), 0.0);
        let l = anim.add_layer(None, 1.0).unwrap();
        anim.play_layer_once(l, &hold(&["arm"], Vec3::X * 5.0, 2.0), 0.5);
        anim.update(1.0);
        assert_eq!(x(&anim, "arm"), 5.0);
        // A quarter second from the end, half faded out.
        anim.update(0.75);
        assert!((x(&anim, "arm") - 3.0).abs() < 1e-4, "{}", x(&anim, "arm"));
        anim.update(1.0);
        assert_eq!(x(&anim, "arm"), 1.0);
    }
}
