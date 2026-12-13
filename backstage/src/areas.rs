//! The window tiled into areas, split by borders the user can drag.
//!
//! An editor shows several things at once: a viewport, its properties, a
//! log. Rather than float as windows that overlap and hide each other, they
//! tile the window. Each split divides its box between two parts, side by
//! side or one above the other, and dragging the gap between them moves the
//! split. The game keeps the tree, so the layout lasts as long as it likes,
//! such as saved with its settings.
//!
//! Each area shows one of the game's kinds of editor, by its own number.
//! The user changes what an area shows, splits it in two, or closes it into
//! its neighbour from a menu on its header, and drags an area by its header
//! to swap it with another or dock it beside one, so the layout is theirs.

use crate::Rect;

/// Which way a split divides its box.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Split {
    /// Side by side, the border running down between them.
    Across,
    /// One above the other, the border running across between them.
    Down,
}

/// A tree of areas. Its areas are numbered in order, first parts before
/// second, which is left to right and top to bottom.
#[derive(Clone, Debug, PartialEq)]
pub enum Areas {
    /// An area showing the game's editor of this kind.
    Area(usize),
    Split {
        split: Split,
        /// The first part's share of the box, 0 to 1.
        ratio: f32,
        first: Box<Areas>,
        second: Box<Areas>,
    },
}

impl Areas {
    /// An area showing the game's editor `kind`.
    pub fn area(kind: usize) -> Areas {
        Areas::Area(kind)
    }

    /// A box split between `first` and `second`, the first taking `ratio`
    /// of it.
    pub fn split(split: Split, ratio: f32, first: Areas, second: Areas) -> Areas {
        Areas::Split {
            split,
            ratio,
            first: Box::new(first),
            second: Box::new(second),
        }
    }

    /// How many areas the tree holds.
    pub fn count(&self) -> usize {
        match self {
            Areas::Area(_) => 1,
            Areas::Split { first, second, .. } => first.count() + second.count(),
        }
    }

    /// The `n`th area, in order.
    fn nth(&mut self, n: usize) -> Option<&mut Areas> {
        match self {
            Areas::Area(_) => (n == 0).then_some(self),
            Areas::Split { first, second, .. } => {
                let before = first.count();
                if n < before {
                    first.nth(n)
                } else {
                    second.nth(n - before)
                }
            }
        }
    }

    /// Show editor `kind` in the `n`th area.
    pub fn set_kind(&mut self, n: usize, kind: usize) {
        if let Some(Areas::Area(k)) = self.nth(n) {
            *k = kind;
        }
    }

    /// Split the `n`th area in two, both halves showing what it showed.
    pub fn split_area(&mut self, n: usize, split: Split) {
        if let Some(node) = self.nth(n) {
            let Areas::Area(kind) = *node else {
                return;
            };
            *node = Areas::split(split, 0.5, Areas::Area(kind), Areas::Area(kind));
        }
    }

    /// Close the `n`th area, its neighbour taking its space. The last area
    /// stays.
    pub fn close_area(&mut self, n: usize) {
        let Areas::Split { first, second, .. } = self else {
            return;
        };
        let before = first.count();
        let (keep, inner, m) = if n < before {
            (&mut **second, &mut **first, n)
        } else {
            (&mut **first, &mut **second, n - before)
        };
        match inner {
            Areas::Area(_) => {
                let kept = std::mem::replace(keep, Areas::Area(0));
                *self = kept;
            }
            split => split.close_area(m),
        }
    }

    /// What the `n`th area shows.
    pub fn kind(&mut self, n: usize) -> Option<usize> {
        match self.nth(n) {
            Some(Areas::Area(k)) => Some(*k),
            _ => None,
        }
    }

    /// Each area's place in `r`, with `gap` between: as the frame lays
    /// them out, without the borders that move them.
    pub fn layout(&self, r: Rect, gap: f32) -> Vec<Placed> {
        let mut out = Vec::with_capacity(self.count());
        self.lay(r, gap, &mut out);
        out
    }

    fn lay(&self, r: Rect, gap: f32, out: &mut Vec<Placed>) {
        match self {
            Areas::Area(kind) => out.push(Placed {
                index: out.len(),
                kind: *kind,
                r,
            }),
            Areas::Split {
                split,
                ratio,
                first,
                second,
            } => {
                let (a, _, b) = divide(*split, *ratio, r, gap);
                first.lay(a, gap, out);
                second.lay(b, gap, out);
            }
        }
    }

    /// Move the `from`th area where it's dropped. The space it leaves goes
    /// to its neighbour, as when it's closed.
    pub fn move_area(&mut self, from: usize, to: Drop) {
        let Some(kind) = self.kind(from) else {
            return;
        };
        match to {
            Drop::Swap(other) => {
                if let Some(theirs) = self.kind(other).filter(|_| other != from) {
                    self.set_kind(from, theirs);
                    self.set_kind(other, kind);
                }
            }
            Drop::Beside(other, side) => {
                if other == from || other >= self.count() || self.count() < 2 {
                    return;
                }
                self.close_area(from);
                // Closing renumbers the areas after it.
                let other = if other > from { other - 1 } else { other };
                if let Some(node) = self.nth(other) {
                    let old = std::mem::replace(node, Areas::Area(0));
                    *node = docked(old, kind, side, 0.5);
                }
            }
            Drop::Edge(side) => {
                if self.count() < 2 {
                    return;
                }
                self.close_area(from);
                let rest = std::mem::replace(self, Areas::Area(0));
                *self = docked(rest, kind, side, EDGE_SHARE);
            }
        }
    }

    /// The tree as text, for saving: `area 2` is an area showing editor 2,
    /// and `across 0.7 (...) (...)` or `down 0.5 (...) (...)` a split.
    pub fn to_text(&self) -> String {
        match self {
            Areas::Area(kind) => format!("area {kind}"),
            Areas::Split {
                split,
                ratio,
                first,
                second,
            } => {
                let way = match split {
                    Split::Across => "across",
                    Split::Down => "down",
                };
                format!(
                    "{way} {ratio:.4} ({}) ({})",
                    first.to_text(),
                    second.to_text()
                )
            }
        }
    }

    /// A tree from [`Areas::to_text`].
    pub fn parse(text: &str) -> Result<Areas, String> {
        let mut words = text
            .replace('(', " ( ")
            .replace(')', " ) ")
            .split_whitespace()
            .map(str::to_string)
            .collect::<Vec<_>>()
            .into_iter()
            .peekable();
        let tree = parse_node(&mut words)?;
        match words.next() {
            None => Ok(tree),
            Some(w) => Err(format!("unexpected {w:?} after the layout")),
        }
    }
}

/// `old` split to make room for an area showing `kind` on its `side`,
/// the new area taking `share` of it.
fn docked(old: Areas, kind: usize, side: Side, share: f32) -> Areas {
    let new = Areas::Area(kind);
    match side {
        Side::Left => Areas::split(Split::Across, share, new, old),
        Side::Right => Areas::split(Split::Across, 1.0 - share, old, new),
        Side::Top => Areas::split(Split::Down, share, new, old),
        Side::Bottom => Areas::split(Split::Down, 1.0 - share, old, new),
    }
}

fn parse_node(
    words: &mut std::iter::Peekable<std::vec::IntoIter<String>>,
) -> Result<Areas, String> {
    let word = words.next().ok_or("the layout ends early")?;
    let part = |words: &mut std::iter::Peekable<std::vec::IntoIter<String>>| {
        if words.next().as_deref() != Some("(") {
            return Err("a split's parts go in brackets".to_string());
        }
        let node = parse_node(words)?;
        if words.next().as_deref() != Some(")") {
            return Err("a bracket isn't closed".to_string());
        }
        Ok(node)
    };
    match word.as_str() {
        "area" => {
            let kind = words.next().ok_or("an area needs its kind")?;
            kind.parse()
                .map(Areas::Area)
                .map_err(|_| format!("{kind:?} isn't a kind"))
        }
        "across" | "down" => {
            let split = if word == "across" {
                Split::Across
            } else {
                Split::Down
            };
            let ratio = words.next().ok_or("a split needs its ratio")?;
            let ratio: f32 = ratio
                .parse()
                .map_err(|_| format!("{ratio:?} isn't a ratio"))?;
            let first = part(words)?;
            let second = part(words)?;
            Ok(Areas::split(split, ratio.clamp(0.05, 0.95), first, second))
        }
        w => Err(format!("{w:?} isn't an area or a split")),
    }
}

/// A side of an area, or of the window.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Side {
    Left,
    Right,
    Top,
    Bottom,
}

/// Where a dragged area is dropped.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Drop {
    /// On another area's middle: the two change places.
    Swap(usize),
    /// Near one of another area's sides: it takes that half of the area.
    Beside(usize, Side),
    /// Near the window's side: it runs the whole length of that side.
    Edge(Side),
}

/// How much of the window an area docked along its edge takes.
const EDGE_SHARE: f32 = 0.3;

/// Where an area is this frame: its number in the layout, the editor it
/// shows, and its box.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Placed {
    pub index: usize,
    pub kind: usize,
    pub r: Rect,
}

/// A split's two parts in `r` with `gap` between, and the gap itself.
pub(crate) fn divide(split: Split, ratio: f32, r: Rect, gap: f32) -> (Rect, Rect, Rect) {
    match split {
        Split::Across => {
            let w = ((r.w - gap) * ratio).round();
            let a = Rect::new(r.x, r.y, w, r.h);
            let border = Rect::new(r.x + w, r.y, gap, r.h);
            let b = Rect::new(border.right(), r.y, r.right() - border.right(), r.h);
            (a, border, b)
        }
        Split::Down => {
            let h = ((r.h - gap) * ratio).round();
            let a = Rect::new(r.x, r.y, r.w, h);
            let border = Rect::new(r.x, r.y + h, r.w, gap);
            let b = Rect::new(r.x, border.bottom(), r.w, r.bottom() - border.bottom());
            (a, border, b)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn three() -> Areas {
        Areas::split(
            Split::Across,
            0.7,
            Areas::split(Split::Down, 0.75, Areas::area(0), Areas::area(1)),
            Areas::area(2),
        )
    }

    #[test]
    fn a_layout_saves_and_loads() {
        let t = three();
        let text = t.to_text();
        assert_eq!(
            text,
            "across 0.7000 (down 0.7500 (area 0) (area 1)) (area 2)"
        );
        assert_eq!(Areas::parse(&text), Ok(t));
        assert!(Areas::parse("across 0.5 (area 0)").is_err());
        assert!(Areas::parse("area x").is_err());
    }

    #[test]
    fn a_dragged_area_swaps_or_docks() {
        // Viewport (0) over the log (1), beside properties (2).
        let mut t = three();
        t.move_area(1, Drop::Swap(2));
        assert_eq!(
            t.to_text(),
            "across 0.7000 (down 0.7500 (area 0) (area 2)) (area 1)"
        );
        // The properties dock to the viewport's left, leaving the right
        // side's space to the column they were beside.
        let mut t = three();
        t.move_area(2, Drop::Beside(0, Side::Left));
        assert_eq!(
            t.to_text(),
            "down 0.7500 (across 0.5000 (area 2) (area 0)) (area 1)"
        );
        // Docked along the window's bottom, under everything else.
        let mut t = three();
        t.move_area(0, Drop::Edge(Side::Bottom));
        assert_eq!(
            t.to_text(),
            "down 0.7000 (across 0.7000 (area 1) (area 2)) (area 0)"
        );
        // Onto itself, or with nowhere to go, nothing moves.
        let mut t = three();
        t.move_area(1, Drop::Beside(1, Side::Top));
        t.move_area(1, Drop::Swap(1));
        assert_eq!(t, three());
        let mut one = Areas::area(4);
        one.move_area(0, Drop::Edge(Side::Left));
        assert_eq!(one, Areas::area(4));
    }

    #[test]
    fn layout_numbers_areas_in_order() {
        let boxes = three().layout(Rect::new(0.0, 0.0, 102.0, 42.0), 2.0);
        let kinds: Vec<_> = boxes.iter().map(|p| (p.index, p.kind)).collect();
        assert_eq!(kinds, vec![(0, 0), (1, 1), (2, 2)]);
        assert_eq!(boxes[2].r.x, 72.0);
    }

    #[test]
    fn areas_split_and_close() {
        let mut t = three();
        t.split_area(2, Split::Down);
        assert_eq!(t.count(), 4);
        t.set_kind(3, 0);
        // Closing the log gives its space to the viewport above it.
        t.close_area(1);
        assert_eq!(
            t.to_text(),
            "across 0.7000 (area 0) (down 0.5000 (area 2) (area 0))"
        );
        t.close_area(0);
        t.close_area(0);
        assert_eq!(t, Areas::area(0));
        t.close_area(0);
        assert_eq!(t.count(), 1, "the last area stays");
    }

    #[test]
    fn a_split_shares_its_box_less_the_gap() {
        let r = Rect::new(0.0, 0.0, 102.0, 50.0);
        let (a, border, b) = divide(Split::Across, 0.5, r, 2.0);
        assert_eq!((a.w, border.x, b.x, b.w), (50.0, 50.0, 52.0, 50.0));
        let (a, _, b) = divide(Split::Down, 0.25, Rect::new(0.0, 0.0, 10.0, 42.0), 2.0);
        assert_eq!((a.h, b.y, b.h), (10.0, 12.0, 30.0));
    }
}
