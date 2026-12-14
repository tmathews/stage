//! Shows every connected pad: the buttons held, the sticks and triggers,
//! the fingers on its touchpad, its own cursors, and the motion sensors,
//! with a dot the pad's turning steers. The bottom
//! face button rumbles the pad, the top one recentres the dot, and the left
//! one measures the gyroscope's error afresh: set the pad down for a second.
//! Escape quits.
//!
//! Pads come from the compositor when it hands them out, and from the
//! devices otherwise; this shows the same either way.

use std::path::Path;
use std::process::ExitCode;

use stage::input::{Axis, Button, InputMap, Key, Origin, Pad, ALL_BUTTONS, MAX_PADS};
use stage::{Clock, Config, Draw, Engine, Filter, Fit, Label, Stage, Vfs, Window};

#[derive(Clone, Copy, PartialEq, Eq, Hash)]
enum Action {}

fn bindings(_: &mut InputMap<Action>) {}

const CONFIG: Config<Action> = Config {
    title: "Pads",
    app_id: "stage.pads",
    window: (960, 540),
    fit: Fit::Window,
    width: 960.0,
    height: 540.0,
    clear: [0.08, 0.09, 0.12, 1.0],
    filter: Filter::Linear,
    images: "images",
    audio: "audio",
    font: None,
    volume: 1.0,
    fallback_fonts: &[],
    bindings,
    quit: &[Key::Escape],
};

/// Where each pad's dot has been turned to, in radians: yaw and pitch.
#[derive(Default)]
struct Aim {
    yaw: f32,
    pitch: f32,
}

fn draw_pad(engine: &mut impl Engine<Action>, slot: usize, pad: &Pad, aim: &Aim) {
    let x = 16.0 + slot as f32 * 236.0;
    let line = |engine: &mut dyn FnMut(Draw), row: f32, text: String, color: u32| {
        engine(Draw::Label(Label::new(
            text,
            x,
            16.0 + row * 20.0,
            14.0,
            color,
        )));
    };
    let mut draw = |d: Draw| engine.draw(d);
    if !pad.connected {
        line(&mut draw, 0.0, format!("{slot}: no pad"), 0x666666);
        return;
    }
    line(&mut draw, 0.0, format!("{slot}: {}", pad.name), 0xFFFFFF);
    line(&mut draw, 1.0, format!("{:?}", pad.family), 0x99AABB);
    let held: Vec<&str> = ALL_BUTTONS
        .iter()
        .filter(|&&b| pad.down(b))
        .map(|b| b.label(pad.family))
        .collect();
    line(
        &mut draw,
        2.0,
        format!("held: {}", held.join(" ")),
        0xFFCC44,
    );
    let a = |axis| pad.axis(axis);
    line(
        &mut draw,
        3.0,
        format!("left {:+.2} {:+.2}", a(Axis::LeftX), a(Axis::LeftY)),
        0xCCCCCC,
    );
    line(
        &mut draw,
        4.0,
        format!("right {:+.2} {:+.2}", a(Axis::RightX), a(Axis::RightY)),
        0xCCCCCC,
    );
    line(
        &mut draw,
        5.0,
        format!(
            "triggers {:.2} {:.2}",
            a(Axis::LeftTrigger),
            a(Axis::RightTrigger)
        ),
        0xCCCCCC,
    );
    // The touchpad, with a dot under each finger on it.
    let (tx, ty, tw, th) = (x, 446.0, 120.0, 48.0);
    draw(Draw::Outline {
        x: tx,
        y: ty,
        w: tw,
        h: th,
        color: 0x445566,
    });
    for [fx, fy] in pad.touches.iter().flatten() {
        draw(Draw::Outline {
            x: tx + fx * tw - 3.0,
            y: ty + fy * th - 3.0,
            w: 6.0,
            h: 6.0,
            color: 0x88CCFF,
        });
    }
    if !pad.motion {
        line(&mut draw, 6.0, "no motion sensors".into(), 0x666666);
        return;
    }
    let v = |v: [f32; 3]| format!("{:+.2} {:+.2} {:+.2}", v[0], v[1], v[2]);
    line(&mut draw, 6.0, format!("accel {}", v(pad.accel)), 0x88DD88);
    line(&mut draw, 7.0, format!("gyro {}", v(pad.gyro)), 0x88DD88);
    line(&mut draw, 8.0, format!("raw {}", v(pad.gyro_raw)), 0x669966);
    let c = &pad.calibration;
    let (state, color) = match (c.still(), c.measured()) {
        (true, _) => ("at rest, measuring", 0xFFCC44),
        (false, true) => ("error measured", 0x88DD88),
        (false, false) => ("set the pad down to measure", 0x999999),
    };
    line(&mut draw, 9.0, state.into(), color);
    // In millidegrees a second, which is the scale pads' errors come in.
    let e = c.error().map(|r| r.to_degrees() * 1000.0);
    line(
        &mut draw,
        10.0,
        format!("error {:+.0} {:+.0} {:+.0} m°/s", e[0], e[1], e[2]),
        0x999999,
    );
    // The dot moves as the pad turns: about y (yaw) across, about x
    // (pitch) up and down. A full quarter turn reaches the box's edge.
    let (cx, cy, r) = (x + 100.0, 340.0, 90.0);
    draw(Draw::Outline {
        x: cx - r,
        y: cy - r,
        w: r * 2.0,
        h: r * 2.0,
        color: 0x445566,
    });
    let quarter = std::f32::consts::FRAC_PI_2;
    let dx = (-aim.yaw / quarter).clamp(-1.0, 1.0) * r;
    let dy = (-aim.pitch / quarter).clamp(-1.0, 1.0) * r;
    draw(Draw::Outline {
        x: cx + dx - 4.0,
        y: cy + dy - 4.0,
        w: 8.0,
        h: 8.0,
        color: 0xFFCC44,
    });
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
    let mut aims: [Aim; MAX_PADS] = Default::default();
    let mut clock = Clock::new();
    // Every pad, for the one player.
    stage.motion(0, true);
    stage.pad_cursors(0, true);
    while window.poll(&mut stage) {
        clock.dt();
        let pads = stage.devices().pads.clone();
        for (slot, pad) in pads.iter().enumerate() {
            let aim = &mut aims[slot];
            aim.yaw += pad.turned[1];
            aim.pitch += pad.turned[0];
            if pad.pressed(Button::South) {
                stage.rumble(0, 0.8, 0.4, 0.25);
            }
            // Recentre the dot.
            if pad.pressed(Button::North) {
                *aim = Aim::default();
            }
            if pad.pressed(Button::West) {
                stage.calibrate(0);
            }
        }
        // The window fit's UI scale, a tenth at a time.
        let step = match stage.presses() {
            p if p.contains(&Key::Equal) => 0.1,
            p if p.contains(&Key::Minus) => -0.1,
            _ => 0.0,
        };
        if step != 0.0 {
            let scale = stage.ui_scale() + step;
            stage.set_ui_scale(Some(scale));
        }
        stage.end_tick();
        stage.clear_draws();
        for (slot, pad) in pads.iter().enumerate() {
            draw_pad(&mut stage, slot, pad, &aims[slot]);
        }
        // The cursors the app draws itself: one for each half of a pad, and
        // one for each mouse beyond the desktop's own.
        for cursor in stage.pointers(0) {
            let (name, color) = match cursor.origin {
                Origin::Pad { slot, side } => (
                    format!("{slot} {}", side.name()),
                    [0xFFCC44, 0x88DD88][side as usize],
                ),
                Origin::Mouse(n) if n > 0 => (format!("mouse {n}"), 0x88CCFF),
                _ => continue,
            };
            for (w, h) in [(17.0, 1.0), (1.0, 17.0)] {
                stage.draw(Draw::Rect {
                    x: cursor.x - w / 2.0,
                    y: cursor.y - h / 2.0,
                    w,
                    h,
                    color,
                    alpha: 1.0,
                    radius: 0.0,
                });
            }
            stage.draw(Draw::Label(Label::new(
                name,
                cursor.x + 10.0,
                cursor.y + 4.0,
                12.0,
                color,
            )));
        }
        // Along the bottom of the window, whatever its size.
        let (w, h) = stage.size();
        let help = format!(
            "{w:.0}x{h:.0} at UI scale {:.1} ({:.3} screen pixels each): - and = to change it",
            stage.ui_scale(),
            stage.pixel_scale()
        );
        stage.draw(Draw::Label(Label::new(
            help,
            16.0,
            h - 30.0,
            14.0,
            0x888888,
        )));
        if let Err(e) = window.present(&stage) {
            eprintln!("{e}");
            return ExitCode::FAILURE;
        }
    }
    ExitCode::SUCCESS
}
