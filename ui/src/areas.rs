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
//! its neighbour from a menu on its header, so the layout is theirs.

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
