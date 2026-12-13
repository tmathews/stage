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
use stage_ui::{widgets, Num, Rect, Theme, Ui};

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
    shadow: bool,
    mirror: usize,
    surface: usize,
    name: String,
    roughness: f32,
    opacity: f32,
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
            shadow: true,
            mirror: 0,
            surface: 0,
            name: "Crate".to_string(),
            roughness: 0.35,
            opacity: 1.0,
            resets: 0,
        }
    }
}

fn properties(ui: &mut Ui, stage: &mut Stage<Action>, body: Rect, t: &mut Thing) -> bool {
    let theme = ui.theme;
    let m = theme.metrics;
    let mut f = ui.frame(stage);
    let (header, rest) = body.cut_top(m.area_header);
    let p = f.painter();
    let (header, _) = widgets::area(p, Rect::new(header.x, header.y, header.w, body.h));
    let title = Rect::new(header.x + m.pad, header.y, header.w, header.h);
    p.text(title, "Properties", theme.text, stage::Align::Left);

    let pad = m.gap * 2.0;
    f.begin_region(Rect::new(
        rest.x + pad,
        rest.y + pad,
        rest.w - pad * 2.0,
        rest.h,
    ));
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
        f.menu(
            "Mode",
            &mut t.mode,
            &["XYZ Euler", "Quaternion", "Axis angle"],
        );
        f.end_panel();
    }
    if f.begin_panel("Visibility") {
        f.checkbox("Show in viewports", &mut t.visible);
        f.checkbox("Casts a shadow", &mut t.shadow);
        f.space();
        f.choice("Mirror", &mut t.mirror, &["None", "X", "Y"]);
        f.end_panel();
    }
    if f.begin_panel("Material") {
        f.menu("Surface", &mut t.surface, &SURFACES);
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
        if f.button("Randomise") {
            t.surface = (t.surface + 1) % SURFACES.len();
            t.roughness = (t.roughness + 0.37) % 1.0;
        }
        f.end_panel();
    }
    if f.begin_panel("Notes") {
        f.label(&format!("Reset {} times", t.resets));
        f.end_panel();
    }
    f.end_region();
    let wants = f.wants_input();
    f.finish();
    wants
}

fn viewport(stage: &mut Stage<Action>, theme: &Theme, r: Rect, t: &Thing) {
    let m = theme.metrics;
    stage.draw(Draw::RoundRect(stage::RoundRect {
        radius: m.panel_radius,
        ..stage::RoundRect::new(r.x, r.y, r.w, r.h, theme.region.hex())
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
    let col = COLOURS[t.surface];
    let [_, cr, cg, cb] = col.to_be_bytes();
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
        properties(&mut ui, &mut stage, props, &mut thing);
        stage.end_tick();
        if let Err(e) = window.present(&stage) {
            eprintln!("{e}");
            return ExitCode::FAILURE;
        }
    }
    ExitCode::SUCCESS
}
