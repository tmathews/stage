//! Animation clips: keyframed joint transforms and morph weights, bound to a
//! skeleton by joint name.
//!
//! Binding by name rather than node index lets a clip library authored once
//! drive any rig that shares the bone names. Joints a rig lacks are skipped.

use crate::math::{Quat, Vec3, Vec4};

use super::morph::MorphWeights;
use super::skeleton::{Pose, Skeleton};

/// How values between two keys are found.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Interpolation {
    /// Hold the earlier key.
    Step,
    /// Lerp, or slerp for rotations.
    Linear,
    /// Hermite spline. Keys are stored as in-tangent, value, out-tangent.
    CubicSpline,
}

/// The keyed values of a [`Channel`]. With [`Interpolation::CubicSpline`]
/// each key is three entries: in-tangent, value, out-tangent.
#[derive(Clone, Debug, PartialEq)]
pub enum Keys {
    Translation(Vec<Vec3>),
    Rotation(Vec<Quat>),
    Scale(Vec<Vec3>),
}

/// One animated property of one joint.
#[derive(Clone, Debug, PartialEq)]
pub struct Channel {
    /// The joint name this channel drives.
    pub joint: String,
    pub interpolation: Interpolation,
    /// Key times in seconds, ascending.
    pub times: Vec<f32>,
    pub keys: Keys,
}

/// Animated weights for a set of morph targets.
#[derive(Clone, Debug, PartialEq)]
pub struct MorphChannel {
    /// Target names, in the order of each key's weights.
    pub targets: Vec<String>,
    pub interpolation: Interpolation,
    pub times: Vec<f32>,
    /// `targets.len()` weights per key (three times that for a cubic spline,
    /// as in-tangents, values, out-tangents).
    pub weights: Vec<f32>,
}

/// A named animation.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Clip {
    pub name: String,
    /// Length in seconds: the last key time of any channel.
    pub duration: f32,
    pub channels: Vec<Channel>,
    pub morph_channels: Vec<MorphChannel>,
}

/// A clip's channels resolved to one skeleton's joint indices.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct ClipBinding {
    /// Per channel, the joint it drives, or `None` when the skeleton lacks it.
    pub joints: Vec<Option<usize>>,
}

impl ClipBinding {
    /// How many channels found a joint.
    pub fn bound(&self) -> usize {
        self.joints.iter().filter(|j| j.is_some()).count()
    }
}

impl Clip {
    /// Recomputes [`Clip::duration`] from the channels.
    pub fn update_duration(&mut self) {
        let last = |t: &[f32]| t.last().copied().unwrap_or(0.0);
        self.duration = self
            .channels
            .iter()
            .map(|c| last(&c.times))
            .chain(self.morph_channels.iter().map(|c| last(&c.times)))
            .fold(0.0, f32::max);
    }

    /// Resolves channels to `skeleton` joints by name.
    pub fn bind(&self, skeleton: &Skeleton) -> ClipBinding {
        ClipBinding {
            joints: self
                .channels
                .iter()
                .map(|c| skeleton.find(&c.joint))
                .collect(),
        }
    }

    /// Samples at `time` and blends the bound joints of `pose` towards the
    /// result by `weight`; 1 overwrites them. Unbound joints are untouched.
    pub fn sample(&self, binding: &ClipBinding, time: f32, weight: f32, pose: &mut Pose) {
        for (c, joint) in self.channels.iter().zip(&binding.joints) {
            let Some(t) = joint.and_then(|j| pose.joints.get_mut(j)) else {
                continue;
            };
            match &c.keys {
                Keys::Translation(k) => {
                    let v = sample(&c.times, k, c.interpolation, time);
                    t.translation = t.translation.lerp(v, weight);
                }
                Keys::Rotation(k) => {
                    let v = sample(&c.times, k, c.interpolation, time);
                    t.rotation = t.rotation.slerp(v, weight);
                }
                Keys::Scale(k) => {
                    let v = sample(&c.times, k, c.interpolation, time);
                    t.scale = t.scale.lerp(v, weight);
                }
            }
        }
    }

    /// Samples morph weights at `time`, blending into `out` by `weight`.
    pub fn sample_morphs(&self, time: f32, weight: f32, out: &mut MorphWeights) {
        for c in &self.morph_channels {
            let n = c.targets.len();
            let stride = if c.interpolation == Interpolation::CubicSpline {
                3 * n
            } else {
                n
            };
            if n == 0 || c.weights.len() < stride * c.times.len() {
                continue;
            }
            for (i, name) in c.targets.iter().enumerate() {
                let w = sample_strided(&c.times, c.interpolation, time, |key, part| {
                    c.weights[key * stride + part * n + i]
                });
                out.blend(name, w, weight);
            }
        }
    }
}

/// A keyframe value: how it interpolates.
pub(crate) trait Key: Copy {
    fn lerp(a: Self, b: Self, t: f32) -> Self;
    fn hermite(v0: Self, out0: Self, v1: Self, in1: Self, dt: f32, t: f32) -> Self;
}

/// Hermite basis weights for (v0, out0, v1, in1).
fn hermite_basis(t: f32) -> [f32; 4] {
    let (t2, t3) = (t * t, t * t * t);
    [
        2.0 * t3 - 3.0 * t2 + 1.0,
        t3 - 2.0 * t2 + t,
        -2.0 * t3 + 3.0 * t2,
        t3 - t2,
    ]
}

impl Key for f32 {
    fn lerp(a: Self, b: Self, t: f32) -> Self {
        a + (b - a) * t
    }
    fn hermite(v0: Self, out0: Self, v1: Self, in1: Self, dt: f32, t: f32) -> Self {
        let h = hermite_basis(t);
        h[0] * v0 + h[1] * dt * out0 + h[2] * v1 + h[3] * dt * in1
    }
}

impl Key for Vec3 {
    fn lerp(a: Self, b: Self, t: f32) -> Self {
        a.lerp(b, t)
    }
    fn hermite(v0: Self, out0: Self, v1: Self, in1: Self, dt: f32, t: f32) -> Self {
        let h = hermite_basis(t);
        h[0] * v0 + h[1] * dt * out0 + h[2] * v1 + h[3] * dt * in1
    }
}

impl Key for Quat {
    fn lerp(a: Self, b: Self, t: f32) -> Self {
        a.slerp(b, t)
    }
    fn hermite(v0: Self, out0: Self, v1: Self, in1: Self, dt: f32, t: f32) -> Self {
        let h = hermite_basis(t);
        let v = h[0] * Vec4::from(v0)
            + h[1] * dt * Vec4::from(out0)
            + h[2] * Vec4::from(v1)
            + h[3] * dt * Vec4::from(in1);
        Quat::from_vec4(v).normalize()
    }
}

/// Finds the keys around `time` by binary search: the earlier index, the
/// later one, and how far between them `time` sits. Clamps outside the range.
fn locate(times: &[f32], time: f32) -> (usize, usize, f32) {
    let i = times.partition_point(|&k| k <= time);
    if i == 0 {
        return (0, 0, 0.0);
    }
    if i >= times.len() {
        let last = times.len() - 1;
        return (last, last, 0.0);
    }
    let (t0, t1) = (times[i - 1], times[i]);
    let u = if t1 > t0 {
        (time - t0) / (t1 - t0)
    } else {
        0.0
    };
    (i - 1, i, u)
}

/// Samples keys laid out by `at(key, part)`, where `part` is 0, 1, 2 for
/// in-tangent, value, out-tangent under a cubic spline and always 0 otherwise.
fn sample_strided<T: Key>(
    times: &[f32],
    interpolation: Interpolation,
    time: f32,
    at: impl Fn(usize, usize) -> T,
) -> T {
    let (a, b, u) = locate(times, time);
    match interpolation {
        Interpolation::Step => at(a, 0),
        Interpolation::Linear => T::lerp(at(a, 0), at(b, 0), u),
        Interpolation::CubicSpline if a == b => at(a, 1),
        Interpolation::CubicSpline => T::hermite(
            at(a, 1),
            at(a, 2),
            at(b, 1),
            at(b, 0),
            times[b] - times[a],
            u,
        ),
    }
}

/// Samples one channel's keys at `time`. An empty channel returns the
/// default; callers skip those at load.
pub(crate) fn sample<T: Key + Default>(
    times: &[f32],
    keys: &[T],
    interpolation: Interpolation,
    time: f32,
) -> T {
    let cubic = interpolation == Interpolation::CubicSpline;
    let needed = times.len() * if cubic { 3 } else { 1 };
    if times.is_empty() || keys.len() < needed {
        return T::default();
    }
    if cubic {
        sample_strided(times, interpolation, time, |k, part| keys[k * 3 + part])
    } else {
        sample_strided(times, interpolation, time, |k, _| keys[k])
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::math::Mat4;
    use crate::model::skeleton::{Joint, Transform};

    fn skeleton(names: &[&str]) -> Skeleton {
        let joints = names
            .iter()
            .enumerate()
            .map(|(i, n)| Joint {
                name: (*n).into(),
                parent: i.checked_sub(1),
                rest: Transform::IDENTITY,
                inverse_bind: Mat4::IDENTITY,
            })
            .collect();
        Skeleton::new("s", joints).unwrap().0
    }

    #[test]
    fn linear_lerps_and_clamps() {
        let times = [1.0, 2.0, 4.0];
        let keys = [Vec3::ZERO, Vec3::X * 2.0, Vec3::X * 6.0];
        let at = |t| sample(&times, &keys, Interpolation::Linear, t);
        assert_eq!(at(0.0), Vec3::ZERO);
        assert_eq!(at(1.5), Vec3::X);
        assert_eq!(at(3.0), Vec3::X * 4.0);
        assert_eq!(at(9.0), Vec3::X * 6.0);
    }

    #[test]
    fn step_holds_the_earlier_key() {
        let times = [0.0, 1.0];
        let keys = [1.0f32, 5.0];
        assert_eq!(sample(&times, &keys, Interpolation::Step, 0.99), 1.0);
        assert_eq!(sample(&times, &keys, Interpolation::Step, 1.0), 5.0);
    }

    #[test]
    fn rotation_slerps_at_constant_speed() {
        let times = [0.0, 1.0];
        let keys = [Quat::IDENTITY, Quat::from_rotation_y(1.2)];
        let q = sample(&times, &keys, Interpolation::Linear, 0.25);
        assert!(q.abs_diff_eq(Quat::from_rotation_y(0.3), 1e-5), "{q}");
        assert!((q.length() - 1.0).abs() < 1e-5);
    }

    #[test]
    fn cubic_passes_through_values() {
        let times = [0.0, 1.0];
        // in, value, out per key; zero tangents.
        let keys = [
            Vec3::ZERO,
            Vec3::ZERO,
            Vec3::ZERO,
            Vec3::ZERO,
            Vec3::Y,
            Vec3::ZERO,
        ];
        let at = |t| sample(&times, &keys, Interpolation::CubicSpline, t);
        assert_eq!(at(0.0), Vec3::ZERO);
        assert!(at(1.0).abs_diff_eq(Vec3::Y, 1e-6));
        // Zero tangents give smoothstep: exactly half way at the midpoint.
        assert!(at(0.5).abs_diff_eq(Vec3::Y * 0.5, 1e-6));
    }

    /// A clip authored on one rig drives another by name; joints the target
    /// lacks are skipped rather than failing the bind.
    #[test]
    fn retarget_skips_missing_joints() {
        let clip = Clip {
            name: "wave".into(),
            duration: 1.0,
            channels: vec![
                Channel {
                    joint: "arm".into(),
                    interpolation: Interpolation::Linear,
                    times: vec![0.0, 1.0],
                    keys: Keys::Translation(vec![Vec3::ZERO, Vec3::X]),
                },
                Channel {
                    joint: "tail".into(),
                    interpolation: Interpolation::Linear,
                    times: vec![0.0, 1.0],
                    keys: Keys::Translation(vec![Vec3::ZERO, Vec3::Y]),
                },
            ],
            morph_channels: vec![],
        };
        let rig = skeleton(&["root", "spine", "arm"]);
        let binding = clip.bind(&rig);
        assert_eq!(binding.joints, [Some(2), None]);
        assert_eq!(binding.bound(), 1);
        let mut pose = rig.rest_pose();
        clip.sample(&binding, 0.5, 1.0, &mut pose);
        assert_eq!(pose.joints[2].translation, Vec3::X * 0.5);
        assert_eq!(pose.joints[0], Transform::IDENTITY);
        assert_eq!(pose.joints[1], Transform::IDENTITY);
    }

    #[test]
    fn morph_channels_sample_by_name() {
        let clip = Clip {
            morph_channels: vec![MorphChannel {
                targets: vec!["a".into(), "b".into()],
                interpolation: Interpolation::Linear,
                times: vec![0.0, 2.0],
                weights: vec![0.0, 1.0, 1.0, 0.0],
            }],
            ..Clip::default()
        };
        let mut w = MorphWeights::new();
        clip.sample_morphs(0.5, 1.0, &mut w);
        assert_eq!(w.get("a"), Some(0.25));
        assert_eq!(w.get("b"), Some(0.75));
    }
}
