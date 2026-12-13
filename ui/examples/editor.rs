//! An editor's properties beside a viewport that shows them: a box moved,
//! turned, sized and coloured by the panels. Every widget responds; - and
//! = change the UI scale.
//!
//! ```sh
//! cargo run -p stage-ui --example editor
//! ```

use std::path::Path;
use std::process::ExitCode;

use stage::input::{InputMap, Key};
use stage::{Config, Draw, Engine, Filter, Fit, Stage, Vfs, Window};
use stage_ui::{widgets, Color, Frame, Num, Rect, Theme, Ui};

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
    opacity: f32,
    mass: f32,
    simulate: bool,
    background: Color,
    resets: u32,
}

impl Default for Thing {
    fn default() -> Thing {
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
            name: "Crate".to_string(),
            roughness: 0.35,
            opacity: 1.0,
            mass: 12.0,
            simulate: false,
            background: Color::rgb(0x28282A),
            resets: 0,
        }
    }
}

/// The properties area: tabs down its side, and the chosen tab's panels.
fn properties(
    ui: &mut Ui,
    stage: &mut Stage<Action>,
    body: Rect,
    t: &mut Thing,
    tab: &mut usize,
) -> bool {
    let theme = ui.theme;
    let icons = ui.icons;
    let m = theme.metrics;
    let mut f = ui.frame(stage);
    let p = f.painter();
    let (header, rest) = widgets::area(p, body);
    let title = Rect::new(header.x + m.pad, header.y, header.w, header.h);
    let names = ["Object", "Material", "Physics", "Scene"];
    p.text(title, names[*tab], theme.text, stage::Align::Left);

    let pad = m.gap * 2.0;
    let strip = Rect::new(rest.x + 4.0, rest.y + pad, m.row + 6.0, rest.h);
    let tab_icons = [icons.object, icons.material, icons.physics, icons.scene];
    f.tabs(strip, tab, &tab_icons);
    let x = strip.right() + m.gap;
    f.begin_region(Rect::new(x, rest.y + pad, rest.right() - x - pad, rest.h));
    match *tab {
        0 => object(&mut f, t, &icons),
        1 => material(&mut f, t),
        2 => physics(&mut f, t),
        _ => scene(&mut f, t),
    }
    f.end_region();
    let wants = f.wants_input();
    f.finish();
    wants
}

fn object(f: &mut Frame<Action>, t: &mut Thing, icons: &stage_ui::Icons) {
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
        f.vector("Location", &mut t.location, metres);
        f.space();
        f.vector("Rotation", &mut t.rotation, degrees);
        f.space();
        f.vector("Scale", &mut t.scale, scale);
        f.space();
        let modes = ["XYZ Euler", "Quaternion", "Axis angle"];
        f.menu("Mode", &mut t.mode, &modes);
        f.end_panel();
    }
    if f.begin_panel("Visibility") {
        f.row("Shown, locked", 2);
        f.icon_toggle("shown", icons.eye, &mut t.visible);
        f.icon_toggle("locked", icons.lock, &mut t.locked);
        f.checkbox("Casts a shadow", &mut t.shadow);
        f.space();
        f.choice("Mirror", &mut t.mirror, &["None", "X", "Y"]);
        f.end_panel();
    }
}

fn material(f: &mut Frame<Action>, t: &mut Thing) {
    if f.begin_panel("Surface") {
        if f.menu("Preset", &mut t.surface, &SURFACES) {
            t.base = Color::rgb(COLOURS[t.surface]);
        }
        f.color("Base colour", &mut t.base);
        f.text("Name", &mut t.name);
        f.space();
        f.slider("Roughness", &mut t.roughness, 0.0, 1.0);
        f.slider("Opacity", &mut t.opacity, 0.0, 1.0);
        f.row("", 2);
        if f.button("Reset") {
            *t = Thing {
                resets: t.resets + 1,
                ..Thing::default()
            };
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

fn viewport(stage: &mut Stage<Action>, theme: &Theme, r: Rect, t: &Thing) {
    let m = theme.metrics;
    stage.draw(Draw::RoundRect(stage::RoundRect {
        radius: m.panel_radius,
        ..stage::RoundRect::new(r.x, r.y, r.w, r.h, t.background.hex())
    }));
    if !t.visible {
        return;
    }
    // The box, seen from above: X right, Y up the screen.
    let (cx, cy) = (r.x + r.w * 0.5, r.y + r.h * 0.5);
    let unit = 60.0;
    let x = cx + t.location[0] * unit;
    let y = cy - t.location[1] * unit;
    let (w, h) = (unit * t.scale[0], unit * t.scale[1]);
    let (s, c) = t.rotation[2].to_radians().sin_cos();
    let corner = |dx: f32, dy: f32| [x + dx * c - dy * s, y + dx * s + dy * c];
    let pts = [
        corner(-w / 2.0, -h / 2.0),
        corner(w / 2.0, -h / 2.0),
        corner(w / 2.0, h / 2.0),
        corner(-w / 2.0, h / 2.0),
    ];
    let [_, cr, cg, cb] = t.base.hex().to_be_bytes();
    let shine = 1.0 - t.roughness * 0.5;
    let rgba = [
        cr as f32 / 255.0 * shine,
        cg as f32 / 255.0 * shine,
        cb as f32 / 255.0 * shine,
        t.opacity,
    ];
    let premul = [
        rgba[0] * rgba[3],
        rgba[1] * rgba[3],
        rgba[2] * rgba[3],
        rgba[3],
    ];
    if t.shadow {
        stage.draw(Draw::Shadow {
            x: x - w / 2.0,
            y: y - h / 2.0 + 8.0,
            w,
            h,
            blur: 18.0,
            color: 0,
            alpha: 0.6 * t.opacity,
        });
    }
    stage.draw(Draw::Mesh(stage::Mesh2d {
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
    stage.draw(Draw::Label(label));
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
    let mut thing = Thing::default();
    let mut tab = 0;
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
        let (props, rest) = screen.cut_right(340.0_f32.min(w * 0.5));
        let view = Rect::new(rest.x, rest.y, rest.w - gap, rest.h);
        viewport(&mut stage, &ui.theme, view, &thing);
        properties(&mut ui, &mut stage, props, &mut thing, &mut tab);
        stage.end_tick();
        if let Err(e) = window.present(&stage) {
            eprintln!("{e}");
            return ExitCode::FAILURE;
        }
    }
    ExitCode::SUCCESS
}
