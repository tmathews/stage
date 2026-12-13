//! Drawing the interface's parts through Stage, with edges on screen pixels.
//!
//! Outlines one screen pixel wide only look crisp when they sit on pixel
//! boundaries. At a UI scale of 1.25 on a display scale of 1.5, an app pixel
//! is 1.875 screen pixels, so every edge the painter draws is snapped to
//! the screen's grid through Stage's pixel scale.

use stage::{Align, Corners, Draw, Engine, FontId, FontMetrics, Icon, Label, RoundRect};

use crate::{Color, Theme};

/// How wide chevrons and checks are drawn, in app pixels: they grow with
/// the UI scale like the text beside them.
const MARK_WIDTH: f32 = 1.3;

/// A box in app pixels, y down.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Rect {
    pub x: f32,
    pub y: f32,
    pub w: f32,
    pub h: f32,
}

impl Rect {
    pub const fn new(x: f32, y: f32, w: f32, h: f32) -> Rect {
        Rect { x, y, w, h }
    }

    pub fn right(self) -> f32 {
        self.x + self.w
    }

    pub fn bottom(self) -> f32 {
        self.y + self.h
    }

    /// Smaller by `d` on every side.
    pub fn shrink(self, d: f32) -> Rect {
        Rect::new(
            self.x + d,
            self.y + d,
            (self.w - 2.0 * d).max(0.0),
            (self.h - 2.0 * d).max(0.0),
        )
    }

    /// The top `h` of it, and the rest below.
    pub fn cut_top(self, h: f32) -> (Rect, Rect) {
        let h = h.min(self.h);
        (
            Rect::new(self.x, self.y, self.w, h),
            Rect::new(self.x, self.y + h, self.w, self.h - h),
        )
    }

    /// The left `w` of it, and the rest to the right.
    pub fn cut_left(self, w: f32) -> (Rect, Rect) {
        let w = w.min(self.w);
        (
            Rect::new(self.x, self.y, w, self.h),
            Rect::new(self.x + w, self.y, self.w - w, self.h),
        )
    }

    /// The right `w` of it, and the rest to the left.
    pub fn cut_right(self, w: f32) -> (Rect, Rect) {
        let w = w.min(self.w);
        (
            Rect::new(self.right() - w, self.y, w, self.h),
            Rect::new(self.x, self.y, self.w - w, self.h),
        )
    }

    /// `n` equal columns with `gap` between them.
    pub fn columns(self, n: usize, gap: f32) -> Vec<Rect> {
        let n = n.max(1);
        let w = (self.w - gap * (n - 1) as f32) / n as f32;
        (0..n)
            .map(|i| Rect::new(self.x + i as f32 * (w + gap), self.y, w, self.h))
            .collect()
    }

    pub fn contains(self, x: f32, y: f32) -> bool {
        x >= self.x && y >= self.y && x < self.right() && y < self.bottom()
    }
}

/// The corners to round on the `i`th of `n` boxes joined in a row.
pub fn joined_row(i: usize, n: usize) -> Corners {
    match (i == 0, i + 1 == n) {
        (true, true) => Corners::ALL,
        (true, false) => Corners::LEFT,
        (false, true) => Corners::RIGHT,
        (false, false) => Corners::NONE,
    }
}

/// The corners to round on the `i`th of `n` boxes joined in a column.
pub fn joined_column(i: usize, n: usize) -> Corners {
    match (i == 0, i + 1 == n) {
        (true, true) => Corners::ALL,
        (true, false) => Corners::TOP,
        (false, true) => Corners::BOTTOM,
        (false, false) => Corners::NONE,
    }
}

/// Draws the interface's parts for one frame.
///
/// Draws are kept until [`Painter::finish`] hands them to Stage, so a box
/// can go in under parts already drawn once its size is known, such as a
/// panel's background under its rows.
pub struct Painter<'a, A> {
    engine: &'a mut dyn Engine<A>,
    pub theme: Theme,
    draws: Vec<Draw>,
    /// Draws over everything else, such as an open menu's list.
    overlay: Vec<Draw>,
    on_top: bool,
    /// Boxes drawing is cut to, innermost last, and those set aside while
    /// drawing on top, where what's beneath doesn't cut.
    clips: Vec<Rect>,
    beneath: Vec<Rect>,
    pub font: FontId,
    metrics: FontMetrics,
    /// Screen pixels per app pixel.
    px: f32,
}

impl<'a, A> Painter<'a, A> {
    pub fn new(engine: &'a mut dyn Engine<A>, theme: Theme, font: FontId) -> Painter<'a, A> {
        let px = engine.pixel_scale().max(1e-3);
        let metrics = engine.font_metrics(Some(font), theme.metrics.text_size);
        Painter {
            engine,
            theme,
            draws: Vec::new(),
            overlay: Vec::new(),
            on_top: false,
            clips: Vec::new(),
            beneath: Vec::new(),
            font,
            metrics,
            px,
        }
    }

    /// `v` moved to the nearest screen pixel boundary.
    pub fn snap(&self, v: f32) -> f32 {
        (v * self.px).round() / self.px
    }

    /// `r` with every edge on a screen pixel boundary.
    pub fn snap_rect(&self, r: Rect) -> Rect {
        let (x, y) = (self.snap(r.x), self.snap(r.y));
        Rect::new(x, y, self.snap(r.right()) - x, self.snap(r.bottom()) - y)
    }

    /// `r` split into `n` joined columns. Each overlaps the next by a
    /// screen pixel, so neighbours share one outline rather than showing
    /// two side by side.
    pub fn join_columns(&self, r: Rect, n: usize) -> Vec<Rect> {
        let n = n.max(1);
        let hair = self.hairline();
        (0..n)
            .map(|i| {
                let x0 = self.snap(r.x + r.w * i as f32 / n as f32);
                let x1 = self.snap(r.x + r.w * (i + 1) as f32 / n as f32);
                let overlap = if i + 1 < n { hair } else { 0.0 };
                Rect::new(x0, r.y, x1 - x0 + overlap, r.h)
            })
            .collect()
    }

    /// `n` joined rows of `row` height from the top of `r`, overlapping
    /// as [`Self::join_columns`] does.
    pub fn join_rows(&self, r: Rect, n: usize, row: f32) -> Vec<Rect> {
        let hair = self.hairline();
        (0..n)
            .map(|i| {
                let y0 = self.snap(r.y + row * i as f32);
                let y1 = self.snap(r.y + row * (i + 1) as f32);
                let overlap = if i + 1 < n { hair } else { 0.0 };
                Rect::new(r.x, y0, r.w, y1 - y0 + overlap)
            })
            .collect()
    }

    /// One screen pixel, in app pixels.
    pub fn hairline(&self) -> f32 {
        1.0 / self.px
    }

    pub fn draw(&mut self, draw: Draw) {
        if self.on_top {
            self.overlay.push(draw);
        } else {
            self.draws.push(draw);
        }
    }

    /// Draw over everything else from now on, uncut by what's beneath, or
    /// go back beneath.
    pub fn set_on_top(&mut self, on: bool) {
        if on == self.on_top {
            return;
        }
        if on {
            self.beneath = std::mem::take(&mut self.clips);
            self.on_top = true;
        } else {
            self.on_top = false;
            self.clips = std::mem::take(&mut self.beneath);
        }
    }

    /// Where the next draw goes, to put draws in under it later.
    pub fn mark(&self) -> usize {
        if self.on_top {
            self.overlay.len()
        } else {
            self.draws.len()
        }
    }

    /// Put what `paint` draws in at `mark`, beneath what came after it.
    /// Draws go in on the layer being drawn, beneath or on top, so a mark
    /// is taken and used on one layer.
    pub fn insert_at(&mut self, mark: usize, paint: impl FnOnce(&mut Self)) {
        let list = if self.on_top {
            &mut self.overlay
        } else {
            &mut self.draws
        };
        let after = list.split_off(mark.min(list.len()));
        paint(self);
        if self.on_top {
            self.overlay.extend(after);
        } else {
            self.draws.extend(after);
        }
    }

    /// Cut what's drawn to `r`, within any cut already made, until
    /// [`Painter::pop_clip`].
    pub fn push_clip(&mut self, r: Rect) {
        let r = match self.clips.last() {
            Some(c) => {
                let (x, y) = (r.x.max(c.x), r.y.max(c.y));
                let w = (r.right().min(c.right()) - x).max(0.0);
                Rect::new(x, y, w, (r.bottom().min(c.bottom()) - y).max(0.0))
            }
            None => r,
        };
        self.clips.push(r);
        self.emit_clip();
    }

    pub fn pop_clip(&mut self) {
        self.clips.pop();
        self.emit_clip();
    }

    /// The box drawing is cut to now.
    pub fn clip(&self) -> Option<Rect> {
        self.clips.last().copied()
    }

    fn emit_clip(&mut self) {
        let clip = self.clips.last().map(|&r| {
            let r = self.snap_rect(r);
            [r.x, r.y, r.w.max(0.0), r.h.max(0.0)]
        });
        self.draw(Draw::Clip(clip));
    }

    /// Hand the frame's draws to Stage, the overlay last and uncut, and
    /// nothing cut after.
    pub fn finish(mut self) {
        self.draws.push(Draw::Clip(None));
        self.overlay.push(Draw::Clip(None));
        for d in self.draws.drain(..).chain(self.overlay.drain(..)) {
            self.engine.draw(d);
        }
    }

    /// The engine, for what the painter doesn't cover.
    pub fn engine(&mut self) -> &mut dyn Engine<A> {
        &mut *self.engine
    }

    /// A flat box.
    pub fn fill(&mut self, r: Rect, color: Color, radius: f32, corners: Corners) {
        self.shaded(r, color, color, None, radius, corners);
    }

    /// A box shaded from `top` to `bottom`, with a hairline outline inside
    /// its edge.
    pub fn shaded(
        &mut self,
        r: Rect,
        top: Color,
        bottom: Color,
        outline: Option<Color>,
        radius: f32,
        corners: Corners,
    ) {
        let r = self.snap_rect(r);
        let outline = outline.unwrap_or(Color(0));
        self.draw(Draw::RoundRect(RoundRect {
            x: r.x,
            y: r.y,
            w: r.w,
            h: r.h,
            radius,
            corners,
            top: top.hex(),
            bottom: bottom.hex(),
            alpha: top.alpha(),
            outline: outline.hex(),
            outline_alpha: outline.alpha(),
            outline_width: if outline.alpha() > 0.0 {
                self.hairline()
            } else {
                0.0
            },
        }));
    }

    /// A line of text in `r`, centred on it from top to bottom by its
    /// capitals' height, so rows of mixed text line up. The theme's shadow
    /// goes under it.
    pub fn text(&mut self, r: Rect, s: &str, color: Color, align: Align) {
        let shadow = self.theme.text_shadow;
        if shadow.alpha() > 0.0 {
            // An app pixel down, so it grows with the UI scale, but never
            // less than a screen pixel.
            let down = self.snap(1.0).max(self.hairline());
            let fade = shadow.alpha() * color.alpha();
            let under = Rect::new(r.x, r.y + down, r.w, r.h);
            self.text_plain(under, s, shadow.with_alpha(fade), align);
        }
        self.text_plain(r, s, color, align);
    }

    fn text_plain(&mut self, r: Rect, s: &str, color: Color, align: Align) {
        let baseline = r.y + (r.h + self.metrics.cap_height) * 0.5;
        let x = match align {
            Align::Left => r.x,
            Align::Center => r.x + r.w * 0.5,
            Align::Right => r.right(),
        };
        let mut label = Label::new(
            s,
            x,
            self.snap(baseline) - self.metrics.ascent,
            self.theme.metrics.text_size,
            color.hex(),
        );
        label.alpha = color.alpha();
        label.align = align;
        label.font = Some(self.font);
        self.draw(Draw::Label(label));
    }

    /// An icon, as large as fits `r` and centred in it, in `color`.
    pub fn icon(&mut self, r: Rect, icon: Icon, color: Color) {
        self.draw(Draw::Icon {
            icon,
            x: r.x,
            y: r.y,
            w: r.w,
            h: r.h,
            color: color.hex(),
            alpha: color.alpha(),
        });
    }

    /// A box shaded from `from` to `to`, left to right, or top to bottom
    /// when `down`.
    pub fn gradient(&mut self, r: Rect, from: Color, to: Color, down: bool) {
        let r = self.snap_rect(r);
        self.draw(Draw::Gradient {
            x: r.x,
            y: r.y,
            w: r.w,
            h: r.h,
            from: from.hex(),
            to: to.hex(),
            from_alpha: from.alpha(),
            to_alpha: to.alpha(),
            angle: if down {
                std::f32::consts::FRAC_PI_2
            } else {
                0.0
            },
            radius: 0.0,
        });
    }

    /// A ring `d` across centred on `(x, y)`: white inside black, so it
    /// shows on any colour beneath.
    pub fn ring(&mut self, x: f32, y: f32, d: f32) {
        for (grow, color) in [(1.0, Color::BLACK), (0.0, Color::WHITE)] {
            let s = d + grow * 2.0;
            let r = Rect::new(x - s * 0.5, y - s * 0.5, s, s);
            self.draw(Draw::RoundRect(RoundRect {
                radius: s * 0.5,
                alpha: 0.0,
                outline: color.hex(),
                outline_width: 1.5,
                ..RoundRect::new(r.x, r.y, r.w, r.h, 0)
            }));
        }
    }

    /// How wide a line of text is.
    pub fn text_width(&mut self, s: &str) -> f32 {
        let mut label = Label::new(s, 0.0, 0.0, self.theme.metrics.text_size, 0);
        label.font = Some(self.font);
        self.engine.measure(&label).bounds[2]
    }

    /// The font's lines at the theme's text size.
    pub fn font_metrics(&self) -> FontMetrics {
        self.metrics
    }

    /// A line from `a` to `b`, `width` app pixels wide.
    pub fn line(&mut self, a: [f32; 2], b: [f32; 2], width: f32, color: Color) {
        self.draw(Draw::Line {
            from: a,
            to: b,
            width,
            color: color.hex(),
            alpha: color.alpha(),
        });
    }

    /// A chevron `size` across centred on `(x, y)`, pointing down, or right
    /// when `right`.
    pub fn chevron(&mut self, x: f32, y: f32, size: f32, right: bool, color: Color) {
        let h = size * 0.5;
        let q = size * 0.25;
        let w = MARK_WIDTH;
        if right {
            self.line([x - q, y - h], [x + q, y], w, color);
            self.line([x + q, y], [x - q, y + h], w, color);
        } else {
            self.line([x - h, y - q], [x, y + q], w, color);
            self.line([x, y + q], [x + h, y - q], w, color);
        }
    }

    /// A chevron pointing left, for a number field's decrement end.
    pub fn chevron_left(&mut self, x: f32, y: f32, size: f32, color: Color) {
        let (h, q) = (size * 0.5, size * 0.25);
        let w = MARK_WIDTH;
        self.line([x + q, y - h], [x - q, y], w, color);
        self.line([x - q, y], [x + q, y + h], w, color);
    }

    /// A check mark `size` across centred on `(x, y)`.
    pub fn check(&mut self, x: f32, y: f32, size: f32, color: Color) {
        let s = size * 0.5;
        let w = MARK_WIDTH * 1.25;
        let mid = [x - s * 0.2, y + s * 0.55];
        self.line([x - s * 0.8, y], mid, w, color);
        self.line(mid, [x + s * 0.85, y - s * 0.6], w, color);
    }
}
