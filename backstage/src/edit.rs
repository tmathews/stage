//! Text being edited: its caret, what's selected, and how it's changed.
//!
//! The selection runs between an anchor, where it began, and the caret,
//! where it ends, so it can grow either way from where the user started.
//! With the two at one place nothing is selected. Positions are byte
//! indexes on character boundaries.

/// A line of text being edited.
#[derive(Clone, Debug, PartialEq)]
pub struct TextEdit {
    pub text: String,
    /// The byte the caret sits before.
    pub caret: usize,
    /// Where the selection began.
    pub anchor: usize,
    /// How far the text is scrolled left, in app pixels, to keep the caret
    /// inside a field narrower than the text.
    pub scroll: f32,
}

impl TextEdit {
    /// `text`, all of it selected, so typing replaces it.
    pub fn new(text: String) -> TextEdit {
        TextEdit {
            caret: text.len(),
            anchor: 0,
            text,
            scroll: 0.0,
        }
    }

    /// The selection's start and end, when something is selected.
    pub fn selection(&self) -> Option<(usize, usize)> {
        (self.anchor != self.caret)
            .then(|| (self.anchor.min(self.caret), self.anchor.max(self.caret)))
    }

    pub fn selected(&self) -> &str {
        self.selection().map_or("", |(a, b)| &self.text[a..b])
    }

    pub fn select_all(&mut self) {
        self.anchor = 0;
        self.caret = self.text.len();
    }

    /// Put the caret at `at`, carrying the selection with it when
    /// `extend`, or leaving nothing selected.
    pub fn place(&mut self, at: usize, extend: bool) {
        self.caret = at.min(self.text.len());
        if !extend {
            self.anchor = self.caret;
        }
    }

    /// Remove what's selected; true if anything was.
    fn delete_selection(&mut self) -> bool {
        let Some((a, b)) = self.selection() else {
            return false;
        };
        self.text.replace_range(a..b, "");
        self.caret = a;
        self.anchor = a;
        true
    }

    /// Type or paste `s` in place of the selection, or at the caret. A
    /// field is one line, so line breaks become spaces.
    pub fn insert(&mut self, s: &str) {
        self.delete_selection();
        let s: String = s
            .chars()
            .map(|c| {
                if c == '\n' || c == '\r' || c == '\t' {
                    ' '
                } else {
                    c
                }
            })
            .filter(|c| !c.is_control())
            .collect();
        self.text.insert_str(self.caret, &s);
        self.caret += s.len();
        self.anchor = self.caret;
    }

    /// Backspace: the selection, or the character before the caret.
    pub fn backspace(&mut self) {
        if !self.delete_selection() {
            if let Some(c) = self.text[..self.caret].chars().next_back() {
                self.caret -= c.len_utf8();
                self.text.remove(self.caret);
                self.anchor = self.caret;
            }
        }
    }

    /// Delete: the selection, or the character after the caret.
    pub fn delete(&mut self) {
        if !self.delete_selection() && self.caret < self.text.len() {
            self.text.remove(self.caret);
        }
    }

    /// One character left. Without `extend`, a selection collapses to its
    /// start instead.
    pub fn left(&mut self, extend: bool) {
        match self.selection() {
            Some((a, _)) if !extend => self.place(a, false),
            _ => {
                let at = self.text[..self.caret]
                    .chars()
                    .next_back()
                    .map_or(self.caret, |c| self.caret - c.len_utf8());
                self.place(at, extend);
            }
        }
    }

    /// One character right, as [`TextEdit::left`] does.
    pub fn right(&mut self, extend: bool) {
        match self.selection() {
            Some((_, b)) if !extend => self.place(b, false),
            _ => {
                let at = self.text[self.caret..]
                    .chars()
                    .next()
                    .map_or(self.caret, |c| self.caret + c.len_utf8());
                self.place(at, extend);
            }
        }
    }

    /// Scroll so a caret `caret_x` along a text `width` wide stays inside a
    /// field `view` wide, and no further than the text runs.
    pub fn keep_caret_shown(&mut self, caret_x: f32, width: f32, view: f32) {
        if caret_x - self.scroll > view {
            self.scroll = caret_x - view;
        }
        if caret_x < self.scroll {
            self.scroll = caret_x;
        }
        self.scroll = self.scroll.clamp(0.0, (width - view).max(0.0));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn typing_replaces_the_selection() {
        let mut e = TextEdit::new("hello".into());
        assert_eq!(e.selected(), "hello");
        e.insert("hey");
        assert_eq!((e.text.as_str(), e.caret, e.selection()), ("hey", 3, None));
        e.left(false);
        e.left(true);
        assert_eq!(e.selected(), "e");
        e.insert("a\nb");
        assert_eq!(e.text, "ha by");
    }

    #[test]
    fn arrows_extend_or_collapse_a_selection() {
        let mut e = TextEdit::new("abcdef".into());
        e.place(2, false);
        e.right(true);
        e.right(true);
        assert_eq!(e.selected(), "cd");
        e.left(false);
        assert_eq!((e.caret, e.selection()), (2, None));
        e.place(6, true);
        e.backspace();
        assert_eq!(e.text, "ab");
        e.delete();
        assert_eq!(e.text, "ab", "nothing after the caret");
    }

    #[test]
    fn wide_characters_move_whole() {
        let mut e = TextEdit::new("aé字".into());
        e.place(e.text.len(), false);
        e.backspace();
        assert_eq!(e.text, "aé");
        e.left(false);
        assert_eq!(e.caret, 1);
    }

    #[test]
    fn scrolling_keeps_the_caret_inside() {
        let mut e = TextEdit::new(String::new());
        e.keep_caret_shown(150.0, 200.0, 100.0);
        assert_eq!(e.scroll, 50.0);
        e.keep_caret_shown(20.0, 200.0, 100.0);
        assert_eq!(e.scroll, 20.0);
        e.keep_caret_shown(20.0, 60.0, 100.0);
        assert_eq!(e.scroll, 0.0, "a short text doesn't scroll");
    }
}
