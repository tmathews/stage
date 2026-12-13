//! The window tiled into areas, split by borders the user can drag.
//!
//! An editor shows several things at once: a viewport, its properties, a
//! log. Rather than float as windows that overlap and hide each other, they
//! tile the window. Each split divides its box between two parts, side by
//! side or one above the other, and dragging the gap between them moves the
//! split. The game keeps the tree, so the layout lasts as long as it likes,
//! such as saved with its settings.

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
    Area,
    Split {
        split: Split,
        /// The first part's share of the box, 0 to 1.
        ratio: f32,
        first: Box<Areas>,
        second: Box<Areas>,
    },
}

impl Areas {
    /// An area.
    pub fn area() -> Areas {
        Areas::Area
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
            Areas::Area => 1,
            Areas::Split { first, second, .. } => first.count() + second.count(),
        }
    }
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

    #[test]
    fn a_split_shares_its_box_less_the_gap() {
        let r = Rect::new(0.0, 0.0, 102.0, 50.0);
        let (a, border, b) = divide(Split::Across, 0.5, r, 2.0);
        assert_eq!((a.w, border.x, b.x, b.w), (50.0, 50.0, 52.0, 50.0));
        let (a, _, b) = divide(Split::Down, 0.25, Rect::new(0.0, 0.0, 10.0, 42.0), 2.0);
        assert_eq!((a.h, b.y, b.h), (10.0, 12.0, 30.0));
    }
}
