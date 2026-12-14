//! The smallest game: a box that the arrow keys, WASD or a gamepad move,
//! and a click that moves it to the pointer. Escape quits.
//!
//! The game owns its loop: it polls the window, steps by the frame's
//! elapsed time, draws, and presents.

use std::path::Path;
use std::process::ExitCode;

use stage::input::{Button, InputMap, Key, MouseButton, Stick};
use stage::{Clock, Config, Draw, Engine, Filter, Fit, Stage, Vfs, Window};

/// What the player can do.
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
enum Action {
    Move,
    Jump,
}

/// Arrows, WASD, either stick or the d-pad move; space or the bottom face
/// button jumps.
fn bindings(map: &mut InputMap<Action>) {
    map.bind_stick(
        Action::Move,
        Stick::Keys([Key::Left, Key::Right, Key::Up, Key::Down]),
    )
    .bind_stick(Action::Move, Stick::Keys([Key::A, Key::D, Key::W, Key::S]))
    .bind_stick(Action::Move, Stick::Left)
    .bind_stick(Action::Move, Stick::Dpad)
    .bind_key(Action::Jump, Key::Space)
    .bind_button(Action::Jump, Button::South);
}

const CONFIG: Config<Action> = Config {
    title: "Hello",
    app_id: "stage.hello",
    window: (640, 360),
    fit: Fit::Letterbox,
    width: 320.0,
    height: 180.0,
    clear: [0.08, 0.09, 0.12, 1.0],
    filter: Filter::Nearest,
    images: "images",
    audio: "audio",
    font: None,
    volume: 1.0,
    fallback_fonts: &[],
    bindings,
    quit: &[Key::Escape],
};

struct Hello {
    x: f32,
    y: f32,
}

impl Hello {
    /// Step by `dt` seconds.
    fn tick(&mut self, engine: &mut impl Engine<Action>, dt: f32) {
        // Pixels per second.
        let speed = 120.0 * dt;
        let [dx, dy] = engine.stick(0, Action::Move);
        self.x += dx * speed;
        self.y += dy * speed;
        if engine.pressed(Action::Jump) {
            self.y -= 16.0;
            engine.rumble(0, 0.4, 0.2, 0.1);
        }
        // A click or a tap: a finger holds the left button while it touches.
        let pointer = engine.pointer();
        if pointer.released(MouseButton::Left) {
            self.x = pointer.x;
            self.y = pointer.y;
        }
    }

    fn draw(&self, engine: &mut impl Engine<Action>) {
        engine.draw(Draw::Outline {
            x: self.x - 8.0,
            y: self.y - 8.0,
            w: 16.0,
            h: 16.0,
            color: 0xFFCC44,
        });
        engine.draw(Draw::Text {
            text: "Hello, Stage".into(),
            x: 160.0,
            y: 24.0,
            size: 16.0,
            color: 0xFFFFFF,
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
    let mut window = match Window::with_options(&CONFIG, &stage, &opts) {
        Ok(window) => window,
        Err(e) => {
            eprintln!("{e}");
            return ExitCode::FAILURE;
        }
    };
    let mut hello = Hello { x: 160.0, y: 90.0 };
    let mut clock = Clock::new();
    while window.poll(&mut stage) {
        hello.tick(&mut stage, clock.dt());
        stage.end_tick();
        stage.clear_draws();
        hello.draw(&mut stage);
        if let Err(e) = window.present(&stage) {
            eprintln!("{e}");
            return ExitCode::FAILURE;
        }
    }
    ExitCode::SUCCESS
}
