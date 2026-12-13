//! The 2D renderer's features in one scene: a camera following a star
//! through a world, sprites turned, tinted and blended, a group faded as
//! one, a blurred shadow layer, a material, a mesh waving like a flag, a
//! nine-patch panel with wrapped, revealed text and readings over it, and a
//! post effect over the frame.
//!
//! Arrows, WASD or a stick move the star; Escape quits.

use std::path::Path;
use std::process::ExitCode;

use stage::camera2d::Camera2d;
use stage::input::{InputMap, Key, Stick};
use stage::{
    Align, BlendMode, Clock, Config, Draw, Engine, Filter, Fit, Group, Image, Label, Material,
    Mesh2d, MeshVertex, Ruby, Shade, Sprite, Stage, Vfs, Window,
};

#[derive(Clone, Copy, PartialEq, Eq, Hash)]
enum Action {
    Move,
}

fn bindings(map: &mut InputMap<Action>) {
    map.bind_stick(
        Action::Move,
        Stick::Keys([Key::Left, Key::Right, Key::Up, Key::Down]),
    )
    .bind_stick(Action::Move, Stick::Keys([Key::A, Key::D, Key::W, Key::S]))
    .bind_stick(Action::Move, Stick::Left);
}

const CONFIG: Config<Action> = Config {
    title: "Stage 2D",
    app_id: "stage.showcase2d",
    window: (960, 540),
    fit: Fit::Letterbox,
    width: 480.0,
    height: 270.0,
    clear: [0.06, 0.07, 0.1, 1.0],
    filter: Filter::Linear,
    images: "images",
    audio: "audio",
    font: None,
    volume: 1.0,
    fallback_fonts: &[],
    bindings,
    quit: &[Key::Escape],
};

/// The world's size, in world units.
const WORLD: [f32; 2] = [1200.0, 800.0];

const TEXT: &str = "日本語を勉強する。Stage wraps, reveals and shrinks text to fit its box, breaking between words, or between any two characters in Japanese.";

struct Scene {
    star: Image,
    panel: Image,
    wave: Material,
    camera: Camera2d,
    pos: [f32; 2],
    time: f32,
}

impl Scene {
    fn new(engine: &mut impl Engine<Action>) -> Result<Scene, String> {
        let mut camera = Camera2d::new(CONFIG.width, CONFIG.height);
        camera.bounds = Some([0.0, 0.0, WORLD[0], WORLD[1]]);
        // The panel along the bottom covers part of the view.
        camera.insets = [0.0, 0.0, 0.0, 70.0];
        camera.look_at(200.0, 200.0);
        camera.snap();
        let vignette = engine.material("shaders/vignette.spv")?;
        engine.set_post(vec![Shade::new(vignette, &[0.6])]);
        Ok(Scene {
            star: engine.image("star.png")?,
            panel: engine.image("panel.png")?,
            wave: engine.material("shaders/wave.spv")?,
            camera,
            pos: [200.0, 200.0],
            time: 0.0,
        })
    }

    fn tick(&mut self, engine: &mut impl Engine<Action>, dt: f32) {
        self.time += dt;
        let [dx, dy] = engine.stick(0, Action::Move);
        self.pos[0] = (self.pos[0] + dx * 160.0 * dt).clamp(0.0, WORLD[0]);
        self.pos[1] = (self.pos[1] + dy * 160.0 * dt).clamp(0.0, WORLD[1]);
        self.camera.look_at(self.pos[0], self.pos[1]);
        self.camera.update(dt);
    }

    fn draw(&self, engine: &mut impl Engine<Action>) {
        let t = self.time;
        let star_src = [0.0, 0.0, 32.0, 32.0];

        // The world, through the camera.
        engine.draw(Draw::View(Some(self.camera.view())));
        for gx in 0..13 {
            for gy in 0..9 {
                let shade = if (gx + gy) % 2 == 0 {
                    0x1A2030
                } else {
                    0x151A28
                };
                engine.draw(Draw::Rect {
                    x: gx as f32 * 100.0,
                    y: gy as f32 * 100.0,
                    w: 100.0,
                    h: 100.0,
                    color: shade,
                    alpha: 1.0,
                    radius: 0.0,
                });
            }
        }

        // A blurred shadow: the star's silhouette drawn into a half-size
        // layer, blurred as it's laid down.
        engine.draw(Draw::Begin(Group {
            alpha: 0.6,
            shade: Some(Shade::new(Material::BLUR, &[3.0])),
            resolution: 0.5,
            ..Group::default()
        }));
        let mut shadow = Sprite::new(self.star, star_src, self.pos[0] + 6.0, self.pos[1] + 10.0);
        shadow.scale = [2.0, 2.0];
        shadow.tint = 0x000000;
        engine.draw(Draw::Sprite(shadow.centered()));
        engine.draw(Draw::End);

        // The star, turning, with an additive glow behind it.
        let mut glow = Sprite::new(self.star, star_src, self.pos[0], self.pos[1]).centered();
        glow.scale = [4.0, 4.0];
        glow.alpha = 0.35;
        glow.blend = BlendMode::Add;
        glow.rotation = -t * 0.5;
        engine.draw(Draw::Sprite(glow));
        let mut star = Sprite::new(self.star, star_src, self.pos[0], self.pos[1]).centered();
        star.scale = [2.0, 2.0];
        star.rotation = t;
        engine.draw(Draw::Sprite(star));

        // Overlapping circles faded as one: no darker overlap.
        engine.draw(Draw::Begin(Group {
            alpha: 0.5,
            ..Group::default()
        }));
        for (i, color) in [0xE04848, 0x48A0E0, 0x60D070].into_iter().enumerate() {
            engine.draw(Draw::Rect {
                x: 360.0 + i as f32 * 30.0,
                y: 120.0,
                w: 70.0,
                h: 70.0,
                color,
                alpha: 1.0,
                radius: 35.0,
            });
        }
        engine.draw(Draw::End);

        // A material: the star rippling.
        let mut wavy = Sprite::new(self.star, star_src, 520.0, 300.0).centered();
        wavy.scale = [3.0, 3.0];
        wavy.tint = 0x88CCFF;
        wavy.shade = Some(Shade::new(self.wave, &[t, 2.0]));
        engine.draw(Draw::Sprite(wavy));

        // A mesh: the panel image as a ribbon of quads, waving like a flag
        // and fading from gold to rose along its length.
        engine.draw(Draw::Mesh(self.ribbon([270.0, 230.0], [160.0, 40.0], t)));

        // The HUD, in app pixels.
        engine.draw(Draw::View(None));
        engine.draw(Draw::NinePatch {
            image: self.panel,
            src: [0.0, 0.0, 24.0, 24.0],
            border: [8.0, 8.0, 8.0, 8.0],
            x: 8.0,
            y: 200.0,
            w: 464.0,
            h: 62.0,
            alpha: 0.95,
        });
        let mut label = Label::new(TEXT, 20.0, 208.0, 14.0, 0xF0F0F0);
        label.fit = Some([440.0, 46.0]);
        // Typewriter text: fifteen characters a second.
        label.reveal = Some(t * 15.0);
        let reading = |word: &str, text: &str| {
            let start = TEXT.find(word).unwrap_or(0);
            Ruby {
                start,
                end: start + word.len(),
                text: text.into(),
            }
        };
        label.ruby = vec![reading("日本語", "にほんご"), reading("勉強", "べんきょう")];
        engine.draw(Draw::Label(label));
        let mut title = Label::new("Stage 2D", 472.0, 8.0, 12.0, 0xFFCC44);
        title.align = Align::Right;
        engine.draw(Draw::Label(title));
        engine.draw(Draw::Line {
            from: [12.0, 24.0],
            to: [120.0, 24.0],
            width: 2.0,
            color: 0xFFCC44,
            alpha: 0.8,
        });
    }
}

impl Scene {
    /// The panel image stretched over `size` at `at`, split into columns
    /// that wave up and down as `t` runs.
    fn ribbon(&self, at: [f32; 2], size: [f32; 2], t: f32) -> Mesh2d {
        const COLUMNS: u32 = 16;
        let mut vertices = Vec::new();
        let mut indices = Vec::new();
        for c in 0..=COLUMNS {
            let u = c as f32 / COLUMNS as f32;
            let x = at[0] + u * size[0];
            // Pinned at the pole on the left, freer towards the right.
            let y = at[1] + (t * 3.0 - u * 6.0).sin() * 10.0 * u;
            let color = [1.0, 0.8 - u * 0.4, 0.3 + u * 0.3, 1.0];
            vertices.push(MeshVertex {
                pos: [x, y],
                uv: [u, 0.0],
                color,
            });
            vertices.push(MeshVertex {
                pos: [x, y + size[1]],
                uv: [u, 1.0],
                color,
            });
            if c < COLUMNS {
                let i = c * 2;
                indices.extend_from_slice(&[i, i + 2, i + 3, i, i + 3, i + 1]);
            }
        }
        Mesh2d {
            image: Some(self.panel),
            vertices,
            indices,
            blend: BlendMode::Normal,
            shade: None,
        }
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
        let mut scene = Scene::new(&mut stage)?;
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
