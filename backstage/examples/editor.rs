//! An editor tiled into areas: a viewport showing a box, a log of what
//! changed beneath it, and the box's properties beside them. Drag the gaps
//! between areas to resize them, and right-click a header to change what
//! an area shows, split it or close it; the layout is kept for next time.
//! - and = change the UI scale.
//!
//! ```sh
//! cargo run -p backstage --example editor
//! ```

use std::path::Path;
use std::process::ExitCode;

use backstage::{Areas, Split};
use backstage::{Color, Frame, Num, Rect, Theme, Ui};
use stage::camera::OrbitCamera;
use stage::input::{InputMap, Key};
use stage::math::{Mat4, Quat, Vec2, Vec3};
use stage::scene::{Instance, Light, Scene3d};
use stage::{Config, Draw, Engine, Filter, Fit, Stage, Vfs, Window};

#[derive(Clone, Copy, PartialEq, Eq, Hash)]
enum Action {}

fn bindings(_: &mut InputMap<Action>) {}

const CONFIG: Config<Action> = Config {
    title: "Backstage Editor",
    app_id: "stage.backstage-editor",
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
#[derive(Clone, PartialEq)]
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
    icons: backstage::Icons,
}

impl Thing {
    fn new(icons: backstage::Icons) -> Thing {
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
            background: Color::rgb(0x3A3A3E),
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
    let strip = Rect::new(body.x, body.y, m.row + 10.0, body.h);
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
        f.color("Floor", &mut t.background);
        f.end_panel();
    }
}

/// The 3D the viewport draws with, made once.
struct Models {
    cube: stage::scene::ModelId,
    /// A cube that blends, for a see-through box and soft shadows.
    glass: stage::scene::ModelId,
    floor: stage::scene::ModelId,
}

impl Models {
    fn new(stage: &mut Stage<Action>) -> Models {
        use stage::{model, scene};
        let white = [1.0, 1.0, 1.0, 1.0];
        Models {
            cube: stage.add_model(scene::solid(model::cube(1.0), white)),
            glass: stage.add_model(scene::solid(model::cube(1.0), [1.0, 1.0, 1.0, 0.999])),
            floor: stage.add_model(scene::solid(model::plane(40.0, 40.0, 1), white)),
        }
    }
}

/// Linear RGBA from a colour, for a 3D tint.
fn linear(c: Color, alpha: f32) -> [f32; 4] {
    let [_, r, g, b] = c.hex().to_be_bytes();
    let lin = |v: u8| (v as f32 / 255.0).powf(2.2);
    [lin(r), lin(g), lin(b), alpha]
}

/// The viewport: the box on a floor grid in 3D, seen by a camera that a
/// drag turns round it and the wheel moves nearer or further. The editor's
/// X and Y run across the floor and Z up, as modelling tools have them;
/// Stage's Y is up, so Z becomes its Y and Y its -Z.
fn viewport(
    f: &mut Frame<Action>,
    body: Rect,
    t: &Thing,
    view: &ViewOptions,
    models: &Models,
    orbit: &mut OrbitCamera,
) {
    let hold = f.hold("viewport", body);
    if hold.held {
        orbit.rotate(-hold.motion.0 * 0.01, hold.motion.1 * 0.01);
        // Above the floor, which is seen from one side only.
        orbit.pitch = orbit.pitch.max(0.05);
    }
    if hold.scroll != 0.0 {
        orbit.zoom(1.1f32.powf(hold.scroll));
    }
    let camera = orbit.camera();
    let e = f.painter().engine();
    e.scene(Scene3d {
        camera,
        light: Light::default(),
        viewport: Some([body.x, body.y, body.w, body.h]),
    });

    // The floor, its grid every metre, and the two axes along it.
    e.draw3d(Instance {
        tint: linear(t.background, 1.0),
        ..Instance::new(models.floor, Mat4::IDENTITY)
    });
    let line = |from: Vec3, size: Vec3, tint: [f32; 4]| Instance {
        tint,
        ..Instance::new(
            models.cube,
            Mat4::from_scale_rotation_translation(size, Quat::IDENTITY, from),
        )
    };
    let faint = linear(t.background.shade(18), 1.0);
    for i in (-10..=10).filter(|_| view.grid) {
        let at = i as f32;
        let (along_x, along_z) = match i {
            0 => (
                linear(Color::rgb(0xB04848), 1.0),
                linear(Color::rgb(0x5E9440), 1.0),
            ),
            _ => (faint, faint),
        };
        e.draw3d(line(
            Vec3::new(0.0, 0.002, at),
            Vec3::new(20.0, 0.004, 0.02),
            along_x,
        ));
        e.draw3d(line(
            Vec3::new(at, 0.002, 0.0),
            Vec3::new(0.02, 0.004, 20.0),
            along_z,
        ));
    }
    if !t.visible {
        return;
    }

    // The box: sitting on the floor at its place, turned and sized.
    let [x, y, z] = t.location;
    let [sx, sy, sz] = t.scale;
    let [rx, ry, rz] = t.rotation.map(f32::to_radians);
    let turn = Quat::from_rotation_y(rz) * Quat::from_rotation_z(-ry) * Quat::from_rotation_x(rx);
    let at = Vec3::new(x, z + sz * 0.5, -y);
    let size = Vec3::new(sx, sz, sy);
    let alpha = t.base.alpha();
    let shine = 1.0 - t.roughness * 0.4;
    let mut tint = linear(t.base, alpha);
    for c in &mut tint[..3] {
        *c *= shine;
    }
    let model = if alpha < 1.0 {
        models.glass
    } else {
        models.cube
    };
    let transform = Mat4::from_scale_rotation_translation(size, turn, at);
    e.draw3d(Instance {
        tint,
        ..Instance::new(model, transform)
    });
    // Stage's 3D has no shadows yet; a soft dark patch under the box,
    // turned as it is, stands in for one.
    if t.shadow {
        let patch = Mat4::from_scale_rotation_translation(
            Vec3::new(sx * 1.15, 0.002, sy * 1.15),
            Quat::from_rotation_y(rz),
            Vec3::new(x, 0.006, -y),
        );
        e.draw3d(Instance {
            tint: [0.0, 0.0, 0.0, 0.45 * alpha],
            ..Instance::new(models.glass, patch)
        });
    }
    // Its name, beneath it on the screen.
    let size2 = Vec2::new(body.w, body.h);
    if let Some(p) = camera.project(Vec3::new(x, z, -y), size2) {
        let mut label =
            stage::Label::new(&t.name, body.x + p.x, body.y + p.y + 8.0, 14.0, 0xE2E2E4);
        label.align = stage::Align::Center;
        f.painter().draw(Draw::Label(label));
    }
}

/// How the viewports draw: the editor's own settings, not the box's.
struct ViewOptions {
    grid: bool,
    /// The camera every viewport starts from, and returns to on Reset view.
    camera: usize,
}

/// The cameras View > Camera offers: name, yaw and pitch.
const CAMERAS: [(&str, f32, f32); 3] = [
    ("Front", 0.0, 0.05),
    ("Top", 0.0, 1.5),
    ("Angled", 0.6, 0.45),
];

/// Presets File > Open offers: a name and a surface.
const OPEN: [(&str, usize); 3] = [("Crate", 0), ("Barrel", 1), ("Tyre", 2)];

/// The areas the editor starts with: the viewport over the log, beside
/// the properties.
fn default_layout() -> Areas {
    Areas::split(
        Split::Across,
        0.72,
        Areas::split(Split::Down, 0.75, Areas::area(0), Areas::area(1)),
        Areas::area(2),
    )
}

/// What the menu bar asks of the rest of the editor.
enum Ask {
    Quit,
    ResetView,
    ResetLayout,
}

/// The bar of menus across the top. Picks that only change the box or
/// the view happen here; the rest come back as an [`Ask`].
fn menu_bar(
    f: &mut Frame<Action>,
    r: Rect,
    t: &mut Thing,
    kept: &mut Thing,
    view: &mut ViewOptions,
    log: &mut Log,
) -> Option<Ask> {
    let mut ask = None;
    let dirty = t != kept;
    f.begin_menu_bar(r);
    if f.begin_menu("File") {
        if f.menu_item("New box", "Ctrl+N", true) {
            *t = Thing::new(t.icons);
            log.note("New box".to_string());
        }
        if f.begin_submenu("Open") {
            for (name, surface) in OPEN {
                if f.menu_item(name, "", true) {
                    *t = Thing::new(t.icons);
                    t.name = name.to_string();
                    t.surface = surface;
                    t.base = Color::rgb(COLOURS[surface]);
                    *kept = t.clone();
                    log.note(format!("Opened {name}"));
                }
            }
            f.end_menu();
        }
        f.menu_separator();
        if f.menu_item("Save", "Ctrl+S", dirty) {
            *kept = t.clone();
            log.note(format!("Saved {}", t.name));
        }
        if f.menu_item("Revert", "", dirty) {
            *t = kept.clone();
            log.note("Reverted".to_string());
        }
        f.menu_separator();
        if f.menu_item("Quit", "Ctrl+Q", true) {
            ask = Some(Ask::Quit);
        }
        f.end_menu();
    }
    if f.begin_menu("Edit") {
        // Greyed: the demo keeps no history.
        f.menu_item("Undo", "Ctrl+Z", false);
        f.menu_item("Redo", "Ctrl+Y", false);
        f.menu_separator();
        if f.menu_item("Reset transform", "", true) {
            let fresh = Thing::new(t.icons);
            (t.location, t.rotation, t.scale) = (fresh.location, fresh.rotation, fresh.scale);
            log.note("Reset transform".to_string());
        }
        f.end_menu();
    }
    if f.begin_menu("View") {
        f.menu_check("Grid", &mut view.grid);
        f.menu_check("Shadows", &mut t.shadow);
        f.menu_separator();
        if f.begin_submenu("Camera") {
            for (i, (name, _, _)) in CAMERAS.iter().enumerate() {
                let mut on = view.camera == i;
                if f.menu_check(name, &mut on) {
                    view.camera = i;
                    ask = Some(Ask::ResetView);
                }
            }
            f.end_menu();
        }
        if f.menu_item("Reset view", "", true) {
            ask = Some(Ask::ResetView);
        }
        if f.menu_item("Reset layout", "", true) {
            ask = Some(Ask::ResetLayout);
        }
        f.end_menu();
    }
    if f.begin_menu("Help") {
        if f.menu_item("About Backstage", "", true) {
            log.note("Backstage: an editor toolkit for Stage games".to_string());
        }
        f.end_menu();
    }
    f.end_menu_bar();
    ask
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
    // The box as last saved, to tell when it has changed.
    let mut kept = thing.clone();
    let mut view = ViewOptions {
        grid: true,
        camera: 2,
    };
    let models = Models::new(&mut stage);
    // Each viewport turns its own camera, by its area's number.
    let mut orbits: Vec<OrbitCamera> = Vec::new();
    let first_orbit = OrbitCamera {
        target: Vec3::new(0.0, 0.5, 0.0),
        distance: 7.0,
        pitch: 0.45,
        yaw: 0.6,
        ..OrbitCamera::default()
    };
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
        .unwrap_or_else(default_layout);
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
        // The menus' shortcuts, but not while typing.
        if !ui.typing() && stage.devices().key_down(Key::LeftCtrl) {
            let presses = stage.presses().to_vec();
            if presses.contains(&Key::S) && thing != kept {
                kept = thing.clone();
                log.note(format!("Saved {}", thing.name));
            }
            if presses.contains(&Key::N) {
                thing = Thing::new(ui.icons);
                log.note("New box".to_string());
            }
            if presses.contains(&Key::Q) {
                stage.quit();
            }
        }
        stage.clear_draws();
        let (w, h) = stage.size();
        let m = ui.theme.metrics;
        let gap = m.area_gap;
        let bar = Rect::new(0.0, 0.0, w, m.row + 6.0);
        let screen = Rect::new(
            gap,
            bar.bottom() + gap,
            w - 2.0 * gap,
            h - bar.h - 2.0 * gap,
        );
        let mut f = ui.frame(&mut stage);
        match menu_bar(&mut f, bar, &mut thing, &mut kept, &mut view, &mut log) {
            Some(Ask::Quit) => f.painter().engine().quit(),
            Some(Ask::ResetView) => {
                let (_, yaw, pitch) = CAMERAS[view.camera];
                orbits = vec![
                    OrbitCamera {
                        yaw,
                        pitch,
                        ..first_orbit
                    };
                    orbits.len()
                ];
                log.note(format!("{} view", CAMERAS[view.camera].0));
            }
            Some(Ask::ResetLayout) => {
                areas = default_layout();
                log.note("Reset layout".to_string());
            }
            None => {}
        }
        for placed in f.areas(&mut areas, screen) {
            // A viewport's body is left open for its 3D beneath.
            let body = if placed.kind == 0 {
                f.editor_area_open(&mut areas, &placed, &KINDS)
            } else {
                f.editor_area(&mut areas, &placed, &KINDS)
            };
            // Two areas may show one editor; each keeps its own scroll.
            f.push_id(placed.index);
            match placed.kind {
                0 => {
                    if orbits.len() <= placed.index {
                        orbits.resize(placed.index + 1, first_orbit);
                    }
                    let orbit = &mut orbits[placed.index];
                    viewport(&mut f, body, &thing, &view, &models, orbit);
                }
                1 => log_area(&mut f, body, &log),
                _ => properties(&mut f, body, &mut thing, &mut tab, &mut log),
            }
            f.pop_id();
        }
        f.finish();
        // Keep the layout once a change is done, not every frame of a drag.
        let layout = areas.to_text();
        let dragging = stage
            .devices()
            .primary()
            .down(stage::input::MouseButton::Left);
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
