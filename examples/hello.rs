//! The smallest game: a box that the arrow keys move, and a click that
//! moves it to the pointer. Escape quits.
//!
//! The game owns its loop: it polls the window, steps by the frame's
//! elapsed time, draws, and presents.

use std::path::Path;
use std::process::ExitCode;

use stage::{keysyms as ks, Clock, Config, Draw, Engine, Filter, Stage, Window};

#[derive(Clone, Copy, PartialEq, Eq, Hash)]
enum Key {
    Left,
    Right,
    Up,
    Down,
}

fn key_for(sym: u32) -> Option<Key> {
    match sym {
        ks::KEY_Left => Some(Key::Left),
        ks::KEY_Right => Some(Key::Right),
        ks::KEY_Up => Some(Key::Up),
        ks::KEY_Down => Some(Key::Down),
        _ => None,
    }
}

const CONFIG: Config<Key> = Config {
    title: "Hello",
    app_id: "stage.hello",
    window: (640, 360),
    width: 320.0,
    height: 180.0,
    clear: [0.08, 0.09, 0.12, 1.0],
    filter: Filter::Nearest,
    images: "images",
    audio: "audio",
    font: None,
    volume: 1.0,
    mute_env: "HELLO_MUTE",
    key_for,
    quit: &[ks::KEY_Escape],
};

struct Hello {
    x: f32,
    y: f32,
}

impl Hello {
    /// Step by `dt` seconds.
    fn tick(&mut self, engine: &mut impl Engine<Key>, dt: f32) {
        // Pixels per second.
        let speed = 120.0 * dt;
        if engine.key_down(Key::Left) {
            self.x -= speed;
        }
        if engine.key_down(Key::Right) {
            self.x += speed;
        }
        if engine.key_down(Key::Up) {
            self.y -= speed;
        }
        if engine.key_down(Key::Down) {
            self.y += speed;
        }
        let pointer = engine.pointer();
        if pointer.released {
            self.x = pointer.x;
            self.y = pointer.y;
        }
    }

    fn draw(&self, engine: &mut impl Engine<Key>) {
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
    let assets = Path::new(env!("CARGO_MANIFEST_DIR")).join("examples/assets");
    let mute = std::env::var_os(CONFIG.mute_env).is_some();
    let mut stage = Stage::new(&CONFIG, &assets, !mute);
    let mut window = match Window::open(&CONFIG, &assets) {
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
