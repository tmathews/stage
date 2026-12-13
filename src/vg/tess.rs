//! Path accumulation, triangulation and anti-aliasing.
//!
//! Points arrive already mapped through the CTM, so everything here is in
//! logical pixels and the tessellator never needs to know about transforms.
//!
//! Two things are produced from a path:
//!
//! - the **interior**, triangulated by lyon (winding rules, holes,
//!   self-intersection);
//! - the **fringe**, a one-pixel feathered band built here from the path's own
//!   flattened contours.
//!
//! The fringe is built locally rather than by stroking the outline with lyon,
//! because a stroke's inner/outer side is defined relative to the direction of
//! travel — and UI paths have no consistent winding (an arc sweeps whichever
//! way its angles run, a triangle whichever way its points were listed). Using
//! `StrokeVertex::side()` therefore feathered the wrong side of roughly half of
//! them, which reads as no anti-aliasing at all. A contour's signed area *does*
//! tell you which way is out, so that is what decides here.

use lyon_tessellation::geometry_builder::BuffersBuilder;
use lyon_tessellation::path::Path as LyonPath;
use lyon_tessellation::{FillOptions, FillTessellator, FillVertex, VertexBuffers};

use super::FillRule;
use crate::geom::{Point, Rect};
use crate::render2d::{DrawList, Rgba};

/// Width of the anti-aliasing feather, in logical pixels.
const FRINGE: f32 = 1.0;

/// Curve flattening tolerance, in logical pixels.
const TOLERANCE: f32 = 0.1;

/// Points closer than this are treated as coincident; a zero-length edge has no
/// direction and would produce a NaN normal.
const EPS: f32 = 1e-4;

/// One flattened subpath.
#[derive(Clone)]
struct Contour {
    pts: Vec<Point>,
    closed: bool,
}

/// An accumulating path.
///
/// Feeds lyon's builder for the interior and keeps a flattened copy of each
/// contour for the fringe and for stroking.
#[derive(Clone)]
pub struct PathBuf {
    builder: lyon_tessellation::path::path::Builder,
    contours: Vec<Contour>,
    open: bool,
    current: Option<Point>,
    empty: bool,
}

impl PathBuf {
    pub fn new() -> PathBuf {
        PathBuf {
            builder: LyonPath::builder(),
            contours: Vec::new(),
            open: false,
            current: None,
            empty: true,
        }
    }

    pub fn is_empty(&self) -> bool {
        self.empty
    }

    pub fn has_current_point(&self) -> bool {
        self.current.is_some()
    }

    pub fn new_sub_path(&mut self) {
        self.end(false);
        self.current = None;
    }

    pub fn move_to(&mut self, p: Point) {
        self.end(false);
        self.builder.begin(pt(p));
        self.contours.push(Contour {
            pts: vec![p],
            closed: false,
        });
        self.open = true;
        self.current = Some(p);
        self.empty = false;
    }

    pub fn line_to(&mut self, p: Point) {
        // A line with no current point starts the subpath, matching cairo:
        // line_to before move_to is a move_to.
        if !self.open {
            self.move_to(p);
            return;
        }
        self.builder.line_to(pt(p));
        self.push_pt(p);
        self.current = Some(p);
    }

    pub fn curve_to(&mut self, c1: Point, c2: Point, p: Point) {
        if !self.open {
            self.move_to(c1);
        }
        let from = self.current.unwrap_or(c1);
        self.builder.cubic_bezier_to(pt(c1), pt(c2), pt(p));
        // Flatten for the contour copy. Segment count follows the control
        // polygon's length, which bounds how far the curve can stray.
        let span = dist(from, c1) + dist(c1, c2) + dist(c2, p);
        let segs = ((span / (TOLERANCE * 8.0)).sqrt().ceil() as usize).clamp(4, 64);
        for i in 1..=segs {
            let t = i as f32 / segs as f32;
            self.push_pt(cubic_at(from, c1, c2, p, t));
        }
        self.current = Some(p);
    }

    pub fn close(&mut self) {
        self.end(true);
        self.current = None;
    }

    pub fn clear(&mut self) {
        *self = PathBuf::new();
    }

    fn push_pt(&mut self, p: Point) {
        if let Some(c) = self.contours.last_mut() {
            if c.pts.last().is_none_or(|last| dist(*last, p) > EPS) {
                c.pts.push(p);
            }
        }
    }

    fn end(&mut self, close: bool) {
        if self.open {
            self.builder.end(close);
            if close {
                if let Some(c) = self.contours.last_mut() {
                    c.closed = true;
                }
            }
            self.open = false;
        }
    }

    /// Finish and hand the interior to lyon. Consumes the builder, so callers
    /// work on a clone.
    fn build(&mut self) -> LyonPath {
        self.end(false);
        std::mem::replace(self, PathBuf::new()).builder.build()
    }
}

impl Default for PathBuf {
    fn default() -> PathBuf {
        PathBuf::new()
    }
}

fn pt(p: Point) -> lyon_tessellation::math::Point {
    lyon_tessellation::math::point(p.x, p.y)
}

fn dist(a: Point, b: Point) -> f32 {
    ((b.x - a.x).powi(2) + (b.y - a.y).powi(2)).sqrt()
}

fn cubic_at(p0: Point, p1: Point, p2: Point, p3: Point, t: f32) -> Point {
    let u = 1.0 - t;
    let (a, b, c, d) = (u * u * u, 3.0 * u * u * t, 3.0 * u * t * t, t * t * t);
    Point::new(
        a * p0.x + b * p1.x + c * p2.x + d * p3.x,
        a * p0.y + b * p1.y + c * p2.y + d * p3.y,
    )
}

/// Twice the signed area of a closed polygon (the shoelace sum).
///
/// In this y-down space a positive value means the outward normal of an edge
/// `a → b` with direction `d` is `(d.y, -d.x)`; negative flips it.
fn signed_area2(pts: &[Point]) -> f32 {
    let mut a = 0.0;
    for i in 0..pts.len() {
        let p = pts[i];
        let q = pts[(i + 1) % pts.len()];
        a += p.x * q.y - q.x * p.y;
    }
    a
}

/// Per-vertex outward offset vectors for a closed contour, mitred at corners.
fn outward(pts: &[Point], dist_px: f32) -> Vec<Point> {
    let n = pts.len();
    let sign = if signed_area2(pts) >= 0.0 { 1.0 } else { -1.0 };
    let edge_normal = |i: usize| {
        let a = pts[i];
        let b = pts[(i + 1) % n];
        let (dx, dy) = (b.x - a.x, b.y - a.y);
        let len = (dx * dx + dy * dy).sqrt().max(EPS);
        Point::new(dy / len * sign, -dx / len * sign)
    };
    (0..n)
        .map(|i| {
            let n0 = edge_normal((i + n - 1) % n); // edge arriving at i
            let n1 = edge_normal(i); // edge leaving i
            let mut m = Point::new(n0.x + n1.x, n0.y + n1.y);
            let len = (m.x * m.x + m.y * m.y).sqrt();
            if len < EPS {
                // A perfect reversal (a spike); fall back to the outgoing edge.
                m = n1;
            } else {
                m = Point::new(m.x / len, m.y / len);
            }
            // Mitre: extend so the offset band keeps its width through the
            // corner. Clamped so a near-reversal cannot shoot off to infinity.
            let cos = (m.x * n1.x + m.y * n1.y).abs().max(0.25);
            Point::new(m.x * dist_px / cos, m.y * dist_px / cos)
        })
        .collect()
}

/// Fill a path: lyon for the interior, a locally-built feather for the edge.
pub fn fill(list: &mut DrawList, path: &PathBuf, rule: FillRule, color: Rgba, clip: Option<Rect>) {
    let mut owned = path.clone();
    let contours = owned.contours.clone();
    let lyon_path = owned.build();

    let mut geom: VertexBuffers<Point, u32> = VertexBuffers::new();
    let opts = FillOptions::tolerance(TOLERANCE).with_fill_rule(match rule {
        FillRule::NonZero => lyon_tessellation::FillRule::NonZero,
        FillRule::EvenOdd => lyon_tessellation::FillRule::EvenOdd,
    });
    if FillTessellator::new()
        .tessellate_path(
            &lyon_path,
            &opts,
            &mut BuffersBuilder::new(&mut geom, |v: FillVertex| {
                let p = v.position();
                Point::new(p.x, p.y)
            }),
        )
        .is_err()
    {
        return;
    }
    for tri in geom.indices.chunks_exact(3) {
        let v = |i: u32| geom.vertices[i as usize];
        emit_tri(list, v(tri[0]), v(tri[1]), v(tri[2]), [color; 3], clip);
    }

    // Feather outward from each contour: opaque on the path, transparent one
    // pixel out, so coverage ramps across a pixel instead of ending on a hard
    // triangle edge.
    let clear = fade(color, 0.0);
    for c in &contours {
        if c.pts.len() < 3 {
            continue;
        }
        let off = outward(&c.pts, FRINGE);
        let n = c.pts.len();
        for i in 0..n {
            let j = (i + 1) % n;
            let (a, b) = (c.pts[i], c.pts[j]);
            let ao = Point::new(a.x + off[i].x, a.y + off[i].y);
            let bo = Point::new(b.x + off[j].x, b.y + off[j].y);
            emit_tri(list, a, b, bo, [color, color, clear], clip);
            emit_tri(list, a, bo, ao, [color, clear, clear], clip);
        }
    }
}

/// Stroke a path as a feathered ribbon along each contour.
///
/// Built here rather than by lyon so the edges get the same one-pixel feather
/// as fills — and because every stroke in this UI is thin (1–2 px), where a
/// mitred ribbon is exactly right. Joins are mitred and caps are butt; round
/// joins would matter for thick decorative strokes, which nothing draws yet.
pub fn stroke(list: &mut DrawList, path: &PathBuf, width: f32, color: Rgba, clip: Option<Rect>) {
    let half = (width * 0.5).max(0.05);
    // Keep a solid core only if the stroke is wider than the feather; below
    // that the ribbon is all ramp, which is what a hairline should look like.
    let core = (half - FRINGE * 0.5).max(0.0);
    let outer = half + FRINGE * 0.5;
    let clear = fade(color, 0.0);

    for c in &path.contours {
        if c.pts.len() < 2 {
            continue;
        }
        // A closed contour's normals must wrap; an open one extends its end
        // normals so the caps sit square.
        let pts = &c.pts;
        let n = pts.len();
        let normals: Vec<Point> = (0..n)
            .map(|i| {
                let prev = if i == 0 {
                    if c.closed {
                        n - 1
                    } else {
                        0
                    }
                } else {
                    i - 1
                };
                let next = if i + 1 == n {
                    if c.closed {
                        0
                    } else {
                        i
                    }
                } else {
                    i + 1
                };
                let seg = |a: usize, b: usize| {
                    let (p, q) = (pts[a], pts[b]);
                    let (dx, dy) = (q.x - p.x, q.y - p.y);
                    let len = (dx * dx + dy * dy).sqrt();
                    (len > EPS).then(|| Point::new(dy / len, -dx / len))
                };
                let n0 = seg(prev, i);
                let n1 = seg(i, next);
                let m = match (n0, n1) {
                    (Some(a), Some(b)) => Point::new(a.x + b.x, a.y + b.y),
                    (Some(a), None) => a,
                    (None, Some(b)) => b,
                    (None, None) => Point::new(0.0, 0.0),
                };
                let len = (m.x * m.x + m.y * m.y).sqrt();
                if len < EPS {
                    return Point::new(0.0, 0.0);
                }
                let u = Point::new(m.x / len, m.y / len);
                let base = n1.or(n0).unwrap_or(u);
                let cos = (u.x * base.x + u.y * base.y).abs().max(0.25);
                Point::new(u.x / cos, u.y / cos)
            })
            .collect();

        let last = if c.closed { n } else { n - 1 };
        for i in 0..last {
            let j = (i + 1) % n;
            let (p, q) = (pts[i], pts[j]);
            let (np, nq) = (normals[i], normals[j]);
            let at = |base: Point, nrm: Point, d: f32| {
                Point::new(base.x + nrm.x * d, base.y + nrm.y * d)
            };

            // Three bands per segment: outer feather, solid core, inner
            // feather. With core == 0 the two feathers meet on the centreline.
            let bands = [
                (
                    at(p, np, outer),
                    at(q, nq, outer),
                    clear,
                    at(p, np, core),
                    at(q, nq, core),
                    color,
                ),
                (
                    at(p, np, core),
                    at(q, nq, core),
                    color,
                    at(p, np, -core),
                    at(q, nq, -core),
                    color,
                ),
                (
                    at(p, np, -core),
                    at(q, nq, -core),
                    color,
                    at(p, np, -outer),
                    at(q, nq, -outer),
                    clear,
                ),
            ];
            for (a, b, ca, d, e, cd) in bands {
                if dist(a, d) < EPS && dist(b, e) < EPS {
                    continue;
                }
                emit_tri(list, a, b, e, [ca, ca, cd], clip);
                emit_tri(list, a, e, d, [ca, cd, cd], clip);
            }
        }
    }
}

/// Push one triangle, culled against the clip by bounding box.
///
/// The rectangle-only clip cannot cut arbitrary geometry, so a partially
/// covered triangle is drawn whole. See the module docs.
fn emit_tri(
    list: &mut DrawList,
    a: Point,
    b: Point,
    c: Point,
    colors: [Rgba; 3],
    clip: Option<Rect>,
) {
    if let Some(r) = clip {
        let (minx, maxx) = (a.x.min(b.x).min(c.x), a.x.max(b.x).max(c.x));
        let (miny, maxy) = (a.y.min(b.y).min(c.y), a.y.max(b.y).max(c.y));
        if maxx < r.min.x || minx > r.max.x || maxy < r.min.y || miny > r.max.y {
            return;
        }
    }
    list.tri(a, b, c, colors);
}

fn fade(c: Rgba, a: f32) -> Rgba {
    let mut out = c;
    out.0[3] = (c.0[3] as f32 * a).round().clamp(0.0, 255.0) as u8;
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn square() -> Vec<Point> {
        vec![
            Point::new(0.0, 0.0),
            Point::new(10.0, 0.0),
            Point::new(10.0, 10.0),
            Point::new(0.0, 10.0),
        ]
    }

    #[test]
    fn fringe_expands_a_clockwise_square_outward() {
        let pts = square();
        let off = outward(&pts, 1.0);
        for (p, o) in pts.iter().zip(&off) {
            let moved = Point::new(p.x + o.x, p.y + o.y);
            // Every corner must move away from the centre (5, 5).
            let before = (p.x - 5.0).abs().max((p.y - 5.0).abs());
            let after = (moved.x - 5.0).abs().max((moved.y - 5.0).abs());
            assert!(after > before, "corner {p:?} moved inward to {moved:?}");
        }
    }

    #[test]
    fn fringe_expands_outward_whatever_the_winding() {
        // The same square listed the other way round must still expand. This
        // is the bug the previous stroke-based fringe had: it keyed off the
        // direction of travel, so reversed contours feathered inward.
        let mut pts = square();
        pts.reverse();
        let off = outward(&pts, 1.0);
        for (p, o) in pts.iter().zip(&off) {
            let moved = Point::new(p.x + o.x, p.y + o.y);
            let before = (p.x - 5.0).abs().max((p.y - 5.0).abs());
            let after = (moved.x - 5.0).abs().max((moved.y - 5.0).abs());
            assert!(after > before, "corner {p:?} moved inward to {moved:?}");
        }
    }

    #[test]
    fn mitre_keeps_the_band_width_at_a_corner() {
        let pts = square();
        let off = outward(&pts, 1.0);
        // A 90° corner mitres to sqrt(2) times the offset distance.
        let len = (off[0].x * off[0].x + off[0].y * off[0].y).sqrt();
        assert!(
            (len - 2f32.sqrt()).abs() < 1e-3,
            "expected a mitred corner, got {len}"
        );
    }

    #[test]
    fn signed_area_sign_matches_winding() {
        let pts = square();
        let a = signed_area2(&pts);
        let mut rev = pts.clone();
        rev.reverse();
        assert!(a * signed_area2(&rev) < 0.0, "reversing must flip the sign");
    }

    #[test]
    fn coincident_points_are_dropped() {
        let mut p = PathBuf::new();
        p.move_to(Point::new(0.0, 0.0));
        p.line_to(Point::new(0.0, 0.0));
        p.line_to(Point::new(5.0, 0.0));
        assert_eq!(
            p.contours[0].pts.len(),
            2,
            "a zero-length edge has no normal"
        );
    }
}
