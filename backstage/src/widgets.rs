//! How each widget looks in each state, drawn into a box the caller lays
//! out. Interaction decides the state; these only paint it, so a widget
//! looks the same however it came to be hovered or pressed.

use stage::{Align, Corners};

use crate::paint::{Painter, Rect};
use crate::theme::WidgetColors;
use crate::Color;

/// What the pointer and keyboard are doing to a widget.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct State {
    pub hover: bool,
    /// Pressed, or being edited.
    pub active: bool,
    pub disabled: bool,
}

impl State {
    pub const IDLE: State = State {
        hover: false,
        active: false,
        disabled: false,
    };
    pub const HOVER: State = State {
        hover: true,
        active: false,
        disabled: false,
    };
    pub const ACTIVE: State = State {
        hover: true,
        active: true,
        disabled: false,
    };
    pub const DISABLED: State = State {
        hover: false,
        active: false,
        disabled: true,
    };
}

/// A disabled widget's colours fade to this much.
const DISABLED_ALPHA: f32 = 0.45;

fn fade(c: Color, s: State) -> Color {
    if s.disabled {
        c.with_alpha(c.alpha() * DISABLED_ALPHA)
    } else {
        c
    }
}

fn fill_of(c: &WidgetColors, s: State) -> Color {
    let f = if s.disabled {
        c.fill
    } else if s.active {
        c.fill_active
    } else if s.hover {
        c.fill_hover
    } else {
        c.fill
    };
    fade(f, s)
}

fn text_of(c: &WidgetColors, s: State) -> Color {
    fade(if s.active { c.text_active } else { c.text }, s)
}

/// A widget's body: its fill, bevelled, inside its outline.
fn body<A>(p: &mut Painter<A>, r: Rect, c: &WidgetColors, s: State, corners: Corners) {
    let f = fill_of(c, s);
    let half = c.bevel / 2;
    let radius = p.theme.metrics.radius;
    let outline = fade(c.outline, s);
    p.shaded(
        r,
        f.shade(half),
        f.shade(half - c.bevel),
        Some(outline),
        radius,
        corners,
    );
}

/// A button: a body with its label centred.
pub fn button<A>(p: &mut Painter<A>, r: Rect, corners: Corners, label: &str, s: State) {
    let c = p.theme.button;
    body(p, r, &c, s, corners);
    p.text(r, label, text_of(&c, s), Align::Center);
}

/// A button that stays down while `on`: one of a set of options, or a
/// switch.
pub fn toggle<A>(p: &mut Painter<A>, r: Rect, corners: Corners, label: &str, on: bool, s: State) {
    let c = p.theme.toggle;
    let s = State {
        active: s.active || on,
        ..s
    };
    body(p, r, &c, s, corners);
    p.text(r, label, text_of(&c, s), Align::Center);
}

/// A number to drag or type: its name at the left and its value at the
/// right, with arrows at the ends while hovered for stepping it.
pub fn number<A>(
    p: &mut Painter<A>,
    r: Rect,
    corners: Corners,
    label: &str,
    value: &str,
    s: State,
) {
    let c = p.theme.number;
    body(p, r, &c, s, corners);
    let m = p.theme.metrics;
    let arrows = s.hover && !s.active && !s.disabled;
    let inset = if arrows { m.row * 0.75 } else { m.pad };
    let inner = Rect::new(r.x + inset, r.y, (r.w - 2.0 * inset).max(0.0), r.h);
    let text = text_of(&c, s);
    if arrows {
        let (cy, size) = (r.y + r.h * 0.5, m.row * 0.35);
        let item = fade(c.item, s);
        p.chevron_left(r.x + m.row * 0.4, cy, size, item);
        p.chevron(r.right() - m.row * 0.4, cy, size, true, item);
    }
    if label.is_empty() {
        p.text(inner, value, text, Align::Center);
    } else {
        p.text(inner, label, text, Align::Left);
        p.text(inner, value, text, Align::Right);
    }
}

/// A number within limits: [`number`] with a bar filled `fraction` of
/// the way across, its name and value centred together.
pub fn slider<A>(
    p: &mut Painter<A>,
    r: Rect,
    corners: Corners,
    label: &str,
    value: &str,
    fraction: f32,
    s: State,
) {
    let c = p.theme.slider;
    body(p, r, &c, s, corners);
    let fraction = fraction.clamp(0.0, 1.0);
    if fraction > 0.0 && !s.active {
        // Inside the outline, round only where the body is.
        let inner = p.snap_rect(r).shrink(p.hairline());
        let bar = Rect::new(inner.x, inner.y, inner.w * fraction, inner.h);
        let full = fraction >= 1.0;
        let round = Corners(
            corners.0
                & if full {
                    Corners::ALL.0
                } else {
                    Corners::LEFT.0
                },
        );
        let radius = (p.theme.metrics.radius - p.hairline()).max(0.0);
        let item = fade(c.item, s);
        let item = if s.hover { item.shade(10) } else { item };
        p.fill(bar, item, radius, round);
    }
    let text = text_of(&c, s);
    let shown = if label.is_empty() {
        value.to_string()
    } else {
        format!("{label}: {value}")
    };
    p.text(r, &shown, text, Align::Center);
}

/// Text to type into. While editing, `caret` is the byte index the caret
/// sits before, `selection` the bytes chosen, and `scroll` how far the
/// text is moved left to keep the caret inside. The text is cut to the
/// field.
#[allow(clippy::too_many_arguments)]
pub fn text_field<A>(
    p: &mut Painter<A>,
    r: Rect,
    corners: Corners,
    text: &str,
    caret: Option<usize>,
    selection: Option<(usize, usize)>,
    scroll: f32,
    s: State,
) {
    let c = p.theme.text_field;
    body(p, r, &c, s, corners);
    let inner = text_inner(p, r);
    let m = p.font_metrics();
    let h = m.ascent + m.descent;
    let top = r.y + (r.h - h) * 0.5;
    // A little past the right, so a caret at the very end still shows.
    p.push_clip(Rect::new(inner.x - 1.0, r.y, inner.w + 3.0, r.h));
    let x0 = inner.x - scroll;
    if let Some((a, b)) = selection.filter(|_| s.active) {
        let xa = p.text_width(&text[..a]);
        let xb = p.text_width(&text[..b]);
        let pick = p.theme.accent.with_alpha(0.55);
        p.fill(Rect::new(x0 + xa, top, xb - xa, h), pick, 2.0, Corners::ALL);
    }
    let shown = Rect::new(x0, r.y, inner.w + scroll, r.h);
    p.text(shown, text, text_of(&c, s), Align::Left);
    if let Some(i) = caret.filter(|_| s.active) {
        let before = p.text_width(&text[..i.min(text.len())]);
        let x = p.snap(x0 + before);
        let w = p.hairline().max(1.0);
        p.fill(Rect::new(x, top, w, h), fade(c.item, s), 0.0, Corners::NONE);
    }
    p.pop_clip();
}

/// The box a text field's text sits in, for placing a caret by the
/// pointer.
pub fn text_inner<A>(p: &Painter<A>, r: Rect) -> Rect {
    let pad = p.theme.metrics.pad;
    Rect::new(r.x + pad, r.y, (r.w - 2.0 * pad).max(0.0), r.h)
}

/// A choice from a list: the chosen one's name, and a chevron to open it.
pub fn menu<A>(p: &mut Painter<A>, r: Rect, corners: Corners, text: &str, s: State) {
    let c = p.theme.menu;
    body(p, r, &c, s, corners);
    let m = p.theme.metrics;
    let (chev, rest) = r.cut_right(m.row);
    let inner = Rect::new(rest.x + m.pad, rest.y, (rest.w - m.pad).max(0.0), rest.h);
    p.text(inner, text, text_of(&c, s), Align::Left);
    let item = fade(c.item, s);
    p.chevron(
        chev.x + chev.w * 0.45,
        chev.y + chev.h * 0.5,
        m.row * 0.35,
        false,
        item,
    );
}

/// A box to tick, with its label beside it.
pub fn checkbox<A>(p: &mut Painter<A>, r: Rect, label: &str, on: bool, s: State) {
    let c = p.theme.checkbox;
    let m = p.theme.metrics;
    let side = (m.row - 6.0).max(8.0);
    let b = Rect::new(r.x, r.y + (r.h - side) * 0.5, side, side);
    let s_box = State { active: on, ..s };
    body(p, b, &c, s_box, Corners::ALL);
    if on {
        let mid = (b.x + side * 0.5, b.y + side * 0.5);
        p.check(mid.0, mid.1, side * 0.62, fade(c.item, s));
    }
    let text_r = Rect::new(b.right() + m.pad, r.y, (r.w - side - m.pad).max(0.0), r.h);
    let text = if s.hover { c.text.shade(16) } else { c.text };
    p.text(text_r, label, fade(text, s), Align::Left);
}

/// A property's row: its name right-aligned in the label's share, leaving
/// the rest for its widget. Returns the widget's box.
pub fn property<A>(p: &mut Painter<A>, r: Rect, label: &str) -> Rect {
    let m = p.theme.metrics;
    let (l, field) = r.cut_left((r.w * m.label_share).round());
    if !label.is_empty() {
        let l = Rect::new(l.x, l.y, (l.w - m.pad).max(0.0), l.h);
        let dim = p.theme.text_dim;
        p.text(l, label, dim, Align::Right);
    }
    field
}

/// A panel: a titled box that folds away. Returns the box for its rows,
/// inset by twice the theme's gap at the top and sides; empty while
/// folded.
pub fn panel<A>(p: &mut Painter<A>, r: Rect, title: &str, open: bool, hover: bool) -> Rect {
    let m = p.theme.metrics;
    let (header, rest) = r.cut_top(m.panel_header);
    if open {
        panel_body(p, r);
    }
    panel_header(p, header, title, open, hover);
    if open {
        let pad = m.gap * 2.0;
        Rect::new(rest.x + pad, rest.y + pad, rest.w - pad * 2.0, rest.h - pad)
    } else {
        Rect::new(rest.x, rest.y, rest.w, 0.0)
    }
}

/// A panel's background, header included, drawn beneath its header.
pub fn panel_body<A>(p: &mut Painter<A>, r: Rect) {
    let t = p.theme;
    p.fill(r, t.panel, t.metrics.panel_radius, Corners::ALL);
}

/// A panel's outline, round its header and rows.
pub fn panel_outline<A>(p: &mut Painter<A>, r: Rect) {
    let t = p.theme;
    let clear = Color(0);
    p.shaded(
        r,
        clear,
        clear,
        Some(t.panel_border),
        t.metrics.panel_radius,
        Corners::ALL,
    );
}

/// A panel's header: a chevron saying whether it's open, and its title.
pub fn panel_header<A>(p: &mut Painter<A>, header: Rect, title: &str, open: bool, hover: bool) {
    let t = p.theme;
    let m = t.metrics;
    let corners = if open { Corners::TOP } else { Corners::ALL };
    let head = if hover {
        t.panel_header.shade(6)
    } else {
        t.panel_header
    };
    p.fill(header, head, m.panel_radius, corners);
    let cy = header.y + header.h * 0.5;
    let cx = header.x + m.pad + 4.0;
    p.chevron(cx, cy, m.row * 0.35, !open, t.text_dim);
    let title_r = Rect::new(cx + m.pad + 2.0, header.y, header.w, header.h);
    p.text(title_r, title, t.text, Align::Left);
}

/// An area: a rounded region with a header bar along its top. Returns the
/// header's box and the region's.
pub fn area<A>(p: &mut Painter<A>, r: Rect) -> (Rect, Rect) {
    let t = p.theme;
    p.fill(r, t.region, t.metrics.panel_radius, Corners::ALL);
    area_header(p, r)
}

/// An area's header bar alone, its body left for what's drawn beneath to
/// show through, such as 3D. Returns the header's box and the body's.
pub fn area_header<A>(p: &mut Painter<A>, r: Rect) -> (Rect, Rect) {
    let t = p.theme;
    let m = t.metrics;
    let (header, body) = r.cut_top(m.area_header);
    p.fill(header, t.area_header, m.panel_radius, Corners::TOP);
    (header, body)
}

/// A tab along an area's side: `label` in a square, the chosen one joined
/// to the area beside it by sharing its colour.
pub fn tab<A>(p: &mut Painter<A>, r: Rect, label: &str, chosen: bool, s: State) {
    let c = p.theme.tab;
    let s = State {
        active: chosen,
        ..s
    };
    let fill = fill_of(&c, s);
    p.fill(r, fill, p.theme.metrics.radius, Corners::LEFT);
    if chosen {
        let bar = Rect::new(r.x, r.y + 3.0, 2.0, r.h - 6.0);
        p.fill(bar, c.item, 1.0, Corners::ALL);
    }
    p.text(r, label, text_of(&c, s), Align::Center);
}

/// An open menu's list: a shadowed box of rows, the hovered one lit and
/// the chosen one marked.
pub fn menu_list<A>(
    p: &mut Painter<A>,
    r: Rect,
    options: &[&str],
    hovered: Option<usize>,
    chosen: usize,
) {
    let t = p.theme;
    let m = t.metrics;
    let c = t.menu;
    let r = p.snap_rect(r);
    p.draw(stage::Draw::Shadow {
        x: r.x,
        y: r.y + 2.0,
        w: r.w,
        h: r.h,
        blur: 10.0,
        color: 0x000000,
        alpha: 0.5,
    });
    p.shaded(
        r,
        c.fill.shade(-4),
        c.fill.shade(-4),
        Some(c.outline),
        m.radius,
        Corners::ALL,
    );
    for (i, name) in options.iter().enumerate() {
        let row = menu_row(r, i, m.row, m.gap);
        if hovered == Some(i) {
            p.fill(row, t.accent, m.radius, Corners::ALL);
        }
        let text = if hovered == Some(i) {
            c.text_active
        } else {
            c.text
        };
        let inner = Rect::new(row.x + m.pad, row.y, row.w - m.pad * 2.0, row.h);
        p.text(inner, name, text, Align::Left);
        if i == chosen {
            let side = m.row * 0.5;
            p.check(
                row.right() - m.pad - side * 0.5,
                row.y + row.h * 0.5,
                side,
                text,
            );
        }
    }
}

/// The `i`th row of a menu list in `r`.
pub fn menu_row(r: Rect, i: usize, row: f32, gap: f32) -> Rect {
    Rect::new(r.x + gap, r.y + gap + i as f32 * row, r.w - gap * 2.0, row)
}

/// A tab showing an icon, along an area's side.
pub fn tab_icon<A>(p: &mut Painter<A>, r: Rect, icon: stage::Icon, chosen: bool, s: State) {
    let c = p.theme.tab;
    let s = State {
        active: chosen,
        ..s
    };
    p.fill(r, fill_of(&c, s), p.theme.metrics.radius, Corners::LEFT);
    if chosen {
        let bar = Rect::new(r.x, r.y + 3.0, 2.0, r.h - 6.0);
        p.fill(bar, c.item, 1.0, Corners::ALL);
    }
    let side = p.theme.metrics.row * 0.75;
    let ir = Rect::new(
        r.x + (r.w - side) * 0.5,
        r.y + (r.h - side) * 0.5,
        side,
        side,
    );
    let color = if s.hover && !chosen {
        c.text.shade(24)
    } else {
        text_of(&c, s)
    };
    p.icon(ir, icon, color);
}

/// A square button showing an icon that stays down while `on`, such as
/// whether a thing shows or can be picked.
pub fn icon_toggle<A>(p: &mut Painter<A>, r: Rect, icon: stage::Icon, on: bool, s: State) {
    let c = p.theme.toggle;
    if s.hover {
        p.fill(
            r,
            c.fill_hover.with_alpha(0.6),
            p.theme.metrics.radius,
            Corners::ALL,
        );
    }
    let side = p.theme.metrics.row * 0.75;
    let ir = Rect::new(
        r.x + (r.w - side) * 0.5,
        r.y + (r.h - side) * 0.5,
        side,
        side,
    );
    let color = if on { c.text } else { c.text.with_alpha(0.35) };
    p.icon(ir, icon, fade(color, s));
}

/// A colour: its fill inside the widget's outline, the half to the right
/// over a checkerboard when it's see-through, so its opacity shows.
pub fn swatch<A>(p: &mut Painter<A>, r: Rect, corners: Corners, color: Color, s: State) {
    let c = p.theme.button;
    let radius = p.theme.metrics.radius;
    let r = p.snap_rect(r);
    let inner = r.shrink(p.hairline());
    let inner_radius = (radius - p.hairline()).max(0.0);
    let solid = color.with_alpha(1.0);
    if color.alpha() < 1.0 {
        let (left, right) = inner.cut_left((inner.w * 0.5).round());
        p.fill(
            left,
            solid,
            inner_radius,
            Corners(corners.0 & Corners::LEFT.0),
        );
        let cell = (inner.h * 0.5).max(2.0);
        let (light, dark) = (Color::rgb(0x9A9A9A), Color::rgb(0x666666));
        p.fill(
            right,
            light,
            inner_radius,
            Corners(corners.0 & Corners::RIGHT.0),
        );
        let cols = (right.w / cell).ceil() as usize;
        for i in 0..cols {
            for j in 0..2 {
                if (i + j) % 2 == 1 {
                    let x = right.x + i as f32 * cell;
                    let w = cell.min(right.right() - x);
                    let sq = Rect::new(x, right.y + j as f32 * cell, w, cell.min(right.h));
                    p.fill(sq, dark, 0.0, Corners::NONE);
                }
            }
        }
        p.fill(
            right,
            color,
            inner_radius,
            Corners(corners.0 & Corners::RIGHT.0),
        );
    } else {
        p.fill(inner, solid, inner_radius, corners);
    }
    let outline = if s.hover {
        c.outline.shade(40)
    } else {
        c.outline
    };
    p.shaded(r, Color(0), Color(0), Some(outline), radius, corners);
}

/// The parts of a colour picker in `r`: a square of saturation across and
/// value up, and a bar of hues beside it, with the row below for its hex.
pub struct PickerLayout {
    pub square: Rect,
    pub hue: Rect,
    /// The opacity bar, for a colour that has one.
    pub alpha: Option<Rect>,
    pub hex: Rect,
}

/// How tall a picker `w` wide is, with an opacity bar or without.
pub fn picker_height<A>(p: &Painter<A>, w: f32, alpha: bool) -> f32 {
    let m = p.theme.metrics;
    let pad = m.gap * 2.0;
    let bar = m.row * 0.8;
    // The square is as tall as it's wide.
    let square = w - pad * 3.0 - bar;
    let alpha = if alpha { bar + pad } else { 0.0 };
    pad + square + pad + alpha + m.row + pad
}

pub fn picker_layout<A>(p: &Painter<A>, r: Rect, alpha: bool) -> PickerLayout {
    let m = p.theme.metrics;
    let pad = m.gap * 2.0;
    let bar = m.row * 0.8;
    let inner = r.shrink(pad);
    let hex = Rect::new(inner.x, inner.bottom() - m.row, inner.w, m.row);
    let alpha = alpha.then(|| Rect::new(inner.x, hex.y - pad - bar, inner.w, bar));
    let top_h = alpha.map_or(hex.y, |a| a.y) - pad - inner.y;
    let top = Rect::new(inner.x, inner.y, inner.w, top_h);
    let (hue, square) = top.cut_right(bar);
    let square = Rect::new(square.x, square.y, square.w - pad, square.h);
    PickerLayout {
        square,
        hue,
        alpha,
        hex,
    }
}

/// A checkerboard of `cell`-sized squares in `r`, behind what's
/// see-through so its opacity shows.
pub fn checker<A>(p: &mut Painter<A>, r: Rect, cell: f32) {
    let (light, dark) = (Color::rgb(0x9A9A9A), Color::rgb(0x666666));
    p.fill(r, light, 0.0, Corners::NONE);
    let cell = cell.max(2.0);
    let (cols, rows) = ((r.w / cell).ceil() as usize, (r.h / cell).ceil() as usize);
    for i in 0..cols {
        for j in 0..rows {
            if (i + j) % 2 == 1 {
                let (x, y) = (r.x + i as f32 * cell, r.y + j as f32 * cell);
                let sq = Rect::new(x, y, cell.min(r.right() - x), cell.min(r.bottom() - y));
                p.fill(sq, dark, 0.0, Corners::NONE);
            }
        }
    }
}

/// A colour picker's box, square and hue bar, marked at `hsv`, and its
/// opacity bar marked at `alpha` when it has one.
pub fn picker<A>(p: &mut Painter<A>, r: Rect, hsv: [f32; 3], alpha: Option<f32>) {
    let t = p.theme;
    let m = t.metrics;
    let r = p.snap_rect(r);
    p.draw(stage::Draw::Shadow {
        x: r.x,
        y: r.y + 2.0,
        w: r.w,
        h: r.h,
        blur: 10.0,
        color: 0x000000,
        alpha: 0.5,
    });
    let fill = t.menu.fill.shade(-4);
    p.shaded(r, fill, fill, Some(t.menu.outline), m.radius, Corners::ALL);
    let l = picker_layout(p, r, alpha.is_some());

    // Opacity across, from clear to the colour, over a checkerboard.
    if let (Some(bar), Some(a)) = (l.alpha, alpha) {
        let solid = Color::from_hsv(hsv, 1.0);
        checker(p, bar, bar.h * 0.5);
        p.gradient(bar, solid.with_alpha(0.0), solid, false);
        let x = bar.x + a * bar.w;
        let mark = Rect::new(x - 2.0, bar.y - 2.0, 4.0, bar.h + 4.0);
        p.shaded(
            mark,
            Color::WHITE,
            Color::WHITE,
            Some(Color::BLACK),
            1.0,
            Corners::ALL,
        );
    }

    // Saturation across from white to the pure hue, value down to black.
    let pure = Color::from_hsv([hsv[0], 1.0, 1.0], 1.0);
    p.gradient(l.square, Color::WHITE, pure, false);
    p.gradient(l.square, Color::BLACK.with_alpha(0.0), Color::BLACK, true);
    let sx = l.square.x + hsv[1] * l.square.w;
    let sy = l.square.y + (1.0 - hsv[2]) * l.square.h;
    p.ring(sx, sy, m.row * 0.45);

    // Hues from red round to red, top to bottom.
    let seg = l.hue.h / 6.0;
    for i in 0..6 {
        let from = Color::from_hsv([i as f32 * 60.0, 1.0, 1.0], 1.0);
        let to = Color::from_hsv([(i + 1) as f32 * 60.0, 1.0, 1.0], 1.0);
        let y0 = l.hue.y + i as f32 * seg;
        p.gradient(Rect::new(l.hue.x, y0, l.hue.w, seg + 0.5), from, to, true);
    }
    let hy = l.hue.y + hsv[0] / 360.0 * l.hue.h;
    let mark = Rect::new(l.hue.x - 2.0, hy - 2.0, l.hue.w + 4.0, 4.0);
    p.shaded(
        mark,
        Color::WHITE,
        Color::WHITE,
        Some(Color::BLACK),
        1.0,
        Corners::ALL,
    );
}

/// A floor grid in `r`: lines every `unit` from `origin`, fainter between
/// every fifth, and the two axes through `origin` tinted, X red and Y
/// green, as editors mark them.
pub fn grid<A>(p: &mut Painter<A>, r: Rect, origin: (f32, f32), unit: f32) {
    let base = p.theme.region;
    let (minor, major) = (base.shade(6), base.shade(14));
    let (x_axis, y_axis) = (Color::rgb(0x8A3B3B), Color::rgb(0x4F7A35));
    let hair = p.hairline();
    if unit * p.hairline().recip() < 4.0 {
        return;
    }
    let first = ((r.x - origin.0) / unit).ceil() as i64;
    let last = ((r.right() - origin.0) / unit).floor() as i64;
    for i in first..=last {
        let x = p.snap(origin.0 + i as f32 * unit);
        let c = match i {
            0 => y_axis,
            i if i % 5 == 0 => major,
            _ => minor,
        };
        p.fill(Rect::new(x, r.y, hair, r.h), c, 0.0, Corners::NONE);
    }
    let first = ((r.y - origin.1) / unit).ceil() as i64;
    let last = ((r.bottom() - origin.1) / unit).floor() as i64;
    for j in first..=last {
        let y = p.snap(origin.1 + j as f32 * unit);
        let c = match j {
            0 => x_axis,
            j if j % 5 == 0 => major,
            _ => minor,
        };
        p.fill(Rect::new(r.x, y, r.w, hair), c, 0.0, Corners::NONE);
    }
}

/// A scrollbar's thumb in `track`, for `view` of `content` scrolled by
/// `offset`: thin, widening while hovered or held.
pub fn scrollbar<A>(
    p: &mut Painter<A>,
    track: Rect,
    view: f32,
    content: f32,
    offset: f32,
    s: State,
) {
    let thumb = scroll_thumb(track, view, content, offset);
    let w = if s.hover || s.active {
        track.w
    } else {
        track.w * 0.5
    };
    let r = Rect::new(track.right() - w, thumb.y, w, thumb.h);
    let c = p.theme.text_dim.with_alpha(if s.active {
        0.7
    } else if s.hover {
        0.55
    } else {
        0.35
    });
    p.fill(r, c, w * 0.5, Corners::ALL);
}

/// Where a scrollbar's thumb sits in `track`.
pub fn scroll_thumb(track: Rect, view: f32, content: f32, offset: f32) -> Rect {
    let content = content.max(view).max(1.0);
    let h = (track.h * view / content).max(track.w * 3.0).min(track.h);
    let travel = (track.h - h).max(0.0);
    let span = (content - view).max(1.0);
    Rect::new(
        track.x,
        track.y + travel * (offset / span).clamp(0.0, 1.0),
        track.w,
        h,
    )
}

/// Three dots in a row: a button that opens a menu of more to do. Lit
/// while hovered or while its menu is open.
pub fn dots<A>(p: &mut Painter<A>, r: Rect, lit: bool) {
    let t = p.theme;
    if lit {
        p.fill(r, t.menu.fill_hover, t.metrics.radius, Corners::ALL);
    }
    // Dots and the gaps between them a whole number of screen pixels,
    // from one snapped start, so all three match and sit evenly.
    let px = 1.0 / p.hairline();
    let d = (r.h * 0.16 * px).round().max(2.0) / px;
    let step = d * 2.0;
    let x0 = p.snap(r.x + (r.w - step * 2.0 - d) * 0.5);
    let y = p.snap(r.y + (r.h - d) * 0.5);
    let color = if lit { t.text } else { t.text_dim };
    for i in 0..3 {
        let dot = Rect::new(x0 + i as f32 * step, y, d, d);
        p.fill(dot, color, d * 0.5, Corners::ALL);
    }
}

/// A small tag with `title` beside the pointer at `(x, y)`, for something
/// being dragged.
pub fn drag_tag<A>(p: &mut Painter<A>, x: f32, y: f32, title: &str) {
    let t = p.theme;
    let m = t.metrics;
    let w = p.text_width(title) + m.pad * 2.0;
    let r = Rect::new(x + 12.0, y + 12.0, w, m.row);
    p.draw(stage::Draw::Shadow {
        x: r.x,
        y: r.y + 2.0,
        w: r.w,
        h: r.h,
        blur: 8.0,
        color: 0x000000,
        alpha: 0.5,
    });
    p.shaded(
        r,
        t.area_header,
        t.area_header,
        Some(t.area_border),
        m.radius,
        Corners::ALL,
    );
    p.text(r, title, t.text, Align::Center);
}

/// A menu's box: shadowed, beneath its entries.
pub fn menu_box<A>(p: &mut Painter<A>, r: Rect) {
    let t = p.theme;
    let c = t.menu;
    let r = p.snap_rect(r);
    p.draw(stage::Draw::Shadow {
        x: r.x,
        y: r.y + 2.0,
        w: r.w,
        h: r.h,
        blur: 10.0,
        color: 0x000000,
        alpha: 0.5,
    });
    let fill = c.fill.shade(-4);
    p.shaded(
        r,
        fill,
        fill,
        Some(c.outline),
        t.metrics.radius,
        Corners::ALL,
    );
}

/// One entry of a menu in `row`: a tick when `ticked`, its label, and at
/// the right its shortcut or, for a submenu, a chevron. Lit while
/// `hover`; dimmed and inert when not `enabled`.
#[allow(clippy::too_many_arguments)]
pub fn menu_entry<A>(
    p: &mut Painter<A>,
    row: Rect,
    label: &str,
    shortcut: &str,
    ticked: bool,
    submenu: bool,
    hover: bool,
    enabled: bool,
) {
    let t = p.theme;
    let m = t.metrics;
    let c = t.menu;
    let lit = hover && enabled;
    if lit {
        p.fill(row, t.accent, m.radius, Corners::ALL);
    }
    let text = match (lit, enabled) {
        (true, _) => c.text_active,
        (_, true) => c.text,
        _ => c.text.with_alpha(0.4),
    };
    let tick = menu_tick_width(p);
    if ticked {
        let side = m.row * 0.5;
        p.check(row.x + tick * 0.5, row.y + row.h * 0.5, side, text);
    }
    let inner = Rect::new(row.x + tick, row.y, row.w - tick - m.pad, row.h);
    p.text(inner, label, text, Align::Left);
    if submenu {
        let x = row.right() - m.pad - m.row * 0.15;
        p.chevron(x, row.y + row.h * 0.5, m.row * 0.35, true, text);
    } else if !shortcut.is_empty() {
        let dim = if lit {
            text
        } else {
            text.with_alpha(text.alpha() * 0.6)
        };
        p.text(inner, shortcut, dim, Align::Right);
    }
}

/// The room a menu keeps at its entries' left for ticks.
pub fn menu_tick_width<A>(p: &Painter<A>) -> f32 {
    p.theme.metrics.row * 1.1
}

/// A line between groups of a menu's entries, across `r` at its middle.
pub fn menu_divider<A>(p: &mut Painter<A>, r: Rect) {
    let t = p.theme;
    let y = p.snap(r.y + r.h * 0.5);
    let line = Rect::new(
        r.x + t.metrics.pad,
        y,
        r.w - t.metrics.pad * 2.0,
        p.hairline(),
    );
    p.fill(line, t.menu.outline.shade(10), 0.0, Corners::NONE);
}

/// A menu bar's title in `r`, lit while its menu is open or hovered.
pub fn menu_title<A>(p: &mut Painter<A>, r: Rect, title: &str, open: bool, hover: bool) {
    let t = p.theme;
    if open {
        p.fill(r, t.menu.fill_active, t.metrics.radius, Corners::ALL);
    } else if hover {
        p.fill(r, t.menu.fill_hover, t.metrics.radius, Corners::ALL);
    }
    p.text(r, title, t.text, Align::Center);
}
