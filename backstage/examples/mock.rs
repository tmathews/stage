//! A still picture of an editor: a properties area beside a viewport, with
//! every widget in each of its states, for tuning the look. Nothing
//! responds yet but the UI scale: - and = change it.
//!
//! ```sh
//! cargo run -p backstage --example mock
//! ```

use std::path::Path;
use std::process::ExitCode;

use backstage::paint::{joined_column, joined_row, Painter, Rect};
use backstage::widgets::{self, State};
use backstage::{Icons, Theme};
use stage::input::{InputMap, Key};
use stage::{Align, Config, Corners, Engine, Filter, Fit, FontId, Stage, Vfs, Window};

#[derive(Clone, Copy, PartialEq, Eq, Hash)]
enum Action {}

fn bindings(_: &mut InputMap<Action>) {}

const CONFIG: Config<Action> = Config {
    title: "Backstage Mock",
    app_id: "stage.backstage-mock",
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
    quit: &[Key::Escape],
};

/// Rows down a panel's body.
struct Rows {
    r: Rect,
    row: f32,
    gap: f32,
}

impl Rows {
    fn next(&mut self) -> Rect {
        let (top, rest) = self.r.cut_top(self.row);
        self.r = rest.cut_top(self.gap).1;
        top
    }

    /// The next `n` rows as one block, joined with no gap.
    fn block(&mut self, p: &Painter<Action>, n: usize) -> Vec<Rect> {
        let rows = p.join_rows(self.r, n, self.row);
        self.r = self.r.cut_top(self.row * n as f32 + self.gap).1;
        rows
    }

    fn space(&mut self) {
        self.r = self.r.cut_top(self.gap * 2.0).1;
    }
}

/// How tall a panel is for `rows` rows in `groups` (single rows and
/// joined blocks), with `spaces` wider gaps between some.
fn panel_height(t: &Theme, rows: usize, groups: usize, spaces: usize) -> f32 {
    let m = t.metrics;
    let body = rows as f32 * m.row + groups as f32 * m.gap + spaces as f32 * m.gap * 2.0;
    m.panel_header + m.gap * 3.0 + body
}

/// Three joined numbers under one property name, as X, Y and Z.
fn vector(
    p: &mut Painter<Action>,
    rows: &mut Rows,
    name: &str,
    values: [&str; 3],
    states: [State; 3],
) {
    for (i, r) in rows.block(p, 3).into_iter().enumerate() {
        let label = if i == 0 { name } else { "" };
        let field = widgets::property(p, r, label);
        let axis = ["X", "Y", "Z"][i];
        widgets::number(p, field, joined_column(i, 3), axis, values[i], states[i]);
    }
}

fn properties(p: &mut Painter<Action>, body: Rect, icons: &Icons) {
    let t = p.theme;
    let m = t.metrics;
    let tabs_w = m.row + 10.0;
    let (tabs, content) = body.cut_left(tabs_w);

    // Tabs down the side, in their own darker gutter.
    p.fill(tabs, t.tab_gutter, m.panel_radius, Corners::BOTTOM_LEFT);
    let mut y = tabs.y + m.gap * 2.0;
    let tab_icons = [icons.object, icons.material, icons.physics, icons.scene];
    for (i, &icon) in tab_icons.iter().enumerate() {
        let side = tabs.w - 4.0;
        let r = Rect::new(tabs.x + 4.0, y, side, side);
        let s = if i == 2 { State::HOVER } else { State::IDLE };
        widgets::tab_icon(p, r, icon, i == 0, s);
        y += side + m.gap;
    }

    let mut y = content.y + m.gap * 2.0;
    let x = content.x + m.gap * 2.0;
    let w = content.w - m.gap * 4.0;
    let mut place = |rows: usize, groups: usize, spaces: usize| {
        let h = panel_height(&t, rows, groups, spaces);
        let r = Rect::new(x, y, w, h);
        y += h + m.gap * 2.0;
        r
    };

    // Transform: joined columns of numbers, one hovered, one pressed.
    let r = place(10, 4, 3);
    let body = widgets::panel(p, r, "Transform", true, false);
    let mut rows = Rows {
        r: body,
        row: m.row,
        gap: m.gap,
    };
    let idle = [State::IDLE; 3];
    vector(p, &mut rows, "Location", ["1.25 m", "0 m", "-3.5 m"], idle);
    rows.space();
    vector(
        p,
        &mut rows,
        "Rotation",
        ["0°", "45°", "90°"],
        [State::IDLE, State::HOVER, State::IDLE],
    );
    rows.space();
    // The scale's Y is being typed into.
    let block = rows.block(p, 3);
    for (i, r) in block.into_iter().enumerate() {
        let field = widgets::property(p, r, if i == 0 { "Scale" } else { "" });
        let corners = joined_column(i, 3);
        if i == 1 {
            widgets::text_field(p, field, corners, "1.5", Some(3), None, 0.0, State::ACTIVE);
        } else {
            widgets::number(p, field, corners, ["X", "Y", "Z"][i], "1.000", State::IDLE);
        }
    }
    rows.space();
    let field = widgets::property(p, rows.next(), "Mode");
    widgets::menu(p, field, Corners::ALL, "XYZ Euler", State::IDLE);

    // Visibility: ticks and a joined row of toggles.
    let r = place(4, 4, 1);
    let body = widgets::panel(p, r, "Visibility", true, true);
    let mut rows = Rows {
        r: body,
        row: m.row,
        gap: m.gap,
    };
    let field = widgets::property(p, rows.next(), "");
    widgets::checkbox(p, field, "Show in viewports", true, State::IDLE);
    let field = widgets::property(p, rows.next(), "");
    widgets::checkbox(p, field, "Show in renders", false, State::HOVER);
    let field = widgets::property(p, rows.next(), "");
    widgets::checkbox(p, field, "Selectable", true, State::DISABLED);
    rows.space();
    let field = widgets::property(p, rows.next(), "Mirror");
    for (i, c) in p.join_columns(field, 3).into_iter().enumerate() {
        let on = i == 1;
        let s = if i == 2 { State::HOVER } else { State::IDLE };
        widgets::toggle(p, c, joined_row(i, 3), ["X", "Y", "Z"][i], on, s);
    }

    // Material: a menu, sliders, a name and buttons.
    let r = place(7, 7, 1);
    let body = widgets::panel(p, r, "Material", true, false);
    let mut rows = Rows {
        r: body,
        row: m.row,
        gap: m.gap,
    };
    let field = widgets::property(p, rows.next(), "Surface");
    widgets::menu(p, field, Corners::ALL, "Brushed steel", State::HOVER);
    let field = widgets::property(p, rows.next(), "Name");
    widgets::text_field(
        p,
        field,
        Corners::ALL,
        "Hull plating",
        None,
        None,
        0.0,
        State::IDLE,
    );
    rows.space();
    let field = widgets::property(p, rows.next(), "Roughness");
    widgets::slider(p, field, Corners::ALL, "", "0.350", 0.35, State::IDLE);
    let field = widgets::property(p, rows.next(), "Metallic");
    widgets::slider(p, field, Corners::ALL, "", "1.000", 1.0, State::HOVER);
    let field = widgets::property(p, rows.next(), "Opacity");
    widgets::slider(p, field, Corners::ALL, "", "0.800", 0.8, State::DISABLED);
    let field = widgets::property(p, rows.next(), "");
    let states = [State::IDLE, State::HOVER, State::ACTIVE];
    for (i, c) in p.join_columns(field, 3).into_iter().enumerate() {
        let name = ["New", "Copy", "Remove"][i];
        widgets::button(p, c, joined_row(i, 3), name, states[i]);
    }
    let field = widgets::property(p, rows.next(), "");
    widgets::button(p, field, Corners::ALL, "Apply to all", State::IDLE);

    // Physics, folded away.
    let r = Rect::new(x, y, w, m.panel_header);
    widgets::panel(p, r, "Physics", false, false);
}

fn viewport(p: &mut Painter<Action>, header: Rect, body: Rect) {
    let t = p.theme;
    let m = t.metrics;
    let mut x = header.x + m.pad;
    for name in ["View", "Select", "Add", "Object"] {
        let w = p.text_width(name) + m.pad * 2.0;
        let r = Rect::new(x, header.y + 3.0, w, header.h - 6.0);
        if name == "Select" {
            p.fill(r, t.menu.fill_hover, m.radius, Corners::ALL);
        }
        p.text(r, name, t.text, Align::Center);
        x += w;
    }
    // A floor grid, so the area reads as a viewport.
    let step = 48.0;
    let line = t.region.shade(8);
    let hair = p.hairline();
    let mut gx = p.snap(body.x + step);
    while gx < body.right() {
        p.fill(
            Rect::new(gx, body.y, hair, body.h),
            line,
            0.0,
            Corners::NONE,
        );
        gx = p.snap(gx + step);
    }
    let mut gy = p.snap(body.y + step);
    while gy < body.bottom() {
        p.fill(
            Rect::new(body.x, gy, body.w, hair),
            line,
            0.0,
            Corners::NONE,
        );
        gy = p.snap(gy + step);
    }
}

fn draw(stage: &mut Stage<Action>, theme: &Theme, font: FontId, icons: &Icons) {
    let (w, h) = stage.size();
    let gap = theme.metrics.area_gap;
    let props_w = 340.0_f32.min(w * 0.5);
    let mut p = Painter::new(stage, *theme, font);
    let screen = Rect::new(gap, gap, w - 2.0 * gap, h - 2.0 * gap);
    let (props, rest) = screen.cut_right(props_w);
    let view = Rect::new(rest.x, rest.y, rest.w - gap, rest.h);

    let (header, body) = widgets::area(&mut p, view);
    viewport(&mut p, header, body);
    let (header, body) = widgets::area(&mut p, props);
    let title = Rect::new(header.x + theme.metrics.pad, header.y, header.w, header.h);
    p.text(title, "Properties", theme.text, Align::Left);
    properties(&mut p, body, icons);
    p.finish();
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
    let font = match backstage::font(&mut stage) {
        Ok(font) => font,
        Err(e) => {
            eprintln!("{e}");
            return ExitCode::FAILURE;
        }
    };
    let theme = Theme::dark();
    let icons = Icons::load(&mut stage);
    while window.poll(&mut stage) {
        let step = match stage.presses() {
            p if p.contains(&Key::Equal) => 0.25,
            p if p.contains(&Key::Minus) => -0.25,
            _ => 0.0,
        };
        if step != 0.0 {
            let scale = stage.ui_scale() + step;
            stage.set_ui_scale(Some(scale));
        }
        stage.end_tick();
        stage.clear_draws();
        draw(&mut stage, &theme, font, &icons);
        if let Err(e) = window.present(&stage) {
            eprintln!("{e}");
            return ExitCode::FAILURE;
        }
    }
    ExitCode::SUCCESS
}
