#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Point {
    pub x: f32,
    pub y: f32,
}

impl Point {
    pub const ZERO: Point = Point { x: 0.0, y: 0.0 };

    pub fn new(x: f32, y: f32) -> Point {
        Point { x, y }
    }

    pub fn add(self, o: Point) -> Point {
        Point::new(self.x + o.x, self.y + o.y)
    }

    pub fn sub(self, o: Point) -> Point {
        Point::new(self.x - o.x, self.y - o.y)
    }

    pub fn scale(self, s: f32) -> Point {
        Point::new(self.x * s, self.y * s)
    }

    pub fn lerp(self, target: Point, t: f32) -> Point {
        Point::new(
            self.x + (target.x - self.x) * t,
            self.y + (target.y - self.y) * t,
        )
    }

    pub fn length(self) -> f32 {
        (self.x * self.x + self.y * self.y).sqrt()
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Rect {
    pub min: Point,
    pub max: Point,
}

impl Rect {
    pub const ZERO: Rect = Rect {
        min: Point::ZERO,
        max: Point::ZERO,
    };

    pub fn from_xywh(x: f32, y: f32, w: f32, h: f32) -> Rect {
        Rect {
            min: Point::new(x, y),
            max: Point::new(x + w, y + h),
        }
    }

    pub fn width(self) -> f32 {
        self.max.x - self.min.x
    }

    pub fn height(self) -> f32 {
        self.max.y - self.min.y
    }

    pub fn center(self) -> Point {
        Point::new(
            (self.min.x + self.max.x) * 0.5,
            (self.min.y + self.max.y) * 0.5,
        )
    }

    pub fn offset(self, p: Point) -> Rect {
        Rect {
            min: self.min.add(p),
            max: self.max.add(p),
        }
    }

    pub fn contains(self, p: Point) -> bool {
        p.x >= self.min.x && p.x <= self.max.x && p.y >= self.min.y && p.y <= self.max.y
    }

    pub fn intersects(self, o: Rect) -> bool {
        self.min.x <= o.max.x
            && o.min.x <= self.max.x
            && self.min.y <= o.max.y
            && o.min.y <= self.max.y
    }

    pub fn intersect(self, o: Rect) -> Option<Rect> {
        let r = Rect {
            min: Point::new(self.min.x.max(o.min.x), self.min.y.max(o.min.y)),
            max: Point::new(self.max.x.min(o.max.x), self.max.y.min(o.max.y)),
        };
        (r.min.x < r.max.x && r.min.y < r.max.y).then_some(r)
    }
}

/// A region of the surface to hit-test: what input handling asks "is the
/// pointer in it" of. Each matches a way render2d draws, so the
/// edge that takes a click is the edge that is drawn.
#[derive(Clone, Debug, PartialEq)]
pub enum Shape {
    Rect(Rect),
    /// A rect with rounded corners, as `DrawList::rect` draws it: the
    /// radius is clamped to half the shorter side, so a pill is a capsule.
    RRect {
        rect: Rect,
        radius: f32,
    },
    Circle {
        center: Point,
        radius: f32,
    },
    /// A closed polygon, its points in order (the last joins the first).
    /// Inside is by the even-odd rule, so a path that crosses itself has
    /// holes where it overlaps.
    Path(Vec<Point>),
    /// In any of them.
    Union(Vec<Shape>),
    /// In the first and not the second: a panel with a notch, a ring.
    Cut(Box<Shape>, Box<Shape>),
}

impl From<Rect> for Shape {
    fn from(r: Rect) -> Shape {
        Shape::Rect(r)
    }
}

impl Shape {
    pub fn rrect(rect: Rect, radius: f32) -> Shape {
        Shape::RRect { rect, radius }
    }

    pub fn circle(center: Point, radius: f32) -> Shape {
        Shape::Circle { center, radius }
    }

    /// `self` less `hole`.
    pub fn cut(self, hole: Shape) -> Shape {
        Shape::Cut(Box::new(self), Box::new(hole))
    }

    pub fn contains(&self, p: Point) -> bool {
        match self {
            Shape::Rect(r) => r.contains(p),
            Shape::RRect { rect, radius } => {
                if !rect.contains(p) {
                    return false;
                }
                // The shader's rounded-rect distance (ui.frag rrect_sd):
                // inside where it is at most 0.
                let half = Point::new(rect.width() * 0.5, rect.height() * 0.5);
                let r = radius.clamp(0.0, half.x.min(half.y));
                let c = rect.center();
                let q = Point::new(
                    (p.x - c.x).abs() - half.x + r,
                    (p.y - c.y).abs() - half.y + r,
                );
                let outside = Point::new(q.x.max(0.0), q.y.max(0.0)).length();
                outside + q.x.max(q.y).min(0.0) - r <= 0.0
            }
            Shape::Circle { center, radius } => p.sub(*center).length() <= *radius,
            Shape::Path(pts) => {
                // Even-odd: a ray to the right crosses the edges an odd
                // number of times from inside.
                let mut inside = false;
                let n = pts.len();
                for i in 0..n {
                    let (a, b) = (pts[i], pts[(i + n - 1) % n]);
                    if (a.y > p.y) != (b.y > p.y)
                        && p.x < (b.x - a.x) * (p.y - a.y) / (b.y - a.y) + a.x
                    {
                        inside = !inside;
                    }
                }
                inside
            }
            Shape::Union(parts) => parts.iter().any(|s| s.contains(p)),
            Shape::Cut(outer, hole) => outer.contains(p) && !hole.contains(p),
        }
    }

    /// The smallest rect around it ([`Rect::ZERO`] for an empty one).
    pub fn bounds(&self) -> Rect {
        let around = |a: Rect, b: Rect| Rect {
            min: Point::new(a.min.x.min(b.min.x), a.min.y.min(b.min.y)),
            max: Point::new(a.max.x.max(b.max.x), a.max.y.max(b.max.y)),
        };
        match self {
            Shape::Rect(r) | Shape::RRect { rect: r, .. } => *r,
            Shape::Circle { center, radius } => Rect::from_xywh(
                center.x - radius,
                center.y - radius,
                radius * 2.0,
                radius * 2.0,
            ),
            Shape::Path(pts) => match pts.split_first() {
                Some((first, rest)) => rest.iter().fold(
                    Rect {
                        min: *first,
                        max: *first,
                    },
                    |r, p| around(r, Rect { min: *p, max: *p }),
                ),
                None => Rect::ZERO,
            },
            Shape::Union(parts) => parts
                .iter()
                .map(Shape::bounds)
                .reduce(around)
                .unwrap_or(Rect::ZERO),
            Shape::Cut(outer, _) => outer.bounds(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn p(x: f32, y: f32) -> Point {
        Point::new(x, y)
    }

    #[test]
    fn a_rounded_rect_misses_its_corners() {
        let s = Shape::rrect(Rect::from_xywh(0.0, 0.0, 100.0, 40.0), 10.0);
        assert!(s.contains(p(50.0, 20.0)));
        assert!(s.contains(p(1.0, 20.0)), "the straight edge is whole");
        assert!(!s.contains(p(1.0, 1.0)), "the corner is cut away");
        assert!(s.contains(p(4.0, 4.0)), "inside the arc");
        // A radius past half the height makes a capsule, as drawn.
        let pill = Shape::rrect(Rect::from_xywh(0.0, 0.0, 100.0, 20.0), 50.0);
        assert!(!pill.contains(p(2.0, 2.0)));
        assert!(pill.contains(p(10.0, 10.0)));
    }

    #[test]
    fn a_circle_is_a_distance() {
        let s = Shape::circle(p(10.0, 10.0), 5.0);
        assert!(s.contains(p(13.0, 13.0)));
        assert!(!s.contains(p(14.0, 14.0)), "inside its bounds, outside it");
        assert_eq!(s.bounds(), Rect::from_xywh(5.0, 5.0, 10.0, 10.0));
    }

    #[test]
    fn a_path_is_inside_by_even_odd() {
        // An L: the notch at the top right is outside.
        let l = Shape::Path(vec![
            p(0.0, 0.0),
            p(10.0, 0.0),
            p(10.0, 10.0),
            p(20.0, 10.0),
            p(20.0, 20.0),
            p(0.0, 20.0),
        ]);
        assert!(l.contains(p(5.0, 5.0)));
        assert!(l.contains(p(15.0, 15.0)));
        assert!(!l.contains(p(15.0, 5.0)), "the notch");
        assert_eq!(l.bounds(), Rect::from_xywh(0.0, 0.0, 20.0, 20.0));
        assert!(!Shape::Path(Vec::new()).contains(p(0.0, 0.0)));
    }

    #[test]
    fn unions_and_cuts_combine() {
        let ring = Shape::circle(p(0.0, 0.0), 10.0).cut(Shape::circle(p(0.0, 0.0), 5.0));
        assert!(ring.contains(p(7.0, 0.0)));
        assert!(!ring.contains(p(2.0, 0.0)), "the hole");
        let two = Shape::Union(vec![
            Rect::from_xywh(0.0, 0.0, 5.0, 5.0).into(),
            Rect::from_xywh(10.0, 0.0, 5.0, 5.0).into(),
        ]);
        assert!(two.contains(p(12.0, 2.0)));
        assert!(!two.contains(p(7.0, 2.0)), "between them");
        assert_eq!(two.bounds(), Rect::from_xywh(0.0, 0.0, 15.0, 5.0));
    }
}
