//! 3D in a Stage app: an orbit camera over a ground plane and a few
//! shapes, lit by one light, with a 2D HUD drawn over the top. The ball
//! hums, and the hum is heard from where the ball is.
//!
//! Name a `.glb` file to show it in the middle; it plays its first
//! animation, or the first one in a second `.glb` named after it whose clips
//! share the model's bone names. Its first morph target pulses:
//!
//! ```sh
//! cargo run --example showcase3d -- model.glb clips.glb
//! ```
//!
//! Arrows or the left stick orbit the camera; Escape quits.

use std::path::Path;
use std::process::ExitCode;
use std::sync::Arc;

use stage::camera::OrbitCamera;
use stage::input::{InputMap, Key, Stick};
use stage::math::{Mat4, Quat, Vec3};
use stage::model::{self, Animator, Model, MorphWeights};
use stage::scene::{self, Instance, Light, ModelId, Scene3d};
use stage::{
    Clock, Config, Draw, Emitter, Engine, Filter, Fit, Label, Listener, Play, SoundHandle, Stage,
    Vfs, Window,
};

#[derive(Clone, Copy, PartialEq, Eq, Hash)]
enum Action {
    Orbit,
}

fn bindings(map: &mut InputMap<Action>) {
    map.bind_stick(
        Action::Orbit,
        Stick::Keys([Key::Left, Key::Right, Key::Up, Key::Down]),
    )
    .bind_stick(Action::Orbit, Stick::Left);
}

const CONFIG: Config<Action> = Config {
    title: "Stage 3D",
    app_id: "stage.showcase3d",
    window: (960, 540),
    fit: Fit::Letterbox,
    width: 960.0,
    height: 540.0,
    clear: [0.55, 0.65, 0.78, 1.0],
    filter: Filter::Linear,
    images: "images",
    audio: "audio",
    font: None,
    volume: 1.0,
    fallback_fonts: &[],
    bindings,
    quit: &[Key::Escape],
};

/// A model from the environment, with what animates it.
struct Character {
    id: ModelId,
    animator: Option<Animator>,
    morph: Option<String>,
    /// Scales it to about two units tall, standing on the ground.
    fit: Mat4,
}

struct Scene {
    ground: ModelId,
    cube: ModelId,
    ball: ModelId,
    capsule: ModelId,
    character: Option<Character>,
    orbit: OrbitCamera,
    time: f32,
    /// The ball's hum, which is heard from where the ball is.
    hum: SoundHandle,
}

/// Where the ball is at `time`, and how fast it is moving.
fn ball_at(time: f32) -> (Vec3, Vec3) {
    let wave = (time * 2.0).sin();
    let rising = (time * 2.0).cos() * 2.0 * 0.8 * wave.signum();
    (
        Vec3::new(2.2, 0.6 + wave.abs() * 0.8, -0.5),
        Vec3::new(0.0, rising, 0.0),
    )
}

/// A second of a low hum that swells twice, made here: the example ships
/// no sound files.
fn hum() -> Vec<f32> {
    let rate = 22050.0;
    let tau = std::f32::consts::TAU;
    (0..22050)
        .map(|i| {
            let t = i as f32 / rate;
            let swell = 0.6 + 0.4 * (t * tau * 2.0).sin();
            (t * tau * 220.0).sin() * swell * 0.5
        })
        .collect()
}

/// The model named on the command line, with clips from a second file.
fn character(engine: &mut Stage<Action>, files: &[String]) -> Result<Option<Character>, String> {
    let Some(path) = files.first() else {
        return Ok(None);
    };
    let bytes = std::fs::read(path).map_err(|e| format!("{path}: {e}"))?;
    let model = Model::from_glb(&bytes)?;
    let mut clips: Vec<Arc<model::Clip>> = model.clips.iter().cloned().map(Arc::new).collect();
    if let Some(extra) = files.get(1) {
        let bytes = std::fs::read(extra).map_err(|e| format!("{extra}: {e}"))?;
        clips = Model::from_glb(&bytes)?
            .clips
            .into_iter()
            .map(Arc::new)
            .chain(clips)
            .collect();
    }
    let animator = model.skeletons.first().map(|s| {
        let mut a = Animator::new(s);
        if let Some(clip) = clips.first() {
            a.play(clip, 0.0);
        }
        a
    });
    let morph = model
        .meshes
        .iter()
        .find_map(|m| m.morphs.first().map(|t| t.name.clone()));
    let bounds = model.bounds();
    let fit = bounds.map_or(Mat4::IDENTITY, |b| {
        let s = 2.0 / b.size().y.max(1e-3);
        Mat4::from_scale(Vec3::splat(s))
            * Mat4::from_translation(Vec3::new(-b.center().x, -b.min.y, -b.center().z))
    });
    let id = engine.add_model(model);
    Ok(Some(Character {
        id,
        animator,
        morph,
        fit,
    }))
}

impl Scene {
    fn new(engine: &mut Stage<Action>, files: &[String]) -> Result<Scene, String> {
        let orbit = OrbitCamera {
            target: Vec3::new(0.0, 1.0, 0.0),
            distance: 6.0,
            pitch: 0.35,
            yaw: 0.6,
            ..OrbitCamera::default()
        };
        Ok(Scene {
            ground: engine.add_model(scene::solid(
                model::plane(20.0, 20.0, 1),
                [0.35, 0.42, 0.33, 1.0],
            )),
            cube: engine.add_model(scene::solid(model::cube(1.0), [0.85, 0.35, 0.3, 1.0])),
            ball: engine.add_model(scene::solid(
                model::uv_sphere(0.6, 32, 16),
                [0.3, 0.55, 0.9, 1.0],
            )),
            capsule: engine.add_model(scene::solid(
                model::capsule(0.35, 1.2, 24, 8),
                [0.95, 0.8, 0.3, 0.6],
            )),
            character: character(engine, files)?,
            orbit,
            time: 0.0,
            hum: {
                if let Some(audio) = &mut engine.audio {
                    audio.load_samples("hum", 22050, 1, &hum());
                }
                let looped = Play {
                    looped: true,
                    volume: 0.6,
                    ..Play::default()
                };
                let place = Emitter {
                    near: 2.0,
                    far: 30.0,
                    ..Emitter::at(ball_at(0.0).0)
                };
                engine.play_at("hum", looped, place)?
            },
        })
    }

    fn tick(&mut self, engine: &mut impl Engine<Action>, dt: f32) {
        self.time += dt;
        let [x, y] = engine.stick(0, Action::Orbit);
        self.orbit.rotate(-x * 1.5 * dt, -y * 1.0 * dt);
        // The hum follows the ball, and is heard from the camera: orbit
        // round, and it crosses from one ear to the other.
        let (at, moving) = ball_at(self.time);
        engine.move_sound(self.hum, at, moving);
        engine.listen(Listener::from(&self.orbit.camera()));
        if let Some(c) = &mut self.character {
            if let Some(a) = &mut c.animator {
                a.update(dt);
            }
        }
    }

    fn draw(&self, engine: &mut impl Engine<Action>) {
        engine.scene(Scene3d {
            camera: self.orbit.camera(),
            light: Light::default(),
            viewport: None,
        });
        engine.draw3d(Instance::new(self.ground, Mat4::IDENTITY));
        let spin = Quat::from_rotation_y(self.time * 0.8);
        engine.draw3d(Instance::new(
            self.cube,
            Mat4::from_rotation_translation(spin, Vec3::new(-2.2, 0.5, 0.5)),
        ));
        engine.draw3d(Instance::new(
            self.ball,
            Mat4::from_translation(ball_at(self.time).0),
        ));
        // Translucent: drawn after the opaque shapes, depth-tested.
        engine.draw3d(Instance::new(
            self.capsule,
            Mat4::from_translation(Vec3::new(0.2, 0.95, 2.0)),
        ));
        if let Some(c) = &self.character {
            let mut inst = Instance::new(c.id, c.fit);
            if let Some(a) = &c.animator {
                let mut joints = Vec::new();
                a.skinning_matrices(&mut joints);
                inst.joints = vec![joints];
            }
            if let Some(name) = &c.morph {
                let mut w = MorphWeights::default();
                w.set(name, (self.time * 2.0).sin() * 0.5 + 0.5);
                inst.morphs = Some(w);
            }
            engine.draw3d(inst);
        }

        let mut hud = Label::new(
            "Arrows orbit. Opaque, cut-out and blended models, lit by one light.",
            16.0,
            12.0,
            16.0,
            0xFFFFFF,
        );
        hud.wrap = Some(600.0);
        engine.draw(Draw::Rect {
            x: 8.0,
            y: 8.0,
            w: 620.0,
            h: 30.0,
            color: 0x000000,
            alpha: 0.4,
            radius: 6.0,
        });
        engine.draw(Draw::Label(hud));
    }
}

fn main() -> ExitCode {
    stage::log::init();
    let opts = match stage::args::Options::parse() {
        Ok(opts) => opts,
        Err(e) => {
            eprintln!("{e}\n\n{}", stage::args::USAGE);
            return ExitCode::from(2);
        }
    };
    let assets = Path::new(env!("CARGO_MANIFEST_DIR")).join("examples/assets");
    let mut stage = Stage::new(&CONFIG, Vfs::dir(assets), !opts.mute);
    let mut run = || -> Result<(), String> {
        let mut window = Window::with_options(&CONFIG, &stage, &opts)?;
        let mut scene = Scene::new(&mut stage, &opts.rest)?;
        let mut clock = Clock::new();
        while window.poll(&mut stage) {
            scene.tick(&mut stage, clock.dt());
            stage.end_tick();
            stage.clear_draws();
            scene.draw(&mut stage);
            window.present(&stage)?;
        }
        Ok(())
    };
    match run() {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("{e}");
            ExitCode::FAILURE
        }
    }
}
