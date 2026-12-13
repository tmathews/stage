//! An editor tiled into areas: a viewport showing a box, a log of what
//! changed beneath it, and the box's properties beside them. Drag the gaps
//! between areas to resize them, and right-click a header to change what
//! an area shows, split it or close it; the layout is kept for next time.
//! - and = change the UI scale.
//!
//! ```sh
//! cargo run -p stage-ui --example editor
//! ```

use std::path::Path;
use std::process::ExitCode;

use stage::input::{InputMap, Key};
use stage::{Config, Draw, Engine, Filter, Fit, Stage, Vfs, Window};
use stage_ui::{widgets, Color, Frame, Num, Rect, Theme, Ui};
use stage_ui::{Areas, Split};

#[derive(Clone, Copy, PartialEq, Eq, Hash)]
enum Action {}

fn bindings(_: &mut InputMap<Action>) {}

const CONFIG: Config<Action> = Config {
    title: "Stage UI Editor",
    app_id: "stage.ui-editor",
    window: (1280, 760),
    fit: Fit::Window,
    width: 1280.0,
    height: 760.0,
    clear: [0.086, 0.086, 0.09, 1.0],
    filter: Filter::Linear,
    images: "images",
    audio: "audio",
    font: None,
    fallback_fonts: &[],
    volume: 1.0,
    bindings,
    // Escape cancels typing and closes menus, so it doesn't quit.
    quit: &[],
};

/// The editors an area can show.
const KINDS: [&str; 3] = ["Viewport", "Log", "Properties"];

const SURFACES: [&str; 4] = ["Brushed steel", "Painted wood", "Rubber", "Glass"];
const COLOURS: [u32; 4] = [0x9AA3AD, 0xB5653A, 0x2E2E30, 0x8FC6E0];

/// What the panels edit.
struct Thing {
    location: [f32; 3],
    rotation: [f32; 3],
    scale: [f32; 3],
    mode: usize,
    visible: bool,
    locked: bool,
    shadow: bool,
    mirror: usize,
    surface: usize,
    base: Color,
    name: String,
    roughness: f32,
    mass: f32,
    simulate: bool,
    background: Color,
    resets: u32,
    icons: stage_ui::Icons,
}

impl Thing {
    fn new(icons: stage_ui::Icons) -> Thing {
        Thing {
            location: [0.0, 0.0, 0.0],
            rotation: [0.0, 0.0, 20.0],
            scale: [1.0, 1.0, 1.0],
            mode: 0,
            visible: true,
            locked: false,
            shadow: true,
            mirror: 0,
            surface: 0,
            base: Color::rgb(COLOURS[0]),
            name: "Crate of assorted spare parts".to_string(),
            roughness: 0.35,
            mass: 12.0,
            simulate: false,
            background: Color::rgb(0x28282A),
            resets: 0,
            icons,
        }
    }
}

/// The properties area: tabs down its side, and the chosen tab's panels
/// scrolling beside them.
fn properties(f: &mut Frame<Action>, body: Rect, t: &mut Thing, tab: &mut usize, log: &mut Log) {
    let m = f.painter().theme.metrics;
    let icons = t.icons;
    let names = ["Object", "Material", "Physics", "Scene"];
    let pad = m.gap * 2.0;
    let strip = Rect::new(body.x + 4.0, body.y + pad, m.row + 6.0, body.h - pad);
    let tab_icons = [icons.object, icons.material, icons.physics, icons.scene];
    if f.tabs(strip, tab, &tab_icons) {
        log.note(format!("Showing {}", names[*tab].to_lowercase()));
    }
    let x = strip.right();
    f.begin_scroll(names[*tab], Rect::new(x, body.y, body.right() - x, body.h));
    match *tab {
        0 => object(f, t, log),
        1 => material(f, t, log),
        2 => physics(f, t),
        _ => scene(f, t),
    }
    f.end_scroll();
}

/// What's changed, newest last.
#[derive(Default)]
struct Log(Vec<String>);

impl Log {
    /// Add a line, unless it repeats the last, as a drag would every frame.
    fn note(&mut self, line: String) {
        if self.0.last() != Some(&line) {
            self.0.push(line);
        }
    }
}

fn log_area(f: &mut Frame<Action>, body: Rect, log: &Log) {
    f.begin_scroll("log", body);
    if log.0.is_empty() {
        f.label("Nothing has changed yet.");
    }
    for (i, line) in log.0.iter().enumerate() {
        f.label(&format!("{:>3}  {line}", i + 1));
    }
    f.end_scroll();
}

fn object(f: &mut Frame<Action>, t: &mut Thing, log: &mut Log) {
    let icons = t.icons;
    if f.begin_panel("Transform") {
        let metres = Num {
            unit: " m",
            decimals: 2,
            ..Num::default()
        };
        let degrees = Num {
            unit: "°",
            decimals: 1,
            speed: 0.5,
            step: 5.0,
            ..Num::default()
        };
        let scale = Num {
            min: 0.05,
            ..Num::default()
        };
        if f.vector("Location", &mut t.location, metres) {
            let [x, y, _] = t.location;
            log.note(format!("Moved to {x:.2}, {y:.2}"));
        }
        f.space();
        if f.vector("Rotation", &mut t.rotation, degrees) {
            log.note(format!("Turned to {:.1}°", t.rotation[2]));
        }
        f.space();
        f.vector("Scale", &mut t.scale, scale);
        f.space();
        let modes = ["XYZ Euler", "Quaternion", "Axis angle"];
        f.menu("Mode", &mut t.mode, &modes);
        f.end_panel();
    }
    if f.begin_panel("Visibility") {
        f.row("Shown, locked", 2);
        if f.icon_toggle("shown", icons.eye, &mut t.visible) {
            log.note(if t.visible { "Shown" } else { "Hidden" }.to_string());
        }
        f.icon_toggle("locked", icons.lock, &mut t.locked);
        f.checkbox("Casts a shadow", &mut t.shadow);
        f.space();
        f.choice("Mirror", &mut t.mirror, &["None", "X", "Y"]);
        f.end_panel();
    }
}

fn material(f: &mut Frame<Action>, t: &mut Thing, log: &mut Log) {
    if f.begin_panel("Surface") {
        if f.menu("Preset", &mut t.surface, &SURFACES) {
            t.base = Color::rgb(COLOURS[t.surface]);
            log.note(format!("Preset {}", SURFACES[t.surface]));
        }
        if f.color_alpha("Base colour", &mut t.base) {
            log.note(format!("Coloured {}", t.base.to_hex()));
        }
        if f.text("Name", &mut t.name) {
            log.note(format!("Named {}", t.name));
        }
        f.space();
        f.slider("Roughness", &mut t.roughness, 0.0, 1.0);
        f.row("", 2);
        if f.button("Reset") {
            *t = Thing {
                resets: t.resets + 1,
                ..Thing::new(t.icons)
            };
            log.note("Reset".to_string());
        }
        if f.button("Next preset") {
            t.surface = (t.surface + 1) % SURFACES.len();
            t.base = Color::rgb(COLOURS[t.surface]);
        }
        f.end_panel();
    }
    if f.begin_panel("Notes") {
        f.label(&format!("Reset {} times", t.resets));
        f.end_panel();
    }
}

fn physics(f: &mut Frame<Action>, t: &mut Thing) {
    if f.begin_panel("Body") {
        f.checkbox("Simulate", &mut t.simulate);
        let kg = Num {
            unit: " kg",
            decimals: 1,
            speed: 0.1,
            step: 1.0,
            ..Num::range(0.0, 1000.0)
        };
        f.number("Mass", &mut t.mass, kg);
        f.end_panel();
    }
}

fn scene(f: &mut Frame<Action>, t: &mut Thing) {
    if f.begin_panel("World") {
        f.color("Background", &mut t.background);
        f.end_panel();
    }
}

/// The viewport: a floor grid, and the box seen from above on it, X
/// right and Y up the screen.
fn viewport(f: &mut Frame<Action>, body: Rect, t: &Thing) {
    f.begin_clip(body);
    let p = f.painter();
    p.fill(body, t.background, 0.0, stage::Corners::NONE);
    let unit = 60.0;
    let (cx, cy) = (body.x + body.w * 0.5, body.y + body.h * 0.5);
    widgets::grid(p, body, (cx, cy), unit);
    if t.visible {
        draw_box(
            p,
            t,
            cx + t.location[0] * unit,
            cy - t.location[1] * unit,
            unit,
        );
    }
    f.end_clip();
}

fn draw_box(p: &mut stage_ui::Painter<Action>, t: &Thing, x: f32, y: f32, unit: f32) {
    let (w, h) = (unit * t.scale[0], unit * t.scale[1]);
    let (s, c) = (-t.rotation[2]).to_radians().sin_cos();
    let corner = |dx: f32, dy: f32| [x + dx * c - dy * s, y + dx * s + dy * c];
    let pts = [
        corner(-w / 2.0, -h / 2.0),
        corner(w / 2.0, -h / 2.0),
        corner(w / 2.0, h / 2.0),
        corner(-w / 2.0, h / 2.0),
    ];
    let [_, cr, cg, cb] = t.base.hex().to_be_bytes();
    let shine = 1.0 - t.roughness * 0.5;
    let a = t.base.alpha();
    let channel = |v: u8| v as f32 / 255.0 * shine * a;
    let premul = [channel(cr), channel(cg), channel(cb), a];
    if t.shadow {
        p.draw(Draw::Shadow {
            x: x - w / 2.0,
            y: y - h / 2.0 + 8.0,
            w,
            h,
            blur: 18.0,
            color: 0,
            alpha: 0.6 * a,
        });
    }
    p.draw(Draw::Mesh(stage::Mesh2d {
        image: None,
        vertices: pts
            .iter()
            .map(|&pos| stage::MeshVertex {
                pos,
                uv: [0.0, 0.0],
                color: premul,
            })
            .collect(),
        indices: vec![0, 1, 2, 0, 2, 3],
        blend: stage::BlendMode::Normal,
        shade: None,
    }));
    let mut label = stage::Label::new(&t.name, x, y + h * 0.5 + 10.0, 14.0, 0xE2E2E4);
    label.align = stage::Align::Center;
    p.draw(Draw::Label(label));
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
    let files = Vfs::dir(Path::new(env!("CARGO_MANIFEST_DIR")));
    let mut stage = Stage::new(&CONFIG, files, !opts.mute);
    let mut window = match Window::with_options(&CONFIG, &stage, &opts) {
        Ok(window) => window,
        Err(e) => {
            eprintln!("{e}");
            return ExitCode::FAILURE;
        }
    };
    let mut ui = match Ui::new(&mut stage, Theme::dark()) {
        Ok(ui) => ui,
        Err(e) => {
            eprintln!("{e}");
            return ExitCode::FAILURE;
        }
    };
    let mut thing = Thing::new(ui.icons);
    let mut tab = 0;
    let mut log = Log::default();
    // The layout the user left last time, or the viewport over the log,
    // beside the properties. A headless run starts afresh and keeps
    // nothing, so a script plays the same every time.
    let keep = opts.headless.is_none();
    let settings_path = stage::save::user_dir(CONFIG.app_id)
        .map(|d| d.join("settings.txt"))
        .ok()
        .filter(|_| keep);
    let mut settings = settings_path
        .as_deref()
        .and_then(stage::save::Settings::load)
        .unwrap_or_else(|| stage::save::Settings::new(1));
    let mut areas = settings
        .get("layout")
        .and_then(|t| Areas::parse(t).ok())
        .unwrap_or_else(|| {
            Areas::split(
                Split::Across,
                0.72,
                Areas::split(Split::Down, 0.75, Areas::area(0), Areas::area(1)),
                Areas::area(2),
            )
        });
    let mut saved = areas.to_text();
    let writer = stage::save::SaveWriter::new();
    while window.poll(&mut stage) {
        if !ui.typing() {
            let step = match stage.presses() {
                p if p.contains(&Key::Equal) => 0.25,
                p if p.contains(&Key::Minus) => -0.25,
                _ => 0.0,
            };
            if step != 0.0 {
                let scale = stage.ui_scale() + step;
                stage.set_ui_scale(Some(scale));
            }
        }
        stage.clear_draws();
        let (w, h) = stage.size();
        let gap = ui.theme.metrics.area_gap;
        let screen = Rect::new(gap, gap, w - 2.0 * gap, h - 2.0 * gap);
        let mut f = ui.frame(&mut stage);
        for placed in f.areas(&mut areas, screen) {
            let body = f.editor_area(&mut areas, &placed, &KINDS);
            // Two areas may show one editor; each keeps its own scroll.
            f.push_id(placed.index);
            match placed.kind {
                0 => viewport(&mut f, body, &thing),
                1 => log_area(&mut f, body, &log),
                _ => properties(&mut f, body, &mut thing, &mut tab, &mut log),
            }
            f.pop_id();
        }
        f.finish();
        // Keep the layout once a change is done, not every frame of a drag.
        let layout = areas.to_text();
        let dragging = stage.devices().mouse.down(stage::input::MouseButton::Left);
        if layout != saved && !dragging {
            if let Some(path) = &settings_path {
                settings.set("layout", &layout);
                writer.write(path.clone(), settings.to_text().into_bytes());
            }
            saved = layout;
        }
        stage.end_tick();
        if let Err(e) = window.present(&stage) {
            eprintln!("{e}");
            return ExitCode::FAILURE;
        }
    }
    ExitCode::SUCCESS
}
