//! A painter's toolbar, lists and trees: the widgets an editor shows its
//! tools and its things with.

use std::hash::Hash;
use std::time::Duration;

use stage::{Align, Corners, Icon};

use super::{Frame, Id, Typed};
use crate::paint::Rect;
use crate::widgets;
use crate::Color;

/// How long the pointer rests on a tool before its tip shows.
const TIP_DELAY: Duration = Duration::from_millis(500);
/// Two presses on the same row within this long are a double click.
const DOUBLE_CLICK: Duration = Duration::from_millis(400);

/// One tool in a [`Frame::toolbar`].
#[derive(Clone, Copy, Debug)]
pub struct ToolButton<'a> {
    pub icon: Icon,
    /// Shown once the pointer rests on it: the tool's name and its key.
    pub tip: &'a str,
    /// A wider gap before it, starting a new group.
    pub group: bool,
}

/// What a [`Frame::list_box`] offers: the buttons beside it, and whether
/// a double click renames an item.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ListOptions {
    pub add: bool,
    pub remove: bool,
    /// Up and down arrows, to move the chosen item.
    pub order: bool,
    pub rename: bool,
}

/// What a [`Frame::list_box`] was asked this frame.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ListEvent {
    /// An item was clicked.
    Chose(usize),
    Add,
    Remove,
    /// Move the chosen item up the list, or down.
    Up,
    Down,
    /// An item was double-clicked, typed into and confirmed.
    Renamed(usize, String),
    /// One of an item's toggles was clicked: the item, then which toggle.
    Toggled(usize, usize),
}

/// A row of a [`Frame::tree_row`].
#[derive(Clone, Copy, Debug)]
pub struct TreeRow<'a> {
    pub text: &'a str,
    /// Dimmed after the text, such as a count: not renamed with it.
    pub detail: &'a str,
    pub icon: Option<Icon>,
    /// How many levels in: 0 at the top.
    pub depth: usize,
    /// It has rows under it, so it opens and closes.
    pub parent: bool,
    /// One of the chosen rows.
    pub selected: bool,
    /// The row the editor works on, of those chosen.
    pub active: bool,
    /// A double click types a new name into it.
    pub rename: bool,
}

impl<'a> TreeRow<'a> {
    /// A plain row at `depth`.
    pub fn new(text: &'a str, depth: usize) -> TreeRow<'a> {
        TreeRow {
            text,
            detail: "",
            icon: None,
            depth,
            parent: false,
            selected: false,
            active: false,
            rename: false,
        }
    }
}

/// What the pointer did to a tree row this frame.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct TreeResponse {
    /// Clicked, but not on its arrow or its toggles.
    pub clicked: bool,
    pub double_clicked: bool,
    /// Shift or Ctrl were held as it was clicked: add to the choice.
    pub shift: bool,
    pub ctrl: bool,
    /// Its rows show: draw them next.
    pub open: bool,
    /// Which of its toggles was clicked.
    pub toggled: Option<usize>,
    /// A new name, typed after a double click and confirmed.
    pub renamed: Option<String>,
}

/// A list's height in rows and the first row it shows, kept by the UI.
#[derive(Clone, Copy, Debug)]
pub(super) struct ListView {
    pub rows: usize,
    pub first: usize,
    /// Rows when a drag of the grip began.
    pub drag_rows: usize,
}

impl<'a, A> Frame<'a, A> {
    /// The boxes of a toolbar's buttons with its top-left corner at `at`,
    /// and the box round them all.
    fn toolbar_layout(&self, at: (f32, f32), tools: &[ToolButton]) -> (Vec<Rect>, Rect) {
        let m = self.p.theme.metrics;
        let side = (m.row * 1.35).round();
        let mut y = at.1;
        let mut out = Vec::with_capacity(tools.len());
        for (i, tool) in tools.iter().enumerate() {
            if tool.group && i > 0 {
                y += (m.gap * 1.5).round();
            }
            out.push(Rect::new(at.0, y, side, side));
            y += side;
        }
        let all = Rect::new(at.0, at.1, side, y - at.1);
        (out, all)
    }

    /// Where a [`Frame::toolbar`] with its top-left corner at `at` lies,
    /// so what's beneath can keep the pointer out of it.
    pub fn toolbar_rect(&self, at: (f32, f32), tools: &[ToolButton]) -> Rect {
        self.toolbar_layout(at, tools).1
    }

    /// A column of tools with its top-left corner at `at`, over whatever is
    /// drawn there, as a painting program has: one is chosen, and a press
    /// chooses another. True when it changes. Tools in a group are joined,
    /// only the group's outer corners round. The pointer resting on a tool
    /// shows its tip.
    pub fn toolbar(&mut self, at: (f32, f32), chosen: &mut usize, tools: &[ToolButton]) -> bool {
        let m = self.p.theme.metrics;
        let (boxes, _) = self.toolbar_layout(at, tools);
        // Each group's extent, for its shadow and its corners.
        let starts: Vec<usize> = (0..tools.len())
            .filter(|&i| i == 0 || tools[i].group)
            .collect();
        for (g, &first) in starts.iter().enumerate() {
            let last = starts.get(g + 1).map_or(tools.len(), |&n| n) - 1;
            let (a, b) = (boxes[first], boxes[last]);
            self.p.draw(stage::Draw::Shadow {
                x: a.x,
                y: a.y + 1.0,
                w: a.w,
                h: b.bottom() - a.y,
                blur: 4.0,
                color: 0x000000,
                alpha: 0.2,
            });
        }
        let mut changed = false;
        let mut resting = None;
        for (i, tool) in tools.iter().enumerate() {
            let b = boxes[i];
            let first = i == 0 || tool.group;
            let last = i + 1 == tools.len() || tools[i + 1].group;
            let corners = match (first, last) {
                (true, true) => Corners::ALL,
                (true, false) => Corners::TOP,
                (false, true) => Corners::BOTTOM,
                (false, false) => Corners::NONE,
            };
            let id = self.id_of(("tool", i));
            let resp = self.interact(id, b);
            if resp.pressed && *chosen != i {
                *chosen = i;
                changed = true;
            }
            if resp.hover && !resp.held {
                resting = Some((id, i, b));
            }
            let on = *chosen == i;
            let t = self.p.theme.toggle;
            let fill = if on {
                t.fill_active
            } else if resp.hover {
                t.fill_hover
            } else {
                t.fill
            };
            // Flat, as a painting program's tools are.
            self.p
                .shaded(b, fill, fill, Some(t.outline), m.radius, corners);
            let icon_side = (b.w * 0.62).round();
            let ir = Rect::new(
                b.x + (b.w - icon_side) * 0.5,
                b.y + (b.h - icon_side) * 0.5,
                icon_side,
                icon_side,
            );
            let color = if on { t.text_active } else { t.text };
            self.p.icon(ir, tool.icon, color);
        }
        let now = stage::clock::now();
        match resting {
            Some((id, i, b)) => {
                let since = match self.ui.tip {
                    Some((tip, since)) if tip == id => since,
                    _ => now,
                };
                self.ui.tip = Some((id, since));
                if now.saturating_sub(since) >= TIP_DELAY && !tools[i].tip.is_empty() {
                    self.tip(b, tools[i].tip);
                }
            }
            None => {
                if self.ui.tip.is_some_and(|(tip, _)| {
                    tools
                        .iter()
                        .enumerate()
                        .any(|(i, _)| self.id_of(("tool", i)) == tip)
                }) {
                    self.ui.tip = None;
                }
            }
        }
        changed
    }

    /// A tip beside `b`, over everything.
    fn tip(&mut self, b: Rect, text: &str) {
        let m = self.p.theme.metrics;
        let w = self.p.text_width(text) + m.pad * 2.0;
        let r = Rect::new(b.right() + m.gap * 2.0, b.y + (b.h - m.row) * 0.5, w, m.row);
        self.p.set_on_top(true);
        widgets::menu_box(&mut self.p, r);
        let color = self.p.theme.text;
        let t = Rect::new(r.x + m.pad, r.y, r.w - m.pad, r.h);
        self.p.text(t, text, color, Align::Left);
        self.p.set_on_top(false);
    }

    /// A list of `items` in a sunken box across the whole width, the
    /// `chosen` one lit, with the buttons `opts` asks for beside it. When
    /// it allows, a double click on an item types a new name into it. A grip along the box's bottom drags
    /// it taller or shorter, and the wheel scrolls it when it holds more
    /// than it shows. Gives what was asked, on the frame it was.
    pub fn list_box(
        &mut self,
        name: &str,
        items: &[&str],
        chosen: usize,
        opts: ListOptions,
    ) -> Option<ListEvent> {
        self.list_box_toggles(name, items, &[], chosen, opts)
    }

    /// [`Frame::list_box`] with icon toggles at each item's right end, such
    /// as whether it shows: `toggles[n]` are item `n`'s icons and whether
    /// each is on. A click on one gives [`ListEvent::Toggled`], for the
    /// caller to flip.
    pub fn list_box_toggles(
        &mut self,
        name: &str,
        items: &[&str],
        toggles: &[Vec<(Icon, bool)>],
        chosen: usize,
        opts: ListOptions,
    ) -> Option<ListEvent> {
        let buttons = opts;
        let m = self.p.theme.metrics;
        let id = self.id_of(("list", name));
        let mut view = self.ui.lists.get(&id).copied().unwrap_or(ListView {
            rows: items.len().clamp(3, 6),
            first: 0,
            drag_rows: 0,
        });
        let row = m.row;
        let grip_h = m.gap * 2.5;
        let box_h = view.rows as f32 * row + m.gap * 2.0 + grip_h;
        let r = self.next_row(box_h);
        let side = if buttons.add || buttons.remove || buttons.order {
            row + m.gap
        } else {
            0.0
        };
        let list = Rect::new(r.x, r.y, r.w - side, r.h);
        let tf = self.p.theme.text_field;
        self.p.shaded(
            list,
            tf.fill,
            tf.fill,
            Some(tf.outline),
            m.radius,
            Corners::ALL,
        );

        // The wheel scrolls it, a row a notch.
        let over =
            list.contains(self.input.x, self.input.y) && !self.covered() && self.pointer_shown();
        if over {
            self.over = true;
            if self.ui.active.is_none() && self.input.scroll != 0.0 {
                let step = self.input.scroll.signum() as isize;
                view.first = (view.first as isize + step).max(0) as usize;
            }
        }
        view.first = view.first.min(items.len().saturating_sub(view.rows));

        let mut event = None;
        let inner = Rect::new(
            list.x + m.gap,
            list.y + m.gap,
            list.w - m.gap * 2.0,
            view.rows as f32 * row,
        );
        self.p.push_clip(inner);
        for (n, &text) in items.iter().enumerate().skip(view.first).take(view.rows) {
            let ir = Rect::new(
                inner.x,
                inner.y + (n - view.first) as f32 * row,
                inner.w,
                row,
            );
            let item_id = id.child(("item", n));
            // The item's toggles, right to left, before the row takes the
            // press.
            let full = ir;
            let mark = self.p.mark();
            let mut right = ir.right();
            let mine = toggles.get(n).map_or(&[][..], |t| &t[..]);
            for (k, &(icon, on)) in mine.iter().enumerate().rev() {
                let b = Rect::new(right - row, ir.y, row, row);
                right -= row;
                let resp = self.interact(item_id.child(("toggle", k)), b);
                if resp.clicked {
                    event = Some(ListEvent::Toggled(n, k));
                }
                widgets::icon_toggle(&mut self.p, b, icon, on, Self::state(resp));
            }
            let ir = Rect::new(ir.x, ir.y, right - ir.x, ir.h);
            if self.editing(item_id) {
                if let Typed::Done(s) = self.type_into(item_id, ir, Corners::ALL) {
                    if s != text {
                        event = Some(ListEvent::Renamed(n, s));
                    }
                }
                continue;
            }
            let resp = self.interact(item_id, ir);
            if resp.pressed {
                if self.double_click(item_id) && opts.rename {
                    self.start_edit(item_id, text.to_string());
                } else {
                    event = Some(ListEvent::Chose(n));
                }
            }
            // The row's light goes under its toggles too.
            let accent = self.p.theme.accent;
            let lit = if n == chosen {
                Some(accent)
            } else if resp.hover {
                Some(Color::WHITE.with_alpha(0.06))
            } else {
                None
            };
            if let Some(c) = lit {
                let radius = m.radius;
                self.p
                    .insert_at(mark, |p| p.fill(full, c, radius, Corners::ALL));
            }
            let color = if n == chosen {
                Color::WHITE
            } else {
                self.p.theme.text
            };
            let t = Rect::new(ir.x + m.pad, ir.y, ir.w - m.pad, ir.h);
            self.p.text(t, text, color, Align::Left);
        }
        self.p.pop_clip();

        // The grip: dots along the bottom, dragged to show more rows.
        let grip = Rect::new(list.x, list.bottom() - grip_h, list.w, grip_h);
        let grip_id = id.child("grip");
        let resp = self.interact(grip_id, grip);
        if resp.pressed {
            view.drag_rows = view.rows;
            self.ui.drag.y = self.input.y;
        }
        if resp.held {
            let dy = self.input.y - self.ui.drag.y;
            view.rows = (view.drag_rows as f32 + (dy / row).round()).clamp(1.0, 64.0) as usize;
        }
        if resp.hover || resp.held {
            self.cursor = stage::Cursor::NsResize;
        }
        let dim = self
            .p
            .theme
            .text_dim
            .with_alpha(if resp.hover || resp.held { 0.9 } else { 0.5 });
        let cx = grip.x + grip.w * 0.5;
        for i in 0..4 {
            let d = Rect::new(
                cx - 7.0 + i as f32 * 4.0,
                grip.y + grip.h * 0.5 - 1.0,
                2.0,
                2.0,
            );
            self.p.fill(d, dim, 1.0, Corners::ALL);
        }
        self.ui.lists.insert(id, view);

        // The buttons beside it, joined in pairs.
        let x = list.right() + m.gap;
        let mut y = r.y;
        let mut pair = |f: &mut Self, marks: [(bool, Mark, ListEvent); 2]| {
            let shown: Vec<_> = marks.into_iter().filter(|(on, _, _)| *on).collect();
            for (k, (_, mark, ev)) in shown.iter().enumerate() {
                let b = Rect::new(x, y, row, row);
                y += row;
                let bid = id.child(("button", *mark as u8));
                let resp = f.interact(bid, b);
                let corners = match (shown.len(), k) {
                    (1, _) => Corners::ALL,
                    (_, 0) => Corners::TOP,
                    _ => Corners::BOTTOM,
                };
                widgets::button(&mut f.p, b, corners, "", Self::state(resp));
                let color = f.p.theme.button.text;
                draw_mark(f, b, *mark, color);
                if resp.clicked {
                    event = Some(ev.clone());
                }
            }
            if !shown.is_empty() {
                y += m.gap * 2.0;
            }
        };
        pair(
            self,
            [
                (buttons.add, Mark::Plus, ListEvent::Add),
                (buttons.remove, Mark::Minus, ListEvent::Remove),
            ],
        );
        pair(
            self,
            [
                (buttons.order, Mark::Up, ListEvent::Up),
                (buttons.order, Mark::Down, ListEvent::Down),
            ],
        );
        event
    }

    /// One row of a tree, across the whole width: an arrow to open it when
    /// it has rows under it, its icon and text, indented by its depth,
    /// and `toggles` at its right end, such as whether it shows. Rows
    /// start open; the UI keeps which are closed, by `id`.
    pub fn tree_row(
        &mut self,
        id: impl Hash,
        row: TreeRow,
        toggles: &mut [(Icon, &mut bool)],
    ) -> TreeResponse {
        let m = self.p.theme.metrics;
        let h = m.row;
        let r = {
            let reg = self.region();
            let r = Rect::new(reg.r.x, reg.y, reg.r.w, h);
            reg.y += h;
            r
        };
        let id = self.id_of(("tree", id));
        let indent = (h * 0.9).round();
        let mut out = TreeResponse {
            open: !self.ui.closed.contains(&id),
            ..TreeResponse::default()
        };
        let accent = self.p.theme.accent;
        if row.active {
            self.p.shaded(
                r,
                accent.with_alpha(0.55),
                accent.with_alpha(0.55),
                Some(accent.shade(30)),
                m.radius,
                Corners::ALL,
            );
        } else if row.selected {
            self.p
                .fill(r, accent.with_alpha(0.3), m.radius, Corners::ALL);
        }
        // Guides down from each level above.
        let guide = self.p.theme.text_dim.with_alpha(0.25);
        for d in 0..row.depth {
            let x = r.x + d as f32 * indent + indent * 0.5;
            self.p.fill(
                Rect::new(x.round(), r.y, 1.0, r.h),
                guide,
                0.0,
                Corners::NONE,
            );
        }
        let arrow = Rect::new(r.x + row.depth as f32 * indent, r.y, indent, h);
        if row.parent {
            let aid = id.child("arrow");
            let resp = self.interact(aid, arrow);
            if resp.pressed {
                out.open = !out.open;
                if out.open {
                    self.ui.closed.remove(&id);
                } else {
                    self.ui.closed.insert(id);
                }
            }
            let color = if resp.hover {
                self.p.theme.text
            } else {
                self.p.theme.text_dim
            };
            let (cx, cy) = (arrow.x + indent * 0.5, arrow.y + h * 0.5);
            self.p.chevron(cx, cy, h * 0.36, !out.open, color);
        }
        let mut x = arrow.right();
        // The toggles, right to left.
        let mut right = r.right();
        for (k, (icon, on)) in toggles.iter_mut().enumerate().rev() {
            let b = Rect::new(right - h, r.y, h, h);
            right -= h;
            let tid = id.child(("toggle", k));
            let resp = self.interact(tid, b);
            if resp.clicked {
                **on = !**on;
                out.toggled = Some(k);
            }
            widgets::icon_toggle(&mut self.p, b, *icon, **on, Self::state(resp));
        }
        if let Some(icon) = row.icon {
            let s = (h * 0.75).round();
            self.p.icon(
                Rect::new(x, r.y + (h - s) * 0.5, s, s),
                icon,
                self.p.theme.text,
            );
            x += s + m.gap;
        }
        let text_r = Rect::new(x, r.y, (right - x).max(0.0), h);
        let row_id = id.child("row");
        if self.editing(row_id) {
            if let Typed::Done(s) = self.type_into(row_id, text_r, Corners::ALL) {
                if s != row.text {
                    out.renamed = Some(s);
                }
            }
            return out;
        }
        let body = Rect::new(arrow.right(), r.y, (right - arrow.right()).max(0.0), h);
        let resp = self.interact(row_id, body);
        if resp.pressed {
            out.clicked = true;
            out.shift = self.input.shift;
            out.ctrl = self.input.ctrl;
            if self.double_click(row_id) {
                out.double_clicked = true;
                if row.rename {
                    self.start_edit(row_id, row.text.to_string());
                }
            }
        }
        if resp.hover && !row.selected && !row.active {
            self.p
                .fill(r, Color::WHITE.with_alpha(0.05), m.radius, Corners::ALL);
        }
        let color = if row.active {
            Color::WHITE
        } else {
            self.p.theme.text
        };
        self.p.text(text_r, row.text, color, Align::Left);
        if !row.detail.is_empty() {
            let w = self.p.text_width(row.text) + m.pad;
            let d = Rect::new(text_r.x + w, r.y, (text_r.w - w).max(0.0), h);
            let dim = self.p.theme.text_dim;
            self.p.text(d, row.detail, dim, Align::Left);
        }
        out
    }

    /// A gap after a tree, before the widgets under it.
    pub fn end_tree(&mut self) {
        let gap = self.p.theme.metrics.gap;
        self.region().y += gap;
    }

    /// Whether a press on `id` follows another closely: a double click.
    fn double_click(&mut self, id: Id) -> bool {
        let now = stage::clock::now();
        let double = self
            .ui
            .last_press
            .is_some_and(|(last, at)| last == id && now.saturating_sub(at) <= DOUBLE_CLICK);
        self.ui.last_press = if double { None } else { Some((id, now)) };
        double
    }
}

/// A mark drawn on a list's button.
#[derive(Clone, Copy, Debug)]
enum Mark {
    Plus,
    Minus,
    Up,
    Down,
}

fn draw_mark<A>(f: &mut Frame<'_, A>, b: Rect, mark: Mark, color: Color) {
    let (cx, cy) = (b.x + b.w * 0.5, b.y + b.h * 0.5);
    let s = (b.w * 0.18).round();
    let w = 1.4;
    match mark {
        Mark::Plus => {
            f.p.line([cx - s, cy], [cx + s, cy], w, color);
            f.p.line([cx, cy - s], [cx, cy + s], w, color);
        }
        Mark::Minus => f.p.line([cx - s, cy], [cx + s, cy], w, color),
        Mark::Up | Mark::Down => {
            let d = if matches!(mark, Mark::Up) { -1.0 } else { 1.0 };
            let (tip, base) = (cy + d * s * 0.8, cy - d * s * 0.6);
            f.p.line([cx - s, base], [cx, tip], w, color);
            f.p.line([cx, tip], [cx + s, base], w, color);
        }
    }
}
