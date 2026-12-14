//! Two surfaces from one frame: the window, and a second one drawn
//! offscreen, with its own size, camera and 2D.
//!
//! The second surface is what a game would send to another screen: a view
//! streamed across a network, or a handheld's lower display. Here the
//! window also shows it in a corner, and reads its pixels back the way a
//! sender would, to say how many have arrived.
//!
//! A click or a tap on the corner picture moves a marker on the second
//! surface, as a touch on that screen would. Arrows or the left stick orbit
//! the main camera; Escape quits.

use std::path::Path;
use std::process::ExitCode;

use stage::camera::{Camera, OrbitCamera};
use stage::input::{InputMap, Key, MouseButton, Stick};
use stage::math::{Mat4, Quat, Vec3};
use stage::model;
use stage::scene::{self, Instance, Light, ModelId, Scene3d};
use stage::{
    Clock, Config, Draw, Engine, Filter, Fit, Label, Shade, Stage, SurfaceDesc, SurfaceId, Vfs,
    Window,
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
    title: "Stage Surfaces",
    app_id: "stage.surfaces",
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

/// The second surface: a small screen, laid out to its own 320 by 240.
const SECOND: SurfaceDesc = SurfaceDesc {
    pixels: (640, 480),
    fit: Fit::Letterbox,
    size: (320.0, 240.0),
    clear: [0.08, 0.09, 0.12, 1.0],
};

/// Where the window shows the second surface: x, y, width and height.
const CORNER: [f32; 4] = [704.0, 332.0, 240.0, 180.0];

struct Scene {
    second: SurfaceId,
    ground: ModelId,
    cube: ModelId,
    ball: ModelId,
    orbit: OrbitCamera,
    time: f32,
    /// A point on the second surface, in its own pixels.
    marker: (f32, f32),
}

impl Scene {
    fn tick(&mut self, engine: &mut impl Engine<Action>, dt: f32) {
        self.time += dt;
        let [x, y] = engine.stick(0, Action::Orbit);
        self.orbit.rotate(-x * 1.5 * dt, -y * 1.0 * dt);
        // A press on the corner picture lands on the second surface: from
        // the window's pixels into that surface's own.
        let pointer = engine.pointer();
        let [cx, cy, cw, ch] = CORNER;
        let (u, v) = ((pointer.x - cx) / cw, (pointer.y - cy) / ch);
        let inside = (0.0..=1.0).contains(&u) && (0.0..=1.0).contains(&v);
        if pointer.down(MouseButton::Left) && inside {
            let (w, h) = engine.surface_size(self.second).unwrap_or((1.0, 1.0));
            self.marker = (u * w, v * h);
        }
    }

    fn models(&self, engine: &mut impl Engine<Action>) {
        engine.draw3d(Instance::new(self.ground, Mat4::IDENTITY));
        let spin = Quat::from_rotation_y(self.time * 0.8);
        engine.draw3d(Instance::new(
            self.cube,
            Mat4::from_rotation_translation(spin, Vec3::new(-1.6, 0.5, 0.0)),
        ));
        let bob = 0.6 + (self.time * 2.0).sin().abs() * 0.8;
        engine.draw3d(Instance::new(
            self.ball,
            Mat4::from_translation(Vec3::new(1.6, bob, 0.0)),
        ));
    }

    fn draw(&self, engine: &mut impl Engine<Action>, arrived: Option<(u64, usize)>) {
        // The window: the scene from the orbiting camera.
        engine.scene(Scene3d {
            camera: self.orbit.camera(),
            light: Light::default(),
            viewport: None,
        });
        self.models(engine);
        let [x, y, w, h] = CORNER;
        engine.draw(Draw::Rect {
            x: x - 3.0,
            y: y - 3.0,
            w: w + 6.0,
            h: h + 6.0,
            color: 0x000000,
            alpha: 0.5,
            radius: 4.0,
        });
        engine.draw(Draw::Picture {
            surface: self.second,
            x,
            y,
            w,
            h,
            alpha: 1.0,
        });
        let read = match arrived {
            Some((frame, bytes)) => format!("frame {frame} read back, {bytes} bytes"),
            None => "nothing read back yet".to_string(),
        };
        engine.draw(Draw::Label(Label::new(
            format!("The window. Its corner shows the second surface: {read}."),
            16.0,
            12.0,
            16.0,
            0xFFFFFF,
        )));

        // The second surface: the same scene from above, with its own 2D.
        engine.surface(self.second);
        let (sw, sh) = engine.surface_size(self.second).unwrap_or((1.0, 1.0));
        engine.scene(Scene3d {
            camera: Camera::looking_at(Vec3::new(0.0, 9.0, 0.01), Vec3::ZERO),
            light: Light::default(),
            viewport: None,
        });
        self.models(engine);
        engine.draw(Draw::Label(Label::new(
            format!("Second surface, {sw}x{sh}"),
            8.0,
            6.0,
            12.0,
            0xFFCC44,
        )));
        let (mx, my) = self.marker;
        engine.draw(Draw::Outline {
            x: mx - 6.0,
            y: my - 6.0,
            w: 12.0,
            h: 12.0,
            color: 0xFF5577,
        });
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
    let opened = Window::with_options(&CONFIG, &stage, &opts);
    let added = opened.and_then(|mut window| {
        // A window of its own where there are windows, as a second screen
        // would be; offscreen otherwise.
        let second = window.add_window("Stage Surfaces: Second", SECOND, &mut stage)?;
        // As a sender would: its pixels come back a frame or two behind.
        window.read_surface(second, true);
        // Its own effect: the window's frame is left as drawn.
        let vignette = stage.material("shaders/vignette.spv")?;
        stage.set_surface_post(second, vec![Shade::new(vignette, &[0.9])]);
        Ok((window, second))
    });
    let (mut window, second) = match added {
        Ok(both) => both,
        Err(e) => {
            eprintln!("{e}");
            return ExitCode::FAILURE;
        }
    };
    let solid = |stage: &mut Stage<Action>, mesh, color| stage.add_model(scene::solid(mesh, color));
    let mut scene = Scene {
        second,
        ground: solid(
            &mut stage,
            model::plane(12.0, 12.0, 1),
            [0.35, 0.42, 0.33, 1.0],
        ),
        cube: solid(&mut stage, model::cube(1.0), [0.85, 0.35, 0.3, 1.0]),
        ball: solid(
            &mut stage,
            model::uv_sphere(0.6, 32, 16),
            [0.3, 0.55, 0.9, 1.0],
        ),
        orbit: OrbitCamera {
            target: Vec3::new(0.0, 0.8, 0.0),
            distance: 7.0,
            pitch: 0.4,
            yaw: 0.6,
            ..OrbitCamera::default()
        },
        time: 0.0,
        marker: (160.0, 120.0),
    };
    let mut clock = Clock::new();
    while window.poll(&mut stage) {
        scene.tick(&mut stage, clock.dt());
        stage.end_tick();
        stage.clear_draws();
        let arrived = window.pixels(second).map(|p| (p.frame, p.rgba.len()));
        scene.draw(&mut stage, arrived);
        if let Err(e) = window.present(&stage) {
            eprintln!("{e}");
            return ExitCode::FAILURE;
        }
    }
    ExitCode::SUCCESS
}
