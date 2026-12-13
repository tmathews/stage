//! A stateful, cairo-shaped drawing frontend over [`crate::render2d`].
//!
//! This is the API the C launcher draws through (`kgfx`): build a path, set a
//! source colour, fill or stroke, with a transform stack, a clip and an opacity
//! multiplier. It exists because that model is pleasant to author UI in — not
//! because the renderer needs it. [`Ctx`] emits into a [`DrawList`] and the
//! renderer is unchanged.
//!
//! # Fast paths matter more than the tessellator
//!
//! Axis-aligned rectangles, rounded rectangles and circles do **not** go
//! through triangulation. They are emitted as the single SDF quad
//! [`render2d`](crate::render2d) already draws them with: analytically
//! anti-aliased, six vertices, no CPU tessellation. Only genuinely arbitrary
//! geometry reaches lyon.
//!
//! That ordering is the whole point. The C stack routes *everything* through
//! flatten → triangulate → 4× MSAA, including every rounded rect in the UI;
//! keeping the common case analytic is strictly less work for a better edge.
//!
//! # Anti-aliasing
//!
//! The render pipeline is single-sample — all AA is analytic, inside the
//! fragment shader. Raw tessellated triangles would therefore alias, so filled
//! paths get a ~1px feathered fringe: the interior at full alpha, plus a border
//! ring whose outer vertices are transparent. This needs no shader change —
//! `MODE_SOLID` already interpolates a straight-alpha vertex colour and
//! premultiplies per fragment.
//!
//! # Limits
//!
//! - **Clipping is a rectangle**, applied by intersection. Arbitrary clip paths
//!   are not supported (neither is the C original: it takes the path's bounding
//!   box). Tessellated geometry is culled against the clip but not cut by it,
//!   so a partially-covered path draws past the edge; axis-aligned fills are
//!   cut exactly.
//! - Overlapping translucent geometry double-blends, as it does in the C
//!   stroke path. Fine for opaque UI.

mod tess;

use crate::geom::{Point, Rect};
use crate::render2d::{DrawList, Rgba};

/// A 2×3 affine transform: the current transformation matrix.
///
/// Only translate and scale are exposed, which is all the UI uses, but the
/// representation is general so a rotation can be added without a rewrite.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Affine {
    pub sx: f32,
    pub shx: f32,
    pub tx: f32,
    pub shy: f32,
    pub sy: f32,
    pub ty: f32,
}

impl Default for Affine {
    fn default() -> Affine {
        Affine::IDENTITY
    }
}

impl Affine {
    pub const IDENTITY: Affine = Affine {
        sx: 1.0,
        shx: 0.0,
        tx: 0.0,
        shy: 0.0,
        sy: 1.0,
        ty: 0.0,
    };

    pub fn map(&self, p: Point) -> Point {
        Point::new(
            self.sx * p.x + self.shx * p.y + self.tx,
            self.shy * p.x + self.sy * p.y + self.ty,
        )
    }

    pub fn translate(&self, dx: f32, dy: f32) -> Affine {
        Affine {
            tx: self.tx + self.sx * dx + self.shx * dy,
            ty: self.ty + self.shy * dx + self.sy * dy,
            ..*self
        }
    }

    pub fn scale(&self, sx: f32, sy: f32) -> Affine {
        Affine {
            sx: self.sx * sx,
            shy: self.shy * sx,
            shx: self.shx * sy,
            sy: self.sy * sy,
            ..*self
        }
    }

    /// Whether the transform is a pure translate + positive scale — the
    /// condition for a rectangle to stay a rectangle, and so for the SDF fast
    /// path to be usable.
    pub fn is_axis_aligned(&self) -> bool {
        self.shx == 0.0 && self.shy == 0.0 && self.sx > 0.0 && self.sy > 0.0
    }

    /// Uniform scale factor, for mapping stroke widths and corner radii.
    pub fn scale_factor(&self) -> f32 {
        ((self.sx.abs() + self.sy.abs()) * 0.5).max(f32::EPSILON)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FillRule {
    NonZero,
    EvenOdd,
}

#[derive(Clone, Copy)]
struct State {
    ctm: Affine,
    source: [f32; 4],
    line_width: f32,
    fill_rule: FillRule,
    opacity: f32,
    clip: Option<Rect>,
}

impl Default for State {
    fn default() -> State {
        State {
            ctm: Affine::IDENTITY,
            source: [1.0, 1.0, 1.0, 1.0],
            line_width: 1.0,
            fill_rule: FillRule::NonZero,
            opacity: 1.0,
            clip: None,
        }
    }
}

/// A shape the current path consists of *entirely*, and which can therefore be
/// drawn as one SDF quad instead of being tessellated.
///
/// Set by the shape helpers, cleared by any general path operation.
#[derive(Clone, Copy)]
enum Simple {
    /// Rounded rect in user space; `radius` 0 is a plain rectangle.
    RRect { rect: Rect, radius: f32 },
}

/// The drawing context. Borrows the frame's [`DrawList`] and emits into it.
pub struct Ctx<'a> {
    list: &'a mut DrawList,
    state: State,
    stack: Vec<State>,
    path: tess::PathBuf,
    simple: Option<Simple>,
}

impl<'a> Ctx<'a> {
    pub fn new(list: &'a mut DrawList) -> Ctx<'a> {
        Ctx {
            list,
            state: State::default(),
            stack: Vec::new(),
            path: tess::PathBuf::new(),
            simple: None,
        }
    }

    /// The list being drawn into, for interleaving direct `render2d` calls
    /// (images, glyph quads) with vector drawing.
    pub fn list(&mut self) -> &mut DrawList {
        self.list
    }

    // ---- state ----------------------------------------------------------

    pub fn save(&mut self) {
        self.stack.push(self.state);
    }

    /// Pop the state stack. A restore with nothing saved resets to defaults
    /// rather than panicking — an unbalanced pair is a UI bug, not a reason to
    /// take down the process mid-frame.
    pub fn restore(&mut self) {
        self.state = self.stack.pop().unwrap_or_default();
    }

    pub fn translate(&mut self, dx: f32, dy: f32) {
        self.state.ctm = self.state.ctm.translate(dx, dy);
    }

    pub fn scale(&mut self, sx: f32, sy: f32) {
        self.state.ctm = self.state.ctm.scale(sx, sy);
    }

    pub fn transform(&self) -> Affine {
        self.state.ctm
    }

    pub fn set_source_rgba(&mut self, r: f32, g: f32, b: f32, a: f32) {
        self.state.source = [r, g, b, a];
    }

    pub fn set_source_rgb(&mut self, r: f32, g: f32, b: f32) {
        self.state.source = [r, g, b, 1.0];
    }

    pub fn set_line_width(&mut self, w: f32) {
        self.state.line_width = w;
    }

    pub fn set_fill_rule(&mut self, rule: FillRule) {
        self.state.fill_rule = rule;
    }

    /// Multiplies the source alpha of everything drawn (fades).
    pub fn set_opacity(&mut self, a: f32) {
        self.state.opacity = a.clamp(0.0, 1.0);
    }

    pub fn opacity(&self) -> f32 {
        self.state.opacity
    }

    /// Clip to a rectangle in user space; nests by intersection.
    pub fn clip_rect(&mut self, r: Rect) {
        let mapped = self.map_rect(r);
        self.state.clip = Some(match self.state.clip {
            Some(c) => c.intersect(mapped).unwrap_or(Rect::ZERO),
            None => mapped,
        });
    }

    pub fn reset_clip(&mut self) {
        self.state.clip = None;
    }

    pub fn clip(&self) -> Option<Rect> {
        self.state.clip
    }

    // ---- path building --------------------------------------------------

    /// Start a new subpath with no current point.
    pub fn new_sub_path(&mut self) {
        self.path.new_sub_path();
        self.simple = None;
    }

    pub fn move_to(&mut self, x: f32, y: f32) {
        self.path.move_to(self.state.ctm.map(Point::new(x, y)));
        self.simple = None;
    }

    pub fn line_to(&mut self, x: f32, y: f32) {
        self.path.line_to(self.state.ctm.map(Point::new(x, y)));
        self.simple = None;
    }

    /// Cubic Bézier to `(x, y)` with the two given control points.
    pub fn curve_to(&mut self, c1x: f32, c1y: f32, c2x: f32, c2y: f32, x: f32, y: f32) {
        let m = self.state.ctm;
        self.path.curve_to(
            m.map(Point::new(c1x, c1y)),
            m.map(Point::new(c2x, c2y)),
            m.map(Point::new(x, y)),
        );
        self.simple = None;
    }

    /// Circular arc, angles in radians, sweeping from `a0` to `a1`.
    ///
    /// Flattened here rather than in the tessellator so the segment count can
    /// follow the *device* radius — an arc scaled up by the CTM needs more
    /// segments, and the tessellator no longer knows the scale by then.
    pub fn arc(&mut self, cx: f32, cy: f32, r: f32, a0: f32, a1: f32) {
        let device_r = (r * self.state.ctm.scale_factor()).abs().max(0.5);
        let sweep = (a1 - a0).abs();
        // ~1/3 px of sagitta at the outer edge; clamped so a full circle is
        // never coarser than 12 segments or finer than 512.
        let segs = ((sweep * device_r / 3.0).ceil() as usize).clamp(12, 512);
        for i in 0..=segs {
            let t = a0 + (a1 - a0) * (i as f32 / segs as f32);
            let (x, y) = (cx + r * t.cos(), cy + r * t.sin());
            if i == 0 && !self.path.has_current_point() {
                self.move_to(x, y);
            } else {
                self.line_to(x, y);
            }
        }
        self.simple = None;
    }

    pub fn close_path(&mut self) {
        self.path.close();
        self.simple = None;
    }

    /// Axis-aligned rectangle. Eligible for the SDF fast path when it is the
    /// only thing in the current path.
    pub fn rectangle(&mut self, x: f32, y: f32, w: f32, h: f32) {
        self.shape(Rect::from_xywh(x, y, w, h), 0.0);
    }

    /// Rounded rectangle. Eligible for the SDF fast path.
    pub fn rounded_rectangle(&mut self, x: f32, y: f32, w: f32, h: f32, radius: f32) {
        self.shape(Rect::from_xywh(x, y, w, h), radius);
    }

    /// Circle centred on `(cx, cy)`. Eligible for the SDF fast path — a
    /// rounded rect whose radius is half its side.
    pub fn circle(&mut self, cx: f32, cy: f32, r: f32) {
        self.shape(Rect::from_xywh(cx - r, cy - r, r * 2.0, r * 2.0), r);
    }

    /// Record a rounded rect both as a fast-path candidate and as real path
    /// geometry, so a mixed path (or a stroke) still has something to
    /// tessellate.
    fn shape(&mut self, rect: Rect, radius: f32) {
        let first = self.path.is_empty();
        self.push_rrect_path(rect, radius);
        // Only a path consisting of exactly this one shape can take the fast
        // path; anything already there makes it a general path.
        self.simple = first.then_some(Simple::RRect { rect, radius });
    }

    fn push_rrect_path(&mut self, rect: Rect, radius: f32) {
        let (x0, y0, x1, y1) = (rect.min.x, rect.min.y, rect.max.x, rect.max.y);
        let r = radius
            .min(rect.width() * 0.5)
            .min(rect.height() * 0.5)
            .max(0.0);
        if r <= 0.0 {
            let m = self.state.ctm;
            self.path.move_to(m.map(Point::new(x0, y0)));
            self.path.line_to(m.map(Point::new(x1, y0)));
            self.path.line_to(m.map(Point::new(x1, y1)));
            self.path.line_to(m.map(Point::new(x0, y1)));
            self.path.close();
            return;
        }
        const HALF_PI: f32 = std::f32::consts::FRAC_PI_2;
        self.path.new_sub_path();
        self.arc(x1 - r, y0 + r, r, -HALF_PI, 0.0);
        self.arc(x1 - r, y1 - r, r, 0.0, HALF_PI);
        self.arc(x0 + r, y1 - r, r, HALF_PI, std::f32::consts::PI);
        self.arc(
            x0 + r,
            y0 + r,
            r,
            std::f32::consts::PI,
            1.5 * std::f32::consts::PI,
        );
        self.path.close();
    }

    // ---- painting -------------------------------------------------------

    /// Fill the current path, then clear it.
    pub fn fill(&mut self) {
        self.fill_preserve();
        self.path.clear();
        self.simple = None;
    }

    /// Fill the current path, keeping it for a following stroke.
    pub fn fill_preserve(&mut self) {
        let color = self.color();
        if color.0[3] == 0 {
            return;
        }
        if let Some(Simple::RRect { rect, radius }) = self.simple {
            if self.state.ctm.is_axis_aligned() {
                let dev = self.map_rect(rect);
                let Some(vis) = self.clipped(dev) else { return };
                // Only exact when the clip did not cut the shape: a cut
                // rounded rect would need its corners recomputed, so fall
                // through to the tessellator in that case.
                if radius == 0.0 || vis == dev {
                    let r = radius * self.state.ctm.scale_factor();
                    self.list.rect(vis, color, r);
                    return;
                }
            }
        }
        let rule = self.state.fill_rule;
        let clip = self.state.clip;
        tess::fill(self.list, &self.path, rule, color, clip);
    }

    /// Stroke the current path, then clear it.
    pub fn stroke(&mut self) {
        let color = self.color();
        if color.0[3] != 0 {
            let width = (self.state.line_width * self.state.ctm.scale_factor()).max(0.1);
            let clip = self.state.clip;
            tess::stroke(self.list, &self.path, width, color, clip);
        }
        self.path.clear();
        self.simple = None;
    }

    /// Discard the current path without painting.
    pub fn clear_path(&mut self) {
        self.path.clear();
        self.simple = None;
    }

    // ---- helpers --------------------------------------------------------

    fn color(&self) -> Rgba {
        let [r, g, b, a] = self.state.source;
        Rgba::new(r, g, b, a * self.state.opacity)
    }

    fn map_rect(&self, r: Rect) -> Rect {
        let a = self.state.ctm.map(r.min);
        let b = self.state.ctm.map(r.max);
        Rect {
            min: Point::new(a.x.min(b.x), a.y.min(b.y)),
            max: Point::new(a.x.max(b.x), a.y.max(b.y)),
        }
    }

    fn clipped(&self, r: Rect) -> Option<Rect> {
        match self.state.clip {
            Some(c) => r.intersect(c),
            None => Some(r),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Bytes in one `render2d` vertex; a quad is six of them.
    fn quad_bytes(list: &DrawList) -> u64 {
        list.byte_size()
    }

    fn one_quad() -> u64 {
        let mut l = DrawList::new(1.0);
        l.solid(
            Rect::from_xywh(0.0, 0.0, 1.0, 1.0),
            Rgba::new(1.0, 1.0, 1.0, 1.0),
        );
        l.byte_size()
    }

    #[test]
    fn affine_translate_then_scale_composes_like_cairo() {
        let m = Affine::IDENTITY.translate(10.0, 20.0).scale(2.0, 3.0);
        // Scale applies in the translated frame, as cairo's does.
        let p = m.map(Point::new(1.0, 1.0));
        assert_eq!(p, Point::new(12.0, 23.0));
    }

    #[test]
    fn translate_and_scale_stay_axis_aligned() {
        let m = Affine::IDENTITY.translate(5.0, 5.0).scale(2.0, 2.0);
        assert!(m.is_axis_aligned());
        assert_eq!(m.scale_factor(), 2.0);
    }

    #[test]
    fn rect_fill_takes_the_sdf_fast_path() {
        let mut l = DrawList::new(1.0);
        let mut c = Ctx::new(&mut l);
        c.set_source_rgb(1.0, 0.0, 0.0);
        c.rectangle(0.0, 0.0, 10.0, 10.0);
        c.fill();
        assert_eq!(
            quad_bytes(&l),
            one_quad(),
            "a plain rect must be one quad, not tessellated"
        );
    }

    #[test]
    fn circle_fill_takes_the_sdf_fast_path() {
        let mut l = DrawList::new(1.0);
        let mut c = Ctx::new(&mut l);
        c.set_source_rgb(1.0, 1.0, 1.0);
        c.circle(20.0, 20.0, 8.0);
        c.fill();
        assert_eq!(
            quad_bytes(&l),
            one_quad(),
            "a circle is a rounded rect, not a fan"
        );
    }

    #[test]
    fn arbitrary_path_is_tessellated_with_a_fringe() {
        let mut l = DrawList::new(1.0);
        let mut c = Ctx::new(&mut l);
        c.set_source_rgb(1.0, 1.0, 1.0);
        c.move_to(0.0, 0.0);
        c.line_to(10.0, 0.0);
        c.line_to(5.0, 8.0);
        c.close_path();
        c.fill();
        // A triangle is 1 interior tri plus a fringe ring around 3 edges, so
        // comfortably more than a single quad.
        assert!(
            quad_bytes(&l) > one_quad(),
            "expected tessellated geometry, got {}",
            quad_bytes(&l)
        );
    }

    #[test]
    fn a_second_shape_disqualifies_the_fast_path() {
        let mut l = DrawList::new(1.0);
        let mut c = Ctx::new(&mut l);
        c.set_source_rgb(1.0, 1.0, 1.0);
        c.rectangle(0.0, 0.0, 10.0, 10.0);
        c.rectangle(20.0, 0.0, 10.0, 10.0);
        c.fill();
        assert!(
            quad_bytes(&l) > one_quad(),
            "two rects in one path must tessellate"
        );
    }

    #[test]
    fn fully_transparent_source_draws_nothing() {
        let mut l = DrawList::new(1.0);
        let mut c = Ctx::new(&mut l);
        c.set_source_rgba(1.0, 1.0, 1.0, 0.0);
        c.rectangle(0.0, 0.0, 10.0, 10.0);
        c.fill();
        assert!(l.is_empty());
    }

    #[test]
    fn opacity_multiplies_the_source_alpha() {
        let mut l = DrawList::new(1.0);
        let mut c = Ctx::new(&mut l);
        c.set_source_rgba(1.0, 1.0, 1.0, 1.0);
        c.set_opacity(0.0);
        c.rectangle(0.0, 0.0, 10.0, 10.0);
        c.fill();
        assert!(l.is_empty(), "opacity 0 must suppress the draw");
    }

    #[test]
    fn clip_nests_by_intersection() {
        let mut l = DrawList::new(1.0);
        let mut c = Ctx::new(&mut l);
        c.clip_rect(Rect::from_xywh(0.0, 0.0, 100.0, 100.0));
        c.clip_rect(Rect::from_xywh(50.0, 50.0, 100.0, 100.0));
        assert_eq!(c.clip(), Some(Rect::from_xywh(50.0, 50.0, 50.0, 50.0)));
    }

    #[test]
    fn clip_outside_the_shape_suppresses_it() {
        let mut l = DrawList::new(1.0);
        let mut c = Ctx::new(&mut l);
        c.set_source_rgb(1.0, 1.0, 1.0);
        c.clip_rect(Rect::from_xywh(200.0, 200.0, 10.0, 10.0));
        c.rectangle(0.0, 0.0, 10.0, 10.0);
        c.fill();
        assert!(l.is_empty());
    }

    #[test]
    fn save_restore_round_trips_state() {
        let mut l = DrawList::new(1.0);
        let mut c = Ctx::new(&mut l);
        c.translate(10.0, 10.0);
        c.save();
        c.translate(5.0, 5.0);
        c.set_line_width(9.0);
        c.restore();
        assert_eq!(c.transform().map(Point::ZERO), Point::new(10.0, 10.0));
    }

    #[test]
    fn unbalanced_restore_resets_rather_than_panicking() {
        let mut l = DrawList::new(1.0);
        let mut c = Ctx::new(&mut l);
        c.translate(10.0, 10.0);
        c.restore();
        assert_eq!(c.transform(), Affine::IDENTITY);
    }
}

#[cfg(test)]
mod aa_tests {
    use super::*;

    fn alphas(list: &DrawList) -> (u8, u8) {
        let mut lo = u8::MAX;
        let mut hi = u8::MIN;
        for v in list.vertices() {
            lo = lo.min(v.color[3]);
            hi = hi.max(v.color[3]);
        }
        (lo, hi)
    }

    /// The regression test for the jaggies: a filled path must reach the draw
    /// list with a spread of vertex alphas, because that gradient *is* the
    /// anti-aliasing. The first implementation keyed the feather off lyon's
    /// stroke side, which is relative to the direction of travel, so contours
    /// wound the "wrong" way came out fully opaque — no ramp, hard edges.
    #[test]
    fn a_filled_path_carries_an_alpha_ramp() {
        let mut l = DrawList::new(1.0);
        let mut c = Ctx::new(&mut l);
        c.set_source_rgba(1.0, 1.0, 1.0, 1.0);
        c.move_to(0.0, 0.0);
        c.line_to(10.0, 0.0);
        c.line_to(5.0, 8.0);
        c.close_path();
        c.fill();
        let (lo, hi) = alphas(&l);
        assert_eq!(hi, 255, "the interior must be opaque");
        assert_eq!(lo, 0, "the feather must reach fully transparent");
    }

    /// And the same with the points listed the other way round.
    #[test]
    fn the_alpha_ramp_survives_reversed_winding() {
        let mut l = DrawList::new(1.0);
        let mut c = Ctx::new(&mut l);
        c.set_source_rgba(1.0, 1.0, 1.0, 1.0);
        c.move_to(5.0, 8.0);
        c.line_to(10.0, 0.0);
        c.line_to(0.0, 0.0);
        c.close_path();
        c.fill();
        let (lo, hi) = alphas(&l);
        assert_eq!(hi, 255);
        assert_eq!(lo, 0);
    }

    #[test]
    fn a_stroke_carries_an_alpha_ramp() {
        let mut l = DrawList::new(1.0);
        let mut c = Ctx::new(&mut l);
        c.set_source_rgba(1.0, 1.0, 1.0, 1.0);
        c.set_line_width(2.0);
        c.move_to(0.0, 0.0);
        c.line_to(20.0, 5.0);
        c.stroke();
        let (lo, hi) = alphas(&l);
        assert_eq!(hi, 255, "the stroke core must be opaque");
        assert_eq!(lo, 0, "the stroke edges must feather out");
    }

    /// A translucent source must scale the whole ramp, not clamp it.
    #[test]
    fn the_ramp_scales_with_source_alpha() {
        let mut l = DrawList::new(1.0);
        let mut c = Ctx::new(&mut l);
        c.set_source_rgba(1.0, 1.0, 1.0, 0.5);
        c.move_to(0.0, 0.0);
        c.line_to(10.0, 0.0);
        c.line_to(5.0, 8.0);
        c.close_path();
        c.fill();
        let (lo, hi) = alphas(&l);
        assert!(
            (hi as i16 - 128).abs() <= 1,
            "interior should be ~50% alpha, got {hi}"
        );
        assert_eq!(lo, 0);
    }
}
