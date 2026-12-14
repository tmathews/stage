//! The interface's state between frames, and the frame being built.
//!
//! Widgets are called each frame in the order they appear, and each call
//! draws the widget and says what the user did to it. What must outlive a
//! frame (the widget being pressed, a drag's start, text being typed, an
//! open menu, folded panels) is kept in [`Ui`] by each widget's [`Id`].

use std::collections::hash_map::DefaultHasher;
use std::collections::{HashMap, HashSet, VecDeque};
use std::hash::{Hash, Hasher};

use stage::input::{Key, MouseButton};
use stage::{Align, Corners, Cursor, Engine, FontId};

use crate::edit::TextEdit;
use crate::paint::{Painter, Rect};
use crate::widgets::{self, State};
use crate::{Color, Theme};

mod lists;

pub use lists::{ListEvent, ListOptions, ToolButton, TreeResponse, TreeRow};

/// How near the window's side, in app pixels, a dragged area docks along
/// it. The pointer stops at the side, so a thin band is easy to reach and
/// leaves the headers along the top to their areas.
const EDGE_DOCK: f32 = 8.0;

/// How far the pointer moves, in app pixels, before a press on a number
/// becomes a drag rather than a click.
const DRAG_START: f32 = 3.0;

/// A widget's name for its state between frames: its label, within the
/// panels and scopes it's drawn in.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Id(u64);

impl Id {
    const ROOT: Id = Id(0);

    fn child(self, part: impl Hash) -> Id {
        let mut h = DefaultHasher::new();
        self.0.hash(&mut h);
        part.hash(&mut h);
        Id(h.finish())
    }
}

/// How a number is changed and shown.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Num {
    /// Change per app pixel dragged.
    pub speed: f32,
    pub min: f32,
    pub max: f32,
    /// What the arrows add, and what Ctrl snaps a drag to.
    pub step: f32,
    /// Digits after the point.
    pub decimals: usize,
    /// Shown after the value, such as " m" or "°".
    pub unit: &'static str,
}

impl Default for Num {
    fn default() -> Num {
        Num {
            speed: 0.01,
            min: f32::NEG_INFINITY,
            max: f32::INFINITY,
            step: 0.1,
            decimals: 3,
            unit: "",
        }
    }
}

impl Num {
    /// Within `min` and `max`.
    pub fn range(min: f32, max: f32) -> Num {
        Num {
            min,
            max,
            ..Num::default()
        }
    }

    fn show(&self, v: f32) -> String {
        format!("{v:.*}{}", self.decimals, self.unit)
    }

    /// What's typed, as a number: its unit, if given, ignored.
    fn parse(&self, s: &str) -> Option<f32> {
        let s = s.trim();
        let s = s.strip_suffix(self.unit.trim()).unwrap_or(s).trim();
        s.parse::<f32>().ok().filter(|v| v.is_finite())
    }
}

/// The pointer, buttons and keys as the interface reads them this frame.
#[derive(Default)]
struct Input {
    x: f32,
    y: f32,
    down: bool,
    pressed: bool,
    released: bool,
    text: String,
    /// Presses and repeats, in order.
    keys: Vec<Key>,
    shift: bool,
    /// Wheel notches scrolled down.
    scroll: f32,
    /// How far the mouse moved, counting while the pointer's held still.
    motion: (f32, f32),
    /// Text a paste brought this frame.
    pasted: Option<String>,
    right_pressed: bool,
    right_released: bool,
    ctrl: bool,
    /// Two fingers on a touchpad, and a pinch: see [`Canvas`].
    swipe: (f32, f32),
    pinch: f32,
    /// The right or middle button went down, or is held.
    pan_pressed: bool,
    pan_down: bool,
}

impl Input {
    fn read<A>(e: &dyn Engine<A>) -> Input {
        let d = e.devices();
        let m = d.primary();
        Input {
            x: m.x,
            y: m.y,
            down: m.down(MouseButton::Left),
            pressed: m.pressed(MouseButton::Left),
            released: m.released(MouseButton::Left),
            text: d.text.chars().filter(|c| !c.is_control()).collect(),
            keys: d.repeats.clone(),
            shift: d.key_down(Key::LeftShift) || d.key_down(Key::RightShift),
            scroll: m.scroll.1,
            motion: m.motion,
            pasted: d.pasted.clone(),
            right_pressed: m.pressed(MouseButton::Right),
            right_released: m.released(MouseButton::Right),
            ctrl: d.key_down(Key::LeftCtrl) || d.key_down(Key::RightCtrl),
            swipe: m.swipe,
            pinch: m.pinch,
            pan_pressed: m.pressed(MouseButton::Right) || m.pressed(MouseButton::Middle),
            pan_down: m.down(MouseButton::Right) || m.down(MouseButton::Middle),
        }
    }

    fn key(&self, k: Key) -> bool {
        self.keys.contains(&k)
    }
}

/// A drag in progress: where it started, and the value then.
#[derive(Clone, Copy, Default)]
struct Drag {
    y: f32,
    value: f32,
    moved: bool,
    /// How far the mouse has moved sideways since the press, held or not.
    travel: f32,
}

/// How far a scrolling box is scrolled, and how tall its content was when
/// last laid out.
#[derive(Clone, Copy, Default)]
struct Scroll {
    offset: f32,
    content: f32,
}

/// A scrolling box being filled.
struct ScrollFrame {
    id: Id,
    r: Rect,
    /// Where its content starts, scrolled.
    top: f32,
}

/// Text being typed into a field.
struct Edit {
    id: Id,
    ed: TextEdit,
    /// The pointer is held down choosing text.
    choosing: bool,
}

/// What became of an edit this frame.
enum Typed {
    Editing,
    Done(String),
    Cancelled,
}

/// An open popup (a menu's list or a colour picker), where it was last
/// drawn, and the field it opened from.
struct Menu {
    id: Id,
    list: Rect,
    field: Rect,
    /// A picker's colour as hue, saturation and value, kept so a hue
    /// survives the colour going grey or black.
    hsv: [f32; 3],
}

/// The interface's state between frames.
pub struct Ui {
    pub theme: Theme,
    /// The toolkit's own icons, for a game's tabs and toggles too.
    pub icons: crate::Icons,
    font: FontId,
    /// The widget being pressed or dragged, and whether it was drawn this
    /// frame; one that stops being drawn lets go.
    active: Option<Id>,
    active_seen: bool,
    drag: Drag,
    edit: Option<Edit>,
    edit_seen: bool,
    menu: Option<Menu>,
    menu_seen: bool,
    folded: HashSet<Id>,
    /// An area being dragged by its header.
    area_drag: Option<AreaDrag>,
    /// The menu bar's open menus, outermost first; whether the bar was
    /// drawn this frame; each menu's width as last drawn, as its entries
    /// are only known once listed; and the open menus' boxes last frame,
    /// which what's beneath them can't take the pointer through.
    bar_open: Vec<Id>,
    bar_seen: bool,
    menu_widths: HashMap<Id, f32>,
    menu_boxes: Vec<Rect>,
    scrolls: HashMap<Id, Scroll>,
    /// Each list box's height and first row shown.
    lists: HashMap<Id, lists::ListView>,
    /// Tree rows closed, so their rows don't show.
    closed: HashSet<Id>,
    /// The last press, for telling a double click.
    last_press: Option<(Id, std::time::Duration)>,
    /// The tool the pointer rests on, and since when.
    tip: Option<(Id, std::time::Duration)>,
}

impl Ui {
    /// An interface in `theme`, its typeface loaded into `engine`.
    pub fn new<A>(engine: &mut dyn Engine<A>, theme: Theme) -> Result<Ui, String> {
        Ok(Ui {
            theme,
            icons: crate::Icons::load(engine),
            font: crate::font(engine)?,
            active: None,
            active_seen: false,
            drag: Drag::default(),
            edit: None,
            edit_seen: false,
            menu: None,
            menu_seen: false,
            folded: HashSet::new(),
            area_drag: None,
            bar_open: Vec::new(),
            bar_seen: false,
            menu_widths: HashMap::new(),
            menu_boxes: Vec::new(),
            scrolls: HashMap::new(),
            lists: HashMap::new(),
            closed: HashSet::new(),
            last_press: None,
            tip: None,
        })
    }

    /// Start this frame's interface. Draw it through the frame, then
    /// [`Frame::finish`] hands its draws to `engine`.
    pub fn frame<'a, A>(&'a mut self, engine: &'a mut dyn Engine<A>) -> Frame<'a, A> {
        let input = Input::read(engine);
        let p = Painter::new(engine, self.theme, self.font);
        self.active_seen = false;
        self.edit_seen = false;
        self.menu_seen = false;
        self.bar_seen = false;
        Frame {
            ui: self,
            p,
            input,
            regions: Vec::new(),
            ids: vec![Id::ROOT],
            slots: VecDeque::new(),
            panels: Vec::new(),
            over: false,
            in_popup: false,
            scrolling: Vec::new(),
            outlines: Vec::new(),
            bar: None,
            menus: Vec::new(),
            menu_boxes: Vec::new(),
            on_menus: false,
            cursor: Cursor::Default,
            want_lock: false,
        }
    }

    /// Whether text is being typed into a field, so the game can leave
    /// the keyboard to it.
    pub fn typing(&self) -> bool {
        self.edit.is_some()
    }
}

/// An area pressed by its header: which, its title for the tag that
/// follows the pointer, where the press was, and whether it has moved far
/// enough to be a drag.
struct AreaDrag {
    from: usize,
    title: String,
    press: (f32, f32),
    moving: bool,
}

/// A menu being listed: where its box is, how far down its entries have
/// reached, the widest entry so far, and where its box goes in beneath
/// them.
struct OpenMenu {
    id: Id,
    x: f32,
    top: f32,
    y: f32,
    w: f32,
    widest: f32,
    mark: usize,
}

/// A box widgets are laid out down, and how far down they've reached.
struct Region {
    r: Rect,
    y: f32,
}

/// A panel being filled: where its background goes once its height is
/// known.
struct OpenPanel {
    mark: usize,
    top: f32,
    x: f32,
    w: f32,
}

/// What the pointer did this frame to a box the game draws itself.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Hold {
    pub hover: bool,
    /// Pressed there and not yet let go.
    pub held: bool,
    /// How far the mouse moved while held, in app pixels.
    pub motion: (f32, f32),
    /// Wheel notches scrolled down while over it.
    pub scroll: f32,
}

/// What the pointer does to a box the game draws and handles itself, such
/// as a map being painted: [`Frame::canvas`].
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Canvas {
    /// Over the box, with nothing over it, and no other widget held.
    pub hover: bool,
    /// The left button went down over it: the canvas holds the pointer
    /// until the button comes up, wherever it goes.
    pub pressed: bool,
    pub held: bool,
    pub released: bool,
    /// The pointer, in app pixels.
    pub x: f32,
    pub y: f32,
    /// Wheel notches scrolled down while over it. Zero for two fingers on
    /// a touchpad, which come as `swipe`.
    pub scroll: f32,
    /// Two fingers moved on a touchpad over it, in app pixels.
    pub swipe: (f32, f32),
    /// How much a touchpad pinch over it grew, less one: 0.1 a tenth.
    pub pinch: f32,
    /// The right or middle button went down over it, and is held: a pan.
    pub pan_pressed: bool,
    pub pan_down: bool,
    pub shift: bool,
    pub ctrl: bool,
}

/// What the pointer did to a widget this frame.
#[derive(Clone, Copy, Default)]
struct Response {
    hover: bool,
    pressed: bool,
    held: bool,
    released: bool,
    clicked: bool,
}

/// One frame of the interface: widgets laid out in rows down regions.
pub struct Frame<'a, A> {
    ui: &'a mut Ui,
    p: Painter<'a, A>,
    input: Input,
    regions: Vec<Region>,
    ids: Vec<Id>,
    /// Boxes set aside for the next widgets, by [`Frame::row`] and
    /// [`Frame::column`], with the corners each rounds.
    slots: VecDeque<(Rect, Corners)>,
    panels: Vec<OpenPanel>,
    /// Whether the pointer is over the interface.
    over: bool,
    /// Whether widgets are being drawn inside the open popup, where it
    /// doesn't cover them.
    in_popup: bool,
    scrolling: Vec<ScrollFrame>,
    /// Areas' boxes, outlined once everything in them is drawn.
    outlines: Vec<Rect>,
    /// The menu bar being drawn: its box and where its next title goes.
    bar: Option<(Rect, f32)>,
    /// Menus being listed, outermost first; their boxes this frame; and
    /// whether the pointer is on the bar or a menu.
    menus: Vec<OpenMenu>,
    menu_boxes: Vec<Rect>,
    on_menus: bool,
    /// The cursor the pointer's over asks for, and whether a drag wants
    /// the pointer held still.
    cursor: Cursor,
    want_lock: bool,
}

impl<'a, A> Frame<'a, A> {
    /// The painter, for drawing what the widgets don't cover.
    pub fn painter(&mut self) -> &mut Painter<'a, A> {
        &mut self.p
    }

    /// Whether the pointer is over the interface, or it holds the pointer
    /// or keyboard, so the game should leave them be.
    pub fn wants_input(&self) -> bool {
        self.over || self.ui.active.is_some() || self.ui.edit.is_some() || self.ui.menu.is_some()
    }

    /// Hand the frame's draws to the engine, and let go of whatever
    /// wasn't drawn this frame.
    pub fn finish(self) {
        let ui = self.ui;
        if !ui.active_seen {
            ui.active = None;
        }
        if !ui.edit_seen {
            ui.edit = None;
        }
        if !ui.menu_seen {
            ui.menu = None;
        }
        if !ui.bar_seen {
            ui.bar_open.clear();
            ui.menu_boxes.clear();
        }
        let mut p = self.p;
        // Over the areas' contents, so nothing in them covers an edge.
        let (border, radius) = (p.theme.area_border, p.theme.metrics.panel_radius);
        for r in self.outlines {
            p.shaded(r, Color(0), Color(0), Some(border), radius, Corners::ALL);
        }
        p.engine().set_cursor(self.cursor);
        p.engine().lock_pointer(self.want_lock);
        p.finish();
    }

    // Layout.

    /// Lay widgets out down `r` until [`Frame::end_region`].
    pub fn begin_region(&mut self, r: Rect) {
        if r.contains(self.input.x, self.input.y) {
            self.over = true;
        }
        self.regions.push(Region { r, y: r.y });
    }

    pub fn end_region(&mut self) {
        self.regions.pop();
    }

    /// Name the widgets that follow within `part` as well as their
    /// labels, for widgets sharing a label: one per item in a list.
    pub fn push_id(&mut self, part: impl Hash) {
        let id = self.id_of(part);
        self.ids.push(id);
    }

    pub fn pop_id(&mut self) {
        if self.ids.len() > 1 {
            self.ids.pop();
        }
    }

    fn id_of(&self, part: impl Hash) -> Id {
        self.ids.last().copied().unwrap_or(Id::ROOT).child(part)
    }

    fn region(&mut self) -> &mut Region {
        if self.regions.is_empty() {
            self.regions.push(Region {
                r: Rect::new(0.0, 0.0, 0.0, 0.0),
                y: 0.0,
            });
        }
        self.regions.last_mut().expect("a region")
    }

    /// The next row's box, down the current region.
    fn next_row(&mut self, h: f32) -> Rect {
        let gap = self.p.theme.metrics.gap;
        let reg = self.region();
        let r = Rect::new(reg.r.x, reg.y, reg.r.w, h);
        reg.y += h + gap;
        r
    }

    /// The next `h` app pixels down the current region, for the game to
    /// draw in itself: a grid of pictures, say, scrolled with the rest.
    /// [`Frame::canvas`] tells what the pointer does there.
    pub fn reserve(&mut self, h: f32) -> Rect {
        self.next_row(h)
    }

    /// A wider gap before the next row.
    pub fn space(&mut self) {
        let gap = self.p.theme.metrics.gap;
        self.region().y += gap * 2.0;
    }

    /// The next `n` widgets share one row, joined, under `label`.
    pub fn row(&mut self, label: &str, n: usize) {
        let row = self.p.theme.metrics.row;
        let r = self.next_row(row);
        let field = widgets::property(&mut self.p, r, label);
        let cols = self.p.join_columns(field, n);
        for (i, c) in cols.into_iter().enumerate() {
            self.slots.push_back((c, crate::joined_row(i, n)));
        }
    }

    /// The next `n` widgets stack in joined rows across the whole width,
    /// with no label beside them: a list to pick from, such as files.
    pub fn list(&mut self, n: usize) {
        let row = self.p.theme.metrics.row;
        let r = self.next_row(row * n as f32);
        let rows = self.p.join_rows(r, n, row);
        for (i, c) in rows.into_iter().enumerate() {
            self.slots.push_back((c, crate::joined_column(i, n)));
        }
    }

    /// The next `n` widgets share one row across the whole width, joined,
    /// with no label: a row of buttons under a list.
    pub fn wide_row(&mut self, n: usize) {
        let row = self.p.theme.metrics.row;
        let r = self.next_row(row);
        let cols = self.p.join_columns(r, n);
        for (i, c) in cols.into_iter().enumerate() {
            self.slots.push_back((c, crate::joined_row(i, n)));
        }
    }

    /// The next `n` widgets stack in joined rows, `label` beside the first.
    pub fn column(&mut self, label: &str, n: usize) {
        let row = self.p.theme.metrics.row;
        let r = self.next_row(row * n as f32);
        let field = widgets::property(&mut self.p, Rect::new(r.x, r.y, r.w, row), label);
        let field = Rect::new(field.x, r.y, field.w, r.h);
        let rows = self.p.join_rows(field, n, row);
        for (i, c) in rows.into_iter().enumerate() {
            self.slots.push_back((c, crate::joined_column(i, n)));
        }
    }

    /// A widget's box and corners: the next slot set aside, with `label`
    /// inside it; or a row of its own, with `label` beside it.
    fn place<'l>(&mut self, label: &'l str) -> (Rect, Corners, &'l str) {
        if let Some((r, c)) = self.slots.pop_front() {
            return (r, c, label);
        }
        let row = self.p.theme.metrics.row;
        let r = self.next_row(row);
        let field = widgets::property(&mut self.p, r, label);
        (field, Corners::ALL, "")
    }

    // Interaction.

    /// Whether an open menu's list covers the pointer, so what's beneath
    /// it can't take it.
    fn covered(&self) -> bool {
        let (x, y) = (self.input.x, self.input.y);
        !self.in_popup
            && (self.ui.menu.as_ref().is_some_and(|m| m.list.contains(x, y))
                || self.ui.menu_boxes.iter().any(|b| b.contains(x, y)))
    }

    /// Whether the pointer is within the current clip, so a widget it's
    /// over can be seen.
    fn pointer_shown(&self) -> bool {
        self.in_popup
            || self
                .p
                .clip()
                .is_none_or(|c| c.contains(self.input.x, self.input.y))
    }

    fn interact(&mut self, id: Id, r: Rect) -> Response {
        let inside =
            r.contains(self.input.x, self.input.y) && !self.covered() && self.pointer_shown();
        if self.ui.active == Some(id) {
            self.ui.active_seen = true;
        }
        let free = self.ui.active.is_none() || self.ui.active == Some(id);
        let mut resp = Response {
            hover: inside && free,
            ..Response::default()
        };
        if resp.hover && self.input.pressed && self.ui.active.is_none() {
            self.ui.active = Some(id);
            self.ui.active_seen = true;
            resp.pressed = true;
        }
        if self.ui.active == Some(id) {
            resp.held = true;
            if self.input.released || !self.input.down {
                resp.released = true;
                resp.clicked = inside;
                self.ui.active = None;
            }
        }
        resp
    }

    fn state(resp: Response) -> State {
        State {
            hover: resp.hover || resp.held,
            active: resp.held && resp.hover,
            disabled: false,
        }
    }

    // Widgets.

    /// A line of text.
    pub fn label(&mut self, text: &str) {
        let row = self.p.theme.metrics.row;
        let r = self.next_row(row);
        let color = self.p.theme.text;
        self.p.text(r, text, color, Align::Left);
    }

    /// A button: true on the frame it's clicked.
    pub fn button(&mut self, text: &str) -> bool {
        let id = self.id_of(text);
        let (r, corners, _) = self.place("");
        let resp = self.interact(id, r);
        widgets::button(&mut self.p, r, corners, text, Self::state(resp));
        resp.clicked
    }

    /// A button that stays down while `on`: true when clicked, having
    /// flipped `on`.
    pub fn toggle(&mut self, text: &str, on: &mut bool) -> bool {
        let id = self.id_of(text);
        let (r, corners, _) = self.place("");
        let resp = self.interact(id, r);
        if resp.clicked {
            *on = !*on;
        }
        widgets::toggle(&mut self.p, r, corners, text, *on, Self::state(resp));
        resp.clicked
    }

    /// One of `options`, as a row of joined toggles under `label`: true
    /// when the choice changes.
    pub fn choice(&mut self, label: &str, chosen: &mut usize, options: &[&str]) -> bool {
        self.push_id(label);
        self.row(label, options.len());
        let mut changed = false;
        for (i, name) in options.iter().enumerate() {
            let mut on = *chosen == i;
            if self.toggle(name, &mut on) && *chosen != i {
                *chosen = i;
                changed = true;
            }
        }
        self.pop_id();
        changed
    }

    /// A box to tick: true when clicked, having flipped `on`.
    pub fn checkbox(&mut self, text: &str, on: &mut bool) -> bool {
        let id = self.id_of(text);
        let (r, _, _) = self.place("");
        let resp = self.interact(id, r);
        if resp.clicked {
            *on = !*on;
        }
        let s = State {
            hover: resp.hover,
            active: false,
            disabled: false,
        };
        widgets::checkbox(&mut self.p, r, text, *on, s);
        resp.clicked
    }

    /// A number: dragged sideways to change it, clicked to type it, or
    /// stepped by the arrows at its ends. Shift drags finely and Ctrl
    /// snaps to steps. True when it changes.
    pub fn number(&mut self, label: &str, v: &mut f32, n: Num) -> bool {
        let id = self.id_of(label);
        let (r, corners, inner) = self.place(label);
        self.drag_number(id, r, corners, inner, v, n, None)
    }

    /// A number within `min` and `max`, drawn as a bar filled to it.
    pub fn slider(&mut self, label: &str, v: &mut f32, min: f32, max: f32) -> bool {
        let id = self.id_of(label);
        let (r, corners, inner) = self.place(label);
        let n = Num {
            speed: (max - min) / r.w.max(1.0),
            step: (max - min) / 100.0,
            ..Num::range(min, max)
        };
        self.drag_number(id, r, corners, inner, v, n, Some((min, max)))
    }

    /// Three numbers in a joined column under `label`, as X, Y and Z.
    pub fn vector(&mut self, label: &str, v: &mut [f32; 3], n: Num) -> bool {
        self.push_id(label);
        self.column(label, 3);
        let mut changed = false;
        for (i, axis) in ["X", "Y", "Z"].into_iter().enumerate() {
            changed |= self.number(axis, &mut v[i], n);
        }
        self.pop_id();
        changed
    }

    #[allow(clippy::too_many_arguments)]
    fn drag_number(
        &mut self,
        id: Id,
        r: Rect,
        corners: Corners,
        inner: &str,
        v: &mut f32,
        n: Num,
        bar: Option<(f32, f32)>,
    ) -> bool {
        if self.editing(id) {
            return match self.type_into(id, r, corners) {
                Typed::Done(s) => match n.parse(&s) {
                    Some(x) => {
                        let x = x.clamp(n.min, n.max);
                        let changed = x != *v;
                        *v = x;
                        changed
                    }
                    None => false,
                },
                _ => false,
            };
        }
        let resp = self.interact(id, r);
        let mut changed = false;
        if resp.pressed {
            self.ui.drag = Drag {
                y: self.input.y,
                value: *v,
                moved: false,
                travel: 0.0,
            };
        }
        if resp.held && !resp.released {
            self.ui.drag.travel += self.input.motion.0;
            let dx = self.ui.drag.travel;
            if dx.abs() > DRAG_START {
                self.ui.drag.moved = true;
            }
            // Held still, a drag goes as far as the mouse does.
            self.want_lock |= self.ui.drag.moved;
            if self.ui.drag.moved {
                let fine = if self.input.shift { 0.1 } else { 1.0 };
                let mut x = self.ui.drag.value + dx * n.speed * fine;
                if self.input.ctrl && n.step > 0.0 {
                    x = (x / n.step).round() * n.step;
                }
                let x = x.clamp(n.min, n.max);
                if x != *v {
                    *v = x;
                    changed = true;
                }
            }
        }
        if resp.clicked && !self.ui.drag.moved {
            let ends = self.p.theme.metrics.row * 0.75;
            let step = if bar.is_none() && self.input.x < r.x + ends {
                -n.step
            } else if bar.is_none() && self.input.x > r.right() - ends {
                n.step
            } else {
                0.0
            };
            if step != 0.0 {
                *v = (*v + step).clamp(n.min, n.max);
                changed = true;
            } else {
                self.start_edit(id, format!("{:.*}", n.decimals, *v));
            }
        }
        let dragging = resp.held && self.ui.drag.moved;
        let s = State {
            hover: (resp.hover || resp.held) && !dragging,
            active: false,
            disabled: false,
        };
        let shown = n.show(*v);
        match bar {
            Some((min, max)) => {
                let f = (*v - min) / (max - min).max(f32::EPSILON);
                widgets::slider(&mut self.p, r, corners, inner, &shown, f, s);
            }
            None => widgets::number(&mut self.p, r, corners, inner, &shown, s),
        }
        changed
    }

    /// A line of text to edit: true when an edit is confirmed with Enter
    /// or a click elsewhere, having changed `text`. Escape cancels.
    pub fn text(&mut self, label: &str, text: &mut String) -> bool {
        let id = self.id_of(label);
        let (r, corners, _) = self.place(label);
        self.text_in(id, r, corners, text, false)
    }

    /// A text field in `r`. A click puts the caret where it lands, or
    /// with `whole`, chooses all the text, for a short code typed afresh.
    fn text_in(
        &mut self,
        id: Id,
        r: Rect,
        corners: Corners,
        text: &mut String,
        whole: bool,
    ) -> bool {
        if r.contains(self.input.x, self.input.y) && self.pointer_shown() && !self.covered() {
            self.cursor = Cursor::Text;
        }
        if self.editing(id) {
            return match self.type_into(id, r, corners) {
                Typed::Done(s) => {
                    let changed = s != *text;
                    *text = s;
                    changed
                }
                _ => false,
            };
        }
        let resp = self.interact(id, r);
        if resp.clicked {
            self.start_edit(id, text.clone());
            if !whole {
                let at = caret_at(&mut self.p, r, text, 0.0, self.input.x);
                if let Some(e) = &mut self.ui.edit {
                    e.ed.place(at, false);
                }
            }
        }
        let s = Self::state(resp);
        widgets::text_field(&mut self.p, r, corners, text, None, None, 0.0, s);
        false
    }

    fn editing(&mut self, id: Id) -> bool {
        let on = self.ui.edit.as_ref().is_some_and(|e| e.id == id);
        if on {
            self.ui.edit_seen = true;
        }
        on
    }

    /// Start typing into `id`, all of `text` chosen.
    fn start_edit(&mut self, id: Id, text: String) {
        self.ui.edit = Some(Edit {
            id,
            ed: TextEdit::new(text),
            choosing: false,
        });
        self.ui.edit_seen = true;
    }

    /// Apply this frame's typing, choosing, copying and pasting to the
    /// edit in `r`, and draw it.
    fn type_into(&mut self, id: Id, r: Rect, corners: Corners) -> Typed {
        let inside = r.contains(self.input.x, self.input.y);
        let Some(mut e) = self.ui.edit.take().filter(|e| e.id == id) else {
            return Typed::Cancelled;
        };
        let input = &self.input;
        let mut done = None;
        // The pointer chooses text: a press places the caret, a drag
        // carries it, Shift extends from where it was.
        if input.pressed && !inside {
            done = Some(Typed::Done(e.ed.text.clone()));
        } else if input.pressed || (e.choosing && input.down) {
            let at = caret_at(&mut self.p, r, &e.ed.text, e.ed.scroll, input.x);
            e.ed.place(at, e.choosing || input.shift);
            e.choosing = true;
        }
        if !input.down {
            e.choosing = false;
        }
        if !input.text.is_empty() {
            e.ed.insert(&input.text);
        }
        if let Some(text) = &input.pasted {
            e.ed.insert(text);
        }
        for &k in &input.keys {
            let shift = input.shift;
            match k {
                Key::Enter | Key::PadEnter | Key::Tab => {
                    done = Some(Typed::Done(e.ed.text.clone()));
                }
                Key::Escape => done = Some(Typed::Cancelled),
                Key::A if input.ctrl => e.ed.select_all(),
                Key::C | Key::X if input.ctrl => {
                    if !e.ed.selected().is_empty() {
                        self.p.engine().copy(e.ed.selected());
                        if k == Key::X {
                            e.ed.delete();
                        }
                    }
                }
                Key::V if input.ctrl => self.p.engine().paste(),
                Key::Backspace => e.ed.backspace(),
                Key::Delete => e.ed.delete(),
                Key::Left => e.ed.left(shift),
                Key::Right => e.ed.right(shift),
                Key::Home => e.ed.place(0, shift),
                Key::End => e.ed.place(e.ed.text.len(), shift),
                _ => {}
            }
        }
        let inner = widgets::text_inner(&self.p, r);
        let caret_x = self.p.text_width(&e.ed.text[..e.ed.caret]);
        let width = self.p.text_width(&e.ed.text);
        e.ed.keep_caret_shown(caret_x, width, inner.w);
        widgets::text_field(
            &mut self.p,
            r,
            corners,
            &e.ed.text,
            Some(e.ed.caret),
            e.ed.selection(),
            e.ed.scroll,
            State::ACTIVE,
        );
        if done.is_none() {
            self.ui.edit = Some(e);
        }
        done.unwrap_or(Typed::Editing)
    }

    /// One of `options`, chosen from a list that opens over everything:
    /// true when the choice changes.
    pub fn menu(&mut self, label: &str, chosen: &mut usize, options: &[&str]) -> bool {
        let id = self.id_of(label);
        let (r, corners, _) = self.place(label);
        let m = self.p.theme.metrics;
        let open = self.ui.menu.as_ref().is_some_and(|m| m.id == id);
        let over_field = r.contains(self.input.x, self.input.y) && !self.covered();
        // Opens on press, so a drag down the list and a release picks.
        if !open && over_field && self.input.pressed && self.ui.active.is_none() {
            let h = options.len() as f32 * m.row + m.gap * 2.0;
            let list = self.popup_box(r, r.w, h);
            self.ui.menu = Some(Menu {
                id,
                list,
                field: r,
                hsv: [0.0; 3],
            });
        }
        let mut changed = false;
        let hover = over_field && self.ui.active.is_none();
        let s = State {
            hover,
            active: self.ui.menu.as_ref().is_some_and(|m| m.id == id),
            disabled: false,
        };
        let current = options.get(*chosen).copied().unwrap_or("");
        widgets::menu(&mut self.p, r, corners, current, s);

        let Some(menu) = self.ui.menu.as_ref().filter(|m| m.id == id) else {
            return false;
        };
        self.ui.menu_seen = true;
        let (list, field) = (menu.list, menu.field);
        let (x, y) = (self.input.x, self.input.y);
        let hovered =
            (0..options.len()).find(|&i| widgets::menu_row(list, i, m.row, m.gap).contains(x, y));
        let mut close = self.input.key(Key::Escape);
        if self.input.released {
            if let Some(i) = hovered {
                changed = *chosen != i;
                *chosen = i;
                close = true;
            } else if !field.contains(x, y) {
                close = true;
            }
        }
        if self.input.pressed && !list.contains(x, y) && !field.contains(x, y) {
            close = true;
        }
        if list.contains(x, y) {
            self.over = true;
        }
        self.p.set_on_top(true);
        widgets::menu_list(&mut self.p, list, options, hovered, *chosen);
        self.p.set_on_top(false);
        if close {
            self.ui.menu = None;
        }
        changed
    }

    // Areas, clips and scrolling.

    /// Tile `r` into `areas`, letting the user drag the borders between
    /// them, and return each area's box in order. Draws only the borders
    /// being hovered or dragged; [`Frame::area`] draws an area itself.
    pub fn areas(&mut self, areas: &mut crate::Areas, r: Rect) -> Vec<crate::areas::Placed> {
        let gap = self.p.theme.metrics.area_gap;
        // A drag let go moves its area before this frame's layout.
        let drop = self.drag_area(areas, r, gap);
        let mut out = Vec::with_capacity(areas.count());
        self.split_node(areas, r, 1, &mut out);
        if let Some((to, title)) = drop {
            self.show_drop(r, gap, areas, to, &title);
        }
        out
    }

    /// Follow an area dragged by its header: where it would land, and on
    /// release, move it there. Returns where it would land while still
    /// held, with its title, for the preview.
    fn drag_area(
        &mut self,
        areas: &mut crate::Areas,
        screen: Rect,
        gap: f32,
    ) -> Option<(crate::areas::Drop, String)> {
        let (x, y) = (self.input.x, self.input.y);
        let drag = self.ui.area_drag.as_mut()?;
        if !drag.moving {
            let (dx, dy) = (x - drag.press.0, y - drag.press.1);
            drag.moving = dx.abs().max(dy.abs()) > DRAG_START && areas.count() > 1;
        }
        let (from, moving, title) = (drag.from, drag.moving, drag.title.clone());
        let to = drop_at(&areas.layout(screen, gap), screen, from, x, y, EDGE_DOCK);
        if self.input.key(Key::Escape) {
            self.ui.area_drag = None;
            return None;
        }
        if !self.input.down || self.input.released {
            self.ui.area_drag = None;
            if let (true, Some(to)) = (moving, to) {
                areas.move_area(from, to);
            }
            return None;
        }
        if !moving {
            return None;
        }
        self.cursor = Cursor::Grabbing;
        Some((to?, title))
    }

    /// Light where a dragged area would land, over everything, and tag the
    /// pointer with its title.
    fn show_drop(
        &mut self,
        screen: Rect,
        gap: f32,
        areas: &crate::Areas,
        to: crate::areas::Drop,
        title: &str,
    ) {
        use crate::areas::{Drop, Side};
        let boxes = areas.layout(screen, gap);
        let half = |r: Rect, side: Side, share: f32| match side {
            Side::Left => Rect::new(r.x, r.y, r.w * share, r.h),
            Side::Right => Rect::new(r.right() - r.w * share, r.y, r.w * share, r.h),
            Side::Top => Rect::new(r.x, r.y, r.w, r.h * share),
            Side::Bottom => Rect::new(r.x, r.bottom() - r.h * share, r.w, r.h * share),
        };
        let lit = match to {
            Drop::Swap(n) => boxes.get(n).map(|b| b.r),
            Drop::Beside(n, side) => boxes.get(n).map(|b| half(b.r, side, 0.5)),
            Drop::Edge(side) => Some(half(screen, side, 0.3)),
        };
        self.p.set_on_top(true);
        if let Some(r) = lit {
            let t = self.p.theme;
            let accent = t.accent;
            let radius = t.metrics.panel_radius;
            self.p.shaded(
                r,
                accent.with_alpha(0.22),
                accent.with_alpha(0.22),
                Some(accent),
                radius,
                Corners::ALL,
            );
        }
        widgets::drag_tag(&mut self.p, self.input.x, self.input.y, title);
        self.p.set_on_top(false);
    }

    fn split_node(
        &mut self,
        node: &mut crate::Areas,
        r: Rect,
        path: u64,
        out: &mut Vec<crate::areas::Placed>,
    ) {
        let crate::Areas::Split {
            split,
            ratio,
            first,
            second,
        } = node
        else {
            if let crate::Areas::Area(kind) = *node {
                out.push(crate::areas::Placed {
                    index: out.len(),
                    kind,
                    r,
                });
            }
            return;
        };
        let m = self.p.theme.metrics;
        let gap = m.area_gap;
        let (_, border, _) = crate::areas::divide(*split, *ratio, r, gap);
        // A border is thin, so it's grabbed a few pixels either side.
        let grab = 3.0;
        let across = *split == crate::Split::Across;
        let zone = if across {
            Rect::new(border.x - grab, border.y, border.w + grab * 2.0, border.h)
        } else {
            Rect::new(border.x, border.y - grab, border.w, border.h + grab * 2.0)
        };
        let resp = self.interact(Id::ROOT.child(("split", path)), zone);
        if resp.held {
            let least = m.area_header * 2.0;
            let (at, start, span) = if across {
                (self.input.x, r.x, r.w - gap)
            } else {
                (self.input.y, r.y, r.h - gap)
            };
            let lo = (least / span).min(0.5);
            *ratio = ((at - gap * 0.5 - start) / span).clamp(lo, 1.0 - lo);
        }
        let (a, border, b) = crate::areas::divide(*split, *ratio, r, gap);
        if resp.hover || resp.held {
            self.cursor = if across {
                Cursor::EwResize
            } else {
                Cursor::NsResize
            };
            let lit = self
                .p
                .theme
                .accent
                .with_alpha(if resp.held { 0.9 } else { 0.5 });
            self.p.fill(border, lit, 0.0, Corners::NONE);
        }
        self.split_node(first, a, path * 2, out);
        self.split_node(second, b, path * 2 + 1, out);
    }

    /// Draw an area in `r`: its region, and a header bar along its top
    /// showing `title`. Returns the box below the header.
    pub fn area(&mut self, title: &str, r: Rect) -> Rect {
        self.area_with(title, r, true)
    }

    fn area_with(&mut self, title: &str, r: Rect, fill: bool) -> Rect {
        let (header, body) = if fill {
            widgets::area(&mut self.p, r)
        } else {
            widgets::area_header(&mut self.p, r)
        };
        let m = self.p.theme.metrics;
        let t = Rect::new(header.x + m.pad, header.y, header.w - m.pad, header.h);
        let color = self.p.theme.text;
        self.p.text(t, title, color, Align::Left);
        self.outlines.push(r);
        if header.contains(self.input.x, self.input.y) {
            self.over = true;
        }
        body
    }

    /// What the pointer does to a box the game draws itself, such as a
    /// viewport: a press there holds it until let go, and while held the
    /// pointer is held still so a drag goes as far as the mouse does.
    pub fn hold(&mut self, name: &str, r: Rect) -> Hold {
        let id = self.id_of(("hold", name));
        let resp = self.interact(id, r);
        if resp.held && !resp.released {
            self.want_lock = true;
        }
        let shown =
            r.contains(self.input.x, self.input.y) && !self.covered() && self.pointer_shown();
        Hold {
            hover: resp.hover,
            held: resp.held && !resp.released,
            motion: if resp.held {
                self.input.motion
            } else {
                (0.0, 0.0)
            },
            scroll: if shown && self.ui.active.is_none() {
                self.input.scroll
            } else {
                0.0
            },
        }
    }

    /// What the pointer does to a box the game draws and handles itself,
    /// such as a map: like [`hold`](Self::hold), but the pointer moves
    /// freely, for painting and dragging things under it.
    pub fn canvas(&mut self, name: &str, r: Rect) -> Canvas {
        let id = self.id_of(("canvas", name));
        let resp = self.interact(id, r);
        let over = resp.hover && self.ui.active.is_none_or(|a| a == id);
        let m = &self.input;
        let gestures = over && (self.ui.active.is_none() || resp.held);
        Canvas {
            hover: over,
            pressed: resp.pressed,
            held: resp.held && !resp.released,
            released: resp.released,
            x: m.x,
            y: m.y,
            scroll: if gestures && m.swipe == (0.0, 0.0) {
                m.scroll
            } else {
                0.0
            },
            swipe: if gestures { m.swipe } else { (0.0, 0.0) },
            pinch: if gestures { m.pinch } else { 0.0 },
            pan_pressed: over && m.pan_pressed,
            pan_down: m.pan_down,
            shift: m.shift,
            ctrl: m.ctrl,
        }
    }

    /// Draw an area showing one of the game's editors, titled by its kind's
    /// name in `kinds`. The dots at its header's right, or a right click
    /// anywhere on the header, open a menu that changes what it shows,
    /// splits it, or closes it, changing `areas` for the next frame.
    /// Returns the box below the header.
    pub fn editor_area(
        &mut self,
        areas: &mut crate::Areas,
        placed: &crate::areas::Placed,
        kinds: &[&str],
    ) -> Rect {
        self.editor_area_with(areas, placed, kinds, true, &[], &[])
            .0
    }

    /// [`Frame::editor_area`] with `buttons` in its header, beside its dots:
    /// short text such as a zoom, which a click acts on. Gives the body and
    /// the button clicked this frame.
    pub fn editor_area_buttons(
        &mut self,
        areas: &mut crate::Areas,
        placed: &crate::areas::Placed,
        kinds: &[&str],
        buttons: &[&str],
    ) -> (Rect, Option<usize>) {
        let (body, clicked, _) = self.editor_area_with(areas, placed, kinds, true, buttons, &[]);
        (body, clicked)
    }

    /// [`Frame::editor_area_buttons`] with icon buttons too, joined in the
    /// middle of the header: transport controls such as play. Gives the
    /// body, the text button clicked and the icon clicked.
    pub fn editor_area_controls(
        &mut self,
        areas: &mut crate::Areas,
        placed: &crate::areas::Placed,
        kinds: &[&str],
        buttons: &[&str],
        icons: &[stage::Icon],
    ) -> (Rect, Option<usize>, Option<usize>) {
        self.editor_area_with(areas, placed, kinds, true, buttons, icons)
    }

    /// [`Frame::editor_area`] with its body left unpainted, so what's drawn
    /// beneath the interface shows through: Stage's 3D, given the body as
    /// its scene's viewport.
    pub fn editor_area_open(
        &mut self,
        areas: &mut crate::Areas,
        placed: &crate::areas::Placed,
        kinds: &[&str],
    ) -> Rect {
        self.editor_area_with(areas, placed, kinds, false, &[], &[])
            .0
    }

    fn editor_area_with(
        &mut self,
        areas: &mut crate::Areas,
        placed: &crate::areas::Placed,
        kinds: &[&str],
        fill: bool,
        buttons: &[&str],
        icons: &[stage::Icon],
    ) -> (Rect, Option<usize>, Option<usize>) {
        let title = kinds.get(placed.kind).copied().unwrap_or("");
        let body = self.area_with(title, placed.r, fill);
        let header = Rect::new(placed.r.x, placed.r.y, placed.r.w, body.y - placed.r.y);
        let side = header.h - 6.0;
        let dots = Rect::new(header.right() - side - 4.0, header.y + 3.0, side, side);
        let mut options: Vec<String> = kinds.iter().map(|k| k.to_string()).collect();
        options.push("Split side by side".into());
        options.push("Split one above the other".into());
        let closable = areas.count() > 1;
        if closable {
            options.push("Close".into());
        }
        let names: Vec<&str> = options.iter().map(String::as_str).collect();
        let id = Id::ROOT.child(("area menu", placed.index));
        let open = self.ui.menu.as_ref().is_some_and(|m| m.id == id);
        let hover = dots.contains(self.input.x, self.input.y) && !self.covered();
        widgets::dots(&mut self.p, dots, hover || open);
        // Its buttons, right to left from the dots.
        let m = self.p.theme.metrics;
        let mut left = dots.x - m.gap;
        let mut clicked = None;
        for (k, text) in buttons.iter().enumerate().rev() {
            let w = self.p.text_width(text) + m.pad * 2.0;
            let b = Rect::new(left - w, dots.y, w, dots.h);
            left = b.x - m.gap;
            let resp = self.interact(Id::ROOT.child(("area button", placed.index, k)), b);
            if resp.hover || resp.held {
                let lit = Color::WHITE.with_alpha(if resp.held { 0.14 } else { 0.08 });
                self.p.fill(b, lit, m.radius, Corners::ALL);
            }
            let color = if resp.hover {
                self.p.theme.text
            } else {
                self.p.theme.text_dim
            };
            self.p.text(b, text, color, Align::Center);
            if resp.clicked {
                clicked = Some(k);
            }
        }
        // Icon buttons, joined in the middle. They take a press before the
        // header's grab does.
        let mut pressed_icon = None;
        let n = icons.len();
        let start = header.x + (header.w - dots.h * n as f32) / 2.0;
        for (k, &icon) in icons.iter().enumerate() {
            let b = Rect::new((start + k as f32 * dots.h).round(), dots.y, dots.h, dots.h);
            let resp = self.interact(Id::ROOT.child(("area icon", placed.index, k)), b);
            let corners = match (n, k) {
                (1, _) => Corners::ALL,
                (_, 0) => Corners::LEFT,
                (_, k) if k + 1 == n => Corners::RIGHT,
                _ => Corners::NONE,
            };
            widgets::button(&mut self.p, b, corners, "", Self::state(resp));
            let side = (b.h * 0.6).round();
            let ir = Rect::new(
                b.x + (b.w - side) / 2.0,
                b.y + (b.h - side) / 2.0,
                side,
                side,
            );
            let color = self.p.theme.button.text;
            self.p.icon(ir, icon, color);
            if resp.clicked {
                pressed_icon = Some(k);
            }
        }
        // The header, but for its dots and buttons, is where the area is
        // grabbed.
        let grab = Rect::new(
            header.x,
            header.y,
            (left + m.gap - header.x).max(0.0),
            header.h,
        );
        let drag_id = Id::ROOT.child(("area drag", placed.index));
        let resp = self.interact(drag_id, grab);
        if resp.pressed && self.ui.area_drag.is_none() {
            self.ui.area_drag = Some(AreaDrag {
                from: placed.index,
                title: title.to_string(),
                press: (self.input.x, self.input.y),
                moving: false,
            });
        }
        match self.context_menu(id, header, Some(dots), &names, placed.kind) {
            Some(k) if k < kinds.len() => areas.set_kind(placed.index, k),
            Some(k) if k == kinds.len() => areas.split_area(placed.index, crate::Split::Across),
            Some(k) if k == kinds.len() + 1 => areas.split_area(placed.index, crate::Split::Down),
            Some(_) if closable => areas.close_area(placed.index),
            _ => {}
        }
        (body, clicked, pressed_icon)
    }

    /// A list of `options` over everything, `chosen` marked, that a right
    /// click in `trigger` opens at the pointer, or a click on `button`
    /// opens beneath it: the one picked, on the frame it's picked.
    pub fn context_menu(
        &mut self,
        id: Id,
        trigger: Rect,
        button: Option<Rect>,
        options: &[&str],
        chosen: usize,
    ) -> Option<usize> {
        let m = self.p.theme.metrics;
        let (x, y) = (self.input.x, self.input.y);
        let open = self.ui.menu.as_ref().is_some_and(|m| m.id == id);
        let reachable = !self.covered() && self.pointer_shown() && self.ui.active.is_none();
        let by_right = trigger.contains(x, y) && self.input.right_pressed;
        let by_button = button.filter(|b| b.contains(x, y) && self.input.pressed);
        let opening = !open && reachable && (by_right || by_button.is_some());
        if opening {
            let widest = options
                .iter()
                .map(|o| self.p.text_width(o))
                .fold(0.0, f32::max);
            let w = widest + m.pad * 2.0 + m.gap * 2.0 + m.row;
            let h = options.len() as f32 * m.row + m.gap * 2.0;
            // Beneath a button, its right edges lined up with the button's.
            let at = match by_button {
                Some(b) => Rect::new(b.right() - w, b.y, w, b.h),
                None => Rect::new(x, y, 0.0, 0.0),
            };
            self.ui.menu = Some(Menu {
                id,
                list: self.popup_box(at, w, h),
                field: at,
                hsv: [0.0; 3],
            });
        }
        let list = self.ui.menu.as_ref().filter(|m| m.id == id)?.list;
        self.ui.menu_seen = true;
        if list.contains(x, y) {
            self.over = true;
        }
        let hovered =
            (0..options.len()).find(|&i| widgets::menu_row(list, i, m.row, m.gap).contains(x, y));
        let released = self.input.released || self.input.right_released;
        let picked = hovered.filter(|_| released);
        // The press that opened it isn't one away from it.
        let pressed_away =
            !opening && (self.input.pressed || self.input.right_pressed) && !list.contains(x, y);
        if picked.is_some() || pressed_away || self.input.key(Key::Escape) {
            self.ui.menu = None;
        }
        self.p.set_on_top(true);
        widgets::menu_list(&mut self.p, list, options, hovered, chosen);
        self.p.set_on_top(false);
        picked
    }

    /// Cut what's drawn, and where the pointer reaches widgets, to `r`
    /// within the current cut, until [`Frame::end_clip`].
    pub fn begin_clip(&mut self, r: Rect) {
        self.p.push_clip(r);
    }

    pub fn end_clip(&mut self) {
        self.p.pop_clip();
    }

    /// Lay widgets out down `r`, scrolled by the wheel or a scrollbar when
    /// they're taller than it, until [`Frame::end_scroll`]. `name` keeps
    /// its scroll from frame to frame.
    pub fn begin_scroll(&mut self, name: &str, r: Rect) {
        let id = self.id_of(("scroll", name));
        let m = self.p.theme.metrics;
        let mut st = self.ui.scrolls.get(&id).copied().unwrap_or_default();
        let over =
            r.contains(self.input.x, self.input.y) && !self.covered() && self.pointer_shown();
        if over {
            self.over = true;
            if self.ui.active.is_none() {
                st.offset += self.input.scroll * m.row * 2.0;
            }
        }
        st.offset = st.offset.clamp(0.0, (st.content - r.h).max(0.0));
        self.ui.scrolls.insert(id, st);
        self.begin_clip(r);
        let pad = m.gap * 2.0;
        // Room for the scrollbar only while there's one, so both sides
        // match otherwise. Last frame's height says whether there will be.
        let bar = if st.content > r.h + 0.5 {
            m.gap * 2.0
        } else {
            0.0
        };
        let inner = Rect::new(r.x + pad, r.y + pad - st.offset, r.w - pad * 2.0 - bar, 0.0);
        self.regions.push(Region {
            r: inner,
            y: inner.y,
        });
        self.scrolling.push(ScrollFrame {
            id,
            r,
            top: inner.y,
        });
    }

    /// Close the box [`Frame::begin_scroll`] opened, noting how tall its
    /// content was and drawing its scrollbar.
    pub fn end_scroll(&mut self) {
        let Some(sf) = self.scrolling.pop() else {
            return;
        };
        let m = self.p.theme.metrics;
        let bottom = self.regions.pop().map_or(sf.top, |reg| reg.y);
        let content = bottom - sf.top + m.gap * 2.0;
        self.end_clip();
        let mut st = self.ui.scrolls.get(&sf.id).copied().unwrap_or_default();
        st.content = content;
        let r = sf.r;
        if content > r.h + 0.5 {
            let bar = m.gap * 2.0;
            let track = Rect::new(r.right() - bar - 2.0, r.y + 2.0, bar, r.h - 4.0);
            let thumb = widgets::scroll_thumb(track, r.h, content, st.offset);
            let resp = self.interact(sf.id.child("bar"), track);
            if resp.pressed {
                // A press off the thumb jumps there first, then drags.
                if !thumb.contains(self.input.x, self.input.y) {
                    let at =
                        (self.input.y - track.y - thumb.h * 0.5) / (track.h - thumb.h).max(1.0);
                    st.offset = at.clamp(0.0, 1.0) * (content - r.h);
                }
                self.ui.drag = Drag {
                    y: self.input.y,
                    value: st.offset,
                    moved: true,
                    travel: 0.0,
                };
            }
            if resp.held && !resp.released {
                let per = (content - r.h) / (track.h - thumb.h).max(1.0);
                st.offset = self.ui.drag.value + (self.input.y - self.ui.drag.y) * per;
            }
            st.offset = st.offset.clamp(0.0, (content - r.h).max(0.0));
            let s = State {
                hover: resp.hover,
                active: resp.held,
                disabled: false,
            };
            widgets::scrollbar(&mut self.p, track, r.h, content, st.offset, s);
        } else {
            st.offset = 0.0;
        }
        self.ui.scrolls.insert(sf.id, st);
    }

    // The menu bar.

    /// A bar of menus along `r`, such as across the window's top, until
    /// [`Frame::end_menu_bar`]. Its menus open on a click, switch as the
    /// pointer moves along the bar while one is open, and close on a
    /// pick, a click elsewhere or Escape.
    pub fn begin_menu_bar(&mut self, r: Rect) {
        self.ui.bar_seen = true;
        // The colour the areas rest on, so the bar and the gaps between
        // areas are one surface.
        let color = self.p.theme.background;
        self.p.fill(r, color, 0.0, Corners::NONE);
        if r.contains(self.input.x, self.input.y) {
            self.over = true;
        }
        self.bar = Some((r, r.x + self.p.theme.metrics.gap));
    }

    pub fn end_menu_bar(&mut self) {
        self.bar = None;
        if (self.input.pressed && !self.on_menus) || self.input.key(Key::Escape) {
            self.ui.bar_open.clear();
        }
        self.ui.menu_boxes = std::mem::take(&mut self.menu_boxes);
    }

    /// A menu on the bar titled `title`: true while it's open, when its
    /// entries follow and [`Frame::end_menu`] closes the list.
    pub fn begin_menu(&mut self, title: &str) -> bool {
        let m = self.p.theme.metrics;
        let w = self.p.text_width(title) + m.pad * 2.0;
        let Some((bar, x)) = self.bar.as_mut() else {
            return false;
        };
        let r = Rect::new(*x, bar.y + 2.0, w, bar.h - 4.0);
        *x += w;
        let id = self.id_of(("menu", title));
        let over = r.contains(self.input.x, self.input.y);
        let open = self.ui.bar_open.first() == Some(&id);
        if over {
            self.on_menus = true;
            if self.input.pressed {
                self.ui.bar_open = if open { Vec::new() } else { vec![id] };
            } else if !self.ui.bar_open.is_empty() && !open {
                // One open already: the menu follows the pointer along.
                self.ui.bar_open = vec![id];
            }
        }
        let open = self.ui.bar_open.first() == Some(&id);
        widgets::menu_title(&mut self.p, r, title, open, over);
        if open {
            self.open_menu(id, r.x, r.bottom() + 2.0);
        }
        open
    }

    /// A menu within the open one, its entry `label` opening it on hover
    /// to the side: true while open, closed by [`Frame::end_menu`].
    pub fn begin_submenu(&mut self, label: &str) -> bool {
        let Some(parent) = self.menus.last() else {
            return false;
        };
        let (pid, px, pw) = (parent.id, parent.x, parent.w);
        let depth = self.menus.len();
        let id = pid.child(("submenu", label));
        let (row, hover, _) = self.menu_entry(label, "", true, false, Some(id));
        if hover && self.ui.bar_open.get(depth) != Some(&id) {
            self.ui.bar_open.truncate(depth);
            self.ui.bar_open.push(id);
        }
        if self.ui.bar_open.get(depth) != Some(&id) {
            return false;
        }
        // Beside its parent, or on its other side where there's no room.
        let gap = self.p.theme.metrics.gap;
        let w = self.menu_width(id);
        let (sw, _) = self.p.engine().size();
        let right = px + pw + 2.0;
        let x = if right + w > sw - gap {
            px - w - 2.0
        } else {
            right
        };
        self.open_menu(id, x, row.y - gap);
        true
    }

    /// Close the menu or submenu begun last, drawing its box beneath its
    /// entries now their width and count are known.
    pub fn end_menu(&mut self) {
        let Some(menu) = self.menus.pop() else {
            return;
        };
        let m = self.p.theme.metrics;
        let r = Rect::new(menu.x, menu.top, menu.w, menu.y - menu.top + m.gap);
        self.p.insert_at(menu.mark, |p| widgets::menu_box(p, r));
        let least = m.row * 6.0;
        self.ui.menu_widths.insert(menu.id, menu.widest.max(least));
        if r.contains(self.input.x, self.input.y) {
            self.on_menus = true;
            self.over = true;
        }
        self.menu_boxes.push(r);
        if self.menus.is_empty() {
            self.p.set_on_top(false);
            self.in_popup = false;
        }
    }

    /// An entry of the open menu, greyed and inert when not `enabled`,
    /// with its `shortcut` shown at its right: true when picked.
    pub fn menu_item(&mut self, label: &str, shortcut: &str, enabled: bool) -> bool {
        self.menu_entry(label, shortcut, enabled, false, None).2
    }

    /// An entry of the open menu ticked while `on`: true when picked,
    /// having flipped `on`. For one of several choices, pass whether it's
    /// the chosen one and choose it when picked.
    pub fn menu_check(&mut self, label: &str, on: &mut bool) -> bool {
        let picked = self.menu_entry(label, "", true, *on, None).2;
        if picked {
            *on = !*on;
        }
        picked
    }

    /// A line between groups of the open menu's entries.
    pub fn menu_separator(&mut self) {
        let gap = self.p.theme.metrics.gap;
        let Some(menu) = self.menus.last_mut() else {
            return;
        };
        let r = Rect::new(menu.x, menu.y, menu.w, gap * 2.0);
        menu.y += gap * 2.0;
        widgets::menu_divider(&mut self.p, r);
    }

    fn menu_width(&self, id: Id) -> f32 {
        let m = self.p.theme.metrics;
        self.ui.menu_widths.get(&id).copied().unwrap_or(m.row * 8.0)
    }

    /// Start listing menu `id` with its top left at `(x, y)`, kept inside
    /// the window.
    fn open_menu(&mut self, id: Id, x: f32, y: f32) {
        let gap = self.p.theme.metrics.gap;
        let w = self.menu_width(id);
        let (sw, _) = self.p.engine().size();
        let x = x.min(sw - gap - w).max(gap);
        if self.menus.is_empty() {
            self.p.set_on_top(true);
            self.in_popup = true;
        }
        let mark = self.p.mark();
        self.menus.push(OpenMenu {
            id,
            x,
            top: y,
            y: y + gap,
            w,
            widest: 0.0,
            mark,
        });
    }

    /// The next entry of the open menu: its row, whether the pointer's on
    /// it, and whether it was picked.
    fn menu_entry(
        &mut self,
        label: &str,
        shortcut: &str,
        enabled: bool,
        ticked: bool,
        submenu: Option<Id>,
    ) -> (Rect, bool, bool) {
        let m = self.p.theme.metrics;
        let tick = widgets::menu_tick_width(&self.p);
        let mut wide = tick + self.p.text_width(label) + m.pad * 2.0;
        if !shortcut.is_empty() {
            wide += self.p.text_width(shortcut) + m.pad * 3.0;
        }
        if submenu.is_some() {
            wide += m.row;
        }
        let depth = self.menus.len();
        let Some(menu) = self.menus.last_mut() else {
            return (Rect::default(), false, false);
        };
        let row = Rect::new(menu.x + m.gap, menu.y, menu.w - m.gap * 2.0, m.row);
        menu.y += m.row;
        menu.widest = menu.widest.max(wide + m.gap * 2.0);
        let hover = row.contains(self.input.x, self.input.y);
        if hover {
            self.on_menus = true;
            // An entry of this menu closes any submenu further in.
            if submenu.is_none() {
                self.ui.bar_open.truncate(depth);
            }
        }
        let picked = hover && enabled && submenu.is_none() && self.input.released;
        if picked {
            self.ui.bar_open.clear();
        }
        // A submenu's entry stays lit while its menu is open beside it.
        let open_sub = submenu.is_some_and(|id| self.ui.bar_open.get(depth) == Some(&id));
        widgets::menu_entry(
            &mut self.p,
            row,
            label,
            shortcut,
            ticked,
            submenu.is_some(),
            hover || open_sub,
            enabled,
        );
        (row, hover, picked)
    }

    /// Where a popup `w` by `h` opens from `field`: below it, or above
    /// when there's no room below, and moved in from the window's sides.
    fn popup_box(&mut self, field: Rect, w: f32, h: f32) -> Rect {
        let (sw, sh) = self.p.engine().size();
        let edge = self.p.theme.metrics.gap;
        let below = field.bottom() + 2.0;
        let y = if below + h > sh - edge && field.y - 2.0 - h >= edge {
            field.y - 2.0 - h
        } else {
            below
        };
        let x = field.x.min(sw - edge - w).max(edge);
        Rect::new(x, y, w, h)
    }

    /// A strip of tabs filling `r`, down an area's left side, one per icon:
    /// true when the chosen one changes. The chosen tab meets the strip's
    /// right edge, where the content it shows should begin.
    pub fn tabs(&mut self, r: Rect, chosen: &mut usize, icons: &[stage::Icon]) -> bool {
        let m = self.p.theme.metrics;
        // The gutter fills the strip; the area's bottom left corner is
        // round, so the gutter's is too.
        let gutter = self.p.theme.tab_gutter;
        self.p.fill(r, gutter, m.panel_radius, Corners::BOTTOM_LEFT);
        let inset = 4.0;
        let side = r.w - inset;
        let top = r.y + m.gap * 2.0;
        let mut changed = false;
        for (i, &icon) in icons.iter().enumerate() {
            let id = self.id_of(("tab", i));
            let t = Rect::new(r.x + inset, top + i as f32 * (side + m.gap), side, side);
            let resp = self.interact(id, t);
            if resp.pressed && *chosen != i {
                *chosen = i;
                changed = true;
            }
            widgets::tab_icon(&mut self.p, t, icon, *chosen == i, Self::state(resp));
        }
        changed
    }

    /// An icon that's on or off, such as whether a thing shows: true when
    /// clicked, having flipped `on`. Named by `name`, which isn't shown.
    pub fn icon_toggle(&mut self, name: &str, icon: stage::Icon, on: &mut bool) -> bool {
        let id = self.id_of(name);
        let m = self.p.theme.metrics;
        let (r, _, _) = self.place("");
        let r = Rect::new(r.x, r.y, m.row.min(r.w), r.h);
        let resp = self.interact(id, r);
        if resp.clicked {
            *on = !*on;
        }
        widgets::icon_toggle(&mut self.p, r, icon, *on, Self::state(resp));
        resp.clicked
    }

    /// A colour, picked from a square of shades and a bar of hues that
    /// opens on a click, or typed as hex: true while it changes.
    pub fn color(&mut self, label: &str, c: &mut crate::Color) -> bool {
        self.pick_color(label, c, false)
    }

    /// A colour as [`Frame::color`] picks it, with a bar for its opacity.
    pub fn color_alpha(&mut self, label: &str, c: &mut crate::Color) -> bool {
        self.pick_color(label, c, true)
    }

    fn pick_color(&mut self, label: &str, c: &mut crate::Color, alpha: bool) -> bool {
        let id = self.id_of(label);
        let (r, corners, _) = self.place(label);
        let m = self.p.theme.metrics;
        let open = self.ui.menu.as_ref().is_some_and(|m| m.id == id);
        let resp = self.interact(id, r);
        if resp.clicked && open {
            self.ui.menu = None;
        } else if resp.clicked {
            let w = r.w.max(m.row * 9.0);
            let h = widgets::picker_height(&self.p, w, alpha);
            self.ui.menu = Some(Menu {
                id,
                list: self.popup_box(r, w, h),
                field: r,
                hsv: c.to_hsv(),
            });
        }
        widgets::swatch(&mut self.p, r, corners, *c, Self::state(resp));
        let Some(menu) = self.ui.menu.as_ref().filter(|m| m.id == id) else {
            return false;
        };
        self.ui.menu_seen = true;
        let (list, field, mut hsv) = (menu.list, menu.field, menu.hsv);
        let (x, y) = (self.input.x, self.input.y);
        if list.contains(x, y) {
            self.over = true;
        }
        let mut changed = false;
        self.in_popup = true;
        self.p.set_on_top(true);
        let l = widgets::picker_layout(&self.p, list, alpha);
        let sq = self.interact(id.child("square"), l.square);
        if sq.held {
            hsv[1] = ((x - l.square.x) / l.square.w).clamp(0.0, 1.0);
            hsv[2] = 1.0 - ((y - l.square.y) / l.square.h).clamp(0.0, 1.0);
            changed = true;
        }
        let hue = self.interact(id.child("hue"), l.hue);
        if hue.held {
            hsv[0] = ((y - l.hue.y) / l.hue.h).clamp(0.0, 0.9999) * 360.0;
            changed = true;
        }
        let mut a = c.alpha();
        if let Some(bar) = l.alpha {
            let held = self.interact(id.child("alpha"), bar);
            if held.held {
                a = ((x - bar.x) / bar.w).clamp(0.0, 1.0);
                changed = true;
            }
        }
        if changed {
            *c = crate::Color::from_hsv(hsv, a);
        }
        widgets::picker(&mut self.p, list, hsv, alpha.then_some(a));
        let mut hex = c.to_hex();
        let typing = self.ui.edit.is_some();
        if self.text_in(id.child("hex"), l.hex, Corners::ALL, &mut hex, true) {
            if let Some(typed) = crate::Color::parse_hex(&hex, c.alpha()) {
                *c = typed;
                hsv = typed.to_hsv();
                changed = true;
            }
        }
        self.p.set_on_top(false);
        self.in_popup = false;
        let away = self.input.pressed && !list.contains(x, y) && !field.contains(x, y);
        // Escape while typing the hex cancels the typing alone.
        let escape = self.input.key(Key::Escape) && !typing;
        if away || escape {
            self.ui.menu = None;
        } else if let Some(m) = self.ui.menu.as_mut() {
            m.hsv = hsv;
        }
        changed
    }

    /// A panel: a titled box that folds away when its header is clicked.
    /// True while open, when its rows follow and [`Frame::end_panel`]
    /// closes it.
    pub fn begin_panel(&mut self, title: &str) -> bool {
        let id = self.id_of(title);
        let m = self.p.theme.metrics;
        let mark = self.p.mark();
        let reg = self.region();
        let (x, top, w) = (reg.r.x, reg.y, reg.r.w);
        let header = Rect::new(x, top, w, m.panel_header);
        let resp = self.interact(id, header);
        if resp.clicked && !self.ui.folded.remove(&id) {
            self.ui.folded.insert(id);
        }
        let open = !self.ui.folded.contains(&id);
        widgets::panel_header(&mut self.p, header, title, open, resp.hover);
        if !open {
            widgets::panel_outline(&mut self.p, header);
            self.region().y = top + m.panel_header + m.gap * 2.0;
            return false;
        }
        let pad = m.gap * 2.0;
        let body = Rect::new(x + pad, top + m.panel_header + pad, w - pad * 2.0, 0.0);
        self.regions.push(Region { r: body, y: body.y });
        self.panels.push(OpenPanel { mark, top, x, w });
        self.ids.push(id);
        true
    }

    /// Close the panel [`Frame::begin_panel`] opened, drawing its
    /// background now its height is known.
    pub fn end_panel(&mut self) {
        let Some(panel) = self.panels.pop() else {
            return;
        };
        self.pop_id();
        let m = self.p.theme.metrics;
        let bottom = self.regions.pop().map_or(panel.top, |r| r.y) + m.gap;
        let r = Rect::new(panel.x, panel.top, panel.w, bottom - panel.top);
        self.p.insert_at(panel.mark, |p| widgets::panel_body(p, r));
        // After its rows, so none covers its edge.
        widgets::panel_outline(&mut self.p, r);
        self.region().y = bottom + m.gap * 2.0;
    }
}

/// Where an area dragged from `from` lands with the pointer at `(x, y)`,
/// given every area's box: along the window's side when within `edge` of
/// it, else beside the area under the pointer when in its outer quarter
/// on a side, else swapped with it. Nowhere over the area itself.
fn drop_at(
    boxes: &[crate::areas::Placed],
    screen: Rect,
    from: usize,
    x: f32,
    y: f32,
    edge: f32,
) -> Option<crate::areas::Drop> {
    use crate::areas::{Drop, Side};
    // The side of `r` the pointer is nearest, if it's within the limit
    // that side's length gives.
    let nearest = |r: Rect, limit: &dyn Fn(f32) -> f32| {
        [
            (x - r.x, Side::Left, r.w),
            (r.right() - x, Side::Right, r.w),
            (y - r.y, Side::Top, r.h),
            (r.bottom() - y, Side::Bottom, r.h),
        ]
        .into_iter()
        .filter(|&(d, _, span)| d < limit(span))
        .min_by(|a, b| a.0.total_cmp(&b.0))
        .map(|(_, side, _)| side)
    };
    // The band runs out to the window's own side, past the gap round the
    // areas, where the pointer stops.
    let reach = Rect::new(
        screen.x - edge,
        screen.y - edge,
        screen.w + edge * 2.0,
        screen.h + edge * 2.0,
    );
    if reach.contains(x, y) {
        if let Some(side) = nearest(screen, &|_| edge) {
            return Some(Drop::Edge(side));
        }
    }
    let over = boxes.iter().find(|b| b.r.contains(x, y))?;
    if over.index == from {
        return None;
    }
    Some(match nearest(over.r, &|span| span * 0.25) {
        Some(side) => Drop::Beside(over.index, side),
        None => Drop::Swap(over.index),
    })
}

/// The byte nearest `x` in `text` as a field in `r` shows it, scrolled
/// left by `scroll`.
fn caret_at<A>(p: &mut Painter<A>, r: Rect, text: &str, scroll: f32, x: f32) -> usize {
    let inner = widgets::text_inner(p, r);
    let mut label = stage::Label::new(text, 0.0, 0.0, p.theme.metrics.text_size, 0);
    label.font = Some(p.font);
    p.engine()
        .measure(&label)
        .index_at(x - inner.x + scroll, 0.0)
}

#[cfg(test)]
mod tests {
    use super::*;
    use stage::input::{InputEvent, PointerChange};
    use stage::{Config, Filter, Fit, Stage, Vfs};

    const CONFIG: Config<u8> = Config {
        title: "test",
        app_id: "stage.backstage-test",
        window: (640, 480),
        fit: Fit::Window,
        width: 640.0,
        height: 480.0,
        clear: [0.0; 4],
        filter: Filter::Linear,
        images: "images",
        audio: "audio",
        font: None,
        fallback_fonts: &[],
        volume: 1.0,
        bindings: |_| {},
        quit: &[],
    };

    /// A window-less engine and an interface on it.
    fn setup() -> (Stage<u8>, Ui) {
        let mut stage = Stage::new(&CONFIG, Vfs::new(), false);
        let ui = Ui::new(&mut stage, Theme::dark()).unwrap();
        (stage, ui)
    }

    /// Feed `events`, then lay out one frame with `build`.
    fn frame(
        stage: &mut Stage<u8>,
        ui: &mut Ui,
        events: &[InputEvent],
        build: impl FnOnce(&mut Frame<u8>),
    ) {
        for e in events {
            stage.devices.apply(e);
        }
        let mut f = ui.frame(stage);
        f.begin_region(Rect::new(0.0, 0.0, 300.0, 600.0));
        build(&mut f);
        f.end_region();
        f.finish();
        stage.end_tick();
        stage.clear_draws();
    }

    /// One frame of `areas` in `screen`, each drawn with its header.
    fn frame_areas(
        stage: &mut Stage<u8>,
        ui: &mut Ui,
        events: &[InputEvent],
        areas: &mut crate::Areas,
        screen: Rect,
    ) {
        for e in events {
            stage.devices.apply(e);
        }
        let mut f = ui.frame(stage);
        for placed in f.areas(areas, screen) {
            f.editor_area(areas, &placed, &["View", "Log"]);
        }
        f.finish();
        stage.end_tick();
        stage.clear_draws();
    }

    /// How wide `s` is in the interface's text.
    fn ui_text_width(stage: &mut Stage<u8>, ui: &Ui, s: &str) -> f32 {
        let mut p = Painter::new(stage, ui.theme, ui.font);
        let w = p.text_width(s);
        p.finish();
        w
    }

    fn to(x: f32, y: f32) -> InputEvent {
        InputEvent::mouse(PointerChange::Move { x, y })
    }

    fn button(down: bool) -> InputEvent {
        InputEvent::mouse(PointerChange::Button {
            button: MouseButton::Left,
            down,
        })
    }

    fn key(key: Key) -> [InputEvent; 2] {
        [
            InputEvent::Key { key, down: true },
            InputEvent::Key { key, down: false },
        ]
    }

    /// A point in the first row's field.
    const FIELD: (f32, f32) = (200.0, 10.0);

    fn list_frame(stage: &mut Stage<u8>, ui: &mut Ui, events: &[InputEvent]) -> Option<ListEvent> {
        let buttons = ListOptions {
            add: true,
            remove: true,
            order: true,
            rename: true,
        };
        let mut got = None;
        frame(stage, ui, events, |f| {
            got = f.list_box("layers", &["far", "ground", "front"], 0, buttons);
        });
        got
    }

    #[test]
    fn a_list_box_chooses_renames_and_asks() {
        let (mut stage, mut ui) = setup();
        let (s, u) = (&mut stage, &mut ui);
        // The second row, then the add button at the box's right.
        assert_eq!(
            list_frame(s, u, &[to(40.0, 4.0 + 22.0 + 11.0), button(true)]),
            Some(ListEvent::Chose(1))
        );
        list_frame(s, u, &[button(false)]);
        list_frame(s, u, &[to(300.0 - 11.0, 11.0), button(true)]);
        assert_eq!(list_frame(s, u, &[button(false)]), Some(ListEvent::Add));
        // A double click types a new name.
        list_frame(s, u, &[to(40.0, 4.0 + 11.0), button(true)]);
        list_frame(s, u, &[button(false)]);
        list_frame(s, u, &[button(true)]);
        list_frame(s, u, &[button(false)]);
        let mut typing = vec![InputEvent::Text("sky".into())];
        typing.extend(key(Key::Enter));
        // Typing replaces the chosen name.
        assert_eq!(
            list_frame(s, u, &typing),
            Some(ListEvent::Renamed(0, "sky".into()))
        );
    }

    #[test]
    fn a_list_items_toggles_say_which_was_clicked() {
        let (mut stage, mut ui) = setup();
        let eye = ui.icons.eye;
        let mut run = |stage: &mut Stage<u8>, events: &[InputEvent]| {
            let mut got = None;
            frame(stage, &mut ui, events, |f| {
                let toggles = vec![vec![(eye, true)], vec![(eye, false)]];
                got = f.list_box_toggles("t", &["a", "b"], &toggles, 0, ListOptions::default());
            });
            got
        };
        // The second item's eye, at the box's right end, inside its padding.
        let at = to(300.0 - 4.0 - 11.0, 4.0 + 22.0 + 11.0);
        run(&mut stage, &[at, button(true)]);
        assert_eq!(
            run(&mut stage, &[button(false)]),
            Some(ListEvent::Toggled(1, 0))
        );
    }

    fn tree_frame(
        stage: &mut Stage<u8>,
        ui: &mut Ui,
        events: &[InputEvent],
        shown: &mut bool,
    ) -> TreeResponse {
        let icon = ui.icons.eye;
        let mut got = TreeResponse::default();
        frame(stage, ui, events, |f| {
            let row = TreeRow {
                parent: true,
                ..TreeRow::new("Collection", 0)
            };
            got = f.tree_row("c", row, &mut [(icon, shown)]);
        });
        got
    }

    #[test]
    fn a_tree_row_opens_closes_and_toggles() {
        let (mut stage, mut ui) = setup();
        let (s, u) = (&mut stage, &mut ui);
        let mut shown = true;
        assert!(tree_frame(s, u, &[], &mut shown).open);
        // The arrow closes it, the row's text chooses it.
        tree_frame(s, u, &[to(10.0, 11.0), button(true)], &mut shown);
        assert!(!tree_frame(s, u, &[button(false)], &mut shown).open);
        let r = tree_frame(s, u, &[to(80.0, 11.0), button(true)], &mut shown);
        assert!(r.clicked && !r.open);
        tree_frame(s, u, &[button(false)], &mut shown);
        // The toggle at the right end.
        tree_frame(s, u, &[to(300.0 - 11.0, 11.0), button(true)], &mut shown);
        let r = tree_frame(s, u, &[button(false)], &mut shown);
        assert_eq!(r.toggled, Some(0));
        assert!(!shown);
    }

    #[test]
    fn a_list_runs_the_whole_width() {
        let (mut stage, mut ui) = setup();
        let mut on = [false, false];
        // The region is 300 wide: a click near its left edge reaches the
        // second item, where a labelled row would have its label.
        let events = [to(10.0, 34.0), button(true), button(false)];
        for e in [&events[..1], &events[1..2], &events[2..]] {
            frame(&mut stage, &mut ui, e, |f| {
                f.list(2);
                f.toggle("one", &mut on[0]);
                f.toggle("two", &mut on[1]);
            });
        }
        assert_eq!(on, [false, true]);
    }

    #[test]
    fn a_canvas_holds_the_pointer_without_locking_it() {
        let (mut stage, mut ui) = setup();
        let mut seen = Vec::new();
        let mut run = |stage: &mut Stage<u8>, events: &[InputEvent]| {
            let mut got = Canvas::default();
            frame(stage, &mut ui, events, |f| {
                let r = f.reserve(100.0);
                got = f.canvas("map", r);
            });
            got
        };
        seen.push(run(&mut stage, &[to(50.0, 50.0), button(true)]));
        // Dragged out of the box, it's still the canvas's.
        seen.push(run(&mut stage, &[to(400.0, 300.0)]));
        seen.push(run(&mut stage, &[button(false)]));
        assert!(seen[0].pressed && seen[0].held && seen[0].hover);
        assert!(seen[1].held && (seen[1].x, seen[1].y) == (400.0, 300.0));
        assert!(seen[2].released && !seen[2].held);
        let pinch = InputEvent::mouse(PointerChange::Pinch { scale: 1.5 });
        let swipe = InputEvent::mouse(PointerChange::Swipe { dx: 3.0, dy: 4.0 });
        let wheel = InputEvent::mouse(PointerChange::Scroll { dx: 0.0, dy: 2.0 });
        let over = run(&mut stage, &[to(50.0, 50.0), pinch, swipe, wheel]);
        assert_eq!(
            (over.pinch, over.swipe, over.scroll),
            (0.5, (3.0, 4.0), 0.0)
        );
        let away = run(
            &mut stage,
            &[
                to(50.0, 300.0),
                InputEvent::mouse(PointerChange::Pinch { scale: 2.0 }),
            ],
        );
        assert_eq!(away.pinch, 0.0);
    }

    #[test]
    fn dragging_a_number_moves_it_by_the_distance() {
        let (mut stage, mut ui) = setup();
        let mut v = 1.0;
        let n = Num::default();
        let mut run = |stage: &mut Stage<u8>, ev: &[InputEvent], v: &mut f32| {
            frame(stage, &mut ui, ev, |f| {
                f.number("Speed", v, n);
            });
        };
        run(&mut stage, &[to(FIELD.0, FIELD.1), button(true)], &mut v);
        run(&mut stage, &[to(FIELD.0 + 50.0, FIELD.1)], &mut v);
        assert!((v - 1.5).abs() < 1e-4, "{v}");
        run(&mut stage, &[button(false)], &mut v);
        // Let go, the pointer moving no longer changes it.
        run(&mut stage, &[to(FIELD.0 + 90.0, FIELD.1)], &mut v);
        assert!((v - 1.5).abs() < 1e-4, "{v}");
        assert!(ui.edit.is_none(), "a drag doesn't start typing");
    }

    #[test]
    fn clicking_a_number_types_into_it() {
        let (mut stage, mut ui) = setup();
        let mut v = 1.0;
        let n = Num::range(0.0, 10.0);
        let run = |stage: &mut Stage<u8>, ui: &mut Ui, ev: &[InputEvent], v: &mut f32| {
            frame(stage, ui, ev, |f| {
                f.number("Speed", v, n);
            });
        };
        run(
            &mut stage,
            &mut ui,
            &[to(FIELD.0, FIELD.1), button(true), button(false)],
            &mut v,
        );
        assert!(ui.edit.as_ref().is_some_and(|e| e.ed.selected() == "1.000"));
        // Typing replaces it all; the value waits for Enter.
        run(
            &mut stage,
            &mut ui,
            &[InputEvent::Text("42".into())],
            &mut v,
        );
        assert_eq!(v, 1.0);
        run(&mut stage, &mut ui, &key(Key::Enter), &mut v);
        assert_eq!(v, 10.0, "clamped to the range");
        assert!(ui.edit.is_none());

        // Escape leaves it as it was.
        run(&mut stage, &mut ui, &[button(true), button(false)], &mut v);
        run(&mut stage, &mut ui, &[InputEvent::Text("3".into())], &mut v);
        run(&mut stage, &mut ui, &key(Key::Escape), &mut v);
        assert_eq!(v, 10.0);
    }

    #[test]
    fn a_text_field_edits_at_its_caret() {
        let (mut stage, mut ui) = setup();
        let mut s = String::from("abc");
        let run = |stage: &mut Stage<u8>, ui: &mut Ui, ev: &[InputEvent], s: &mut String| {
            let mut changed = false;
            frame(stage, ui, ev, |f| changed = f.text("Name", s));
            changed
        };
        // A click past the end puts the caret there.
        run(
            &mut stage,
            &mut ui,
            &[to(290.0, 10.0), button(true), button(false)],
            &mut s,
        );
        assert_eq!(ui.edit.as_ref().map(|e| e.ed.caret), Some(3));
        let held = [
            InputEvent::Key {
                key: Key::Backspace,
                down: true,
            },
            InputEvent::Key {
                key: Key::Backspace,
                down: true,
            },
        ];
        run(&mut stage, &mut ui, &held, &mut s);
        run(&mut stage, &mut ui, &[InputEvent::Text("z".into())], &mut s);
        assert_eq!(ui.edit.as_ref().map(|e| e.ed.text.as_str()), Some("az"));
        // A click elsewhere confirms it.
        let changed = run(
            &mut stage,
            &mut ui,
            &[to(10.0, 300.0), button(true)],
            &mut s,
        );
        assert!(changed);
        assert_eq!(s, "az");
    }

    #[test]
    fn text_is_chosen_copied_and_pasted() {
        let (mut stage, mut ui) = setup();
        let mut s = String::from("hello world");
        let run = |stage: &mut Stage<u8>, ui: &mut Ui, ev: &[InputEvent], s: &mut String| {
            frame(stage, ui, ev, |f| {
                f.text("Name", s);
            });
        };
        let held = |k: Key, down: bool| InputEvent::Key { key: k, down };
        run(
            &mut stage,
            &mut ui,
            &[to(290.0, 10.0), button(true), button(false)],
            &mut s,
        );
        // Shift and Left twice choose the last two letters.
        let pick = [
            held(Key::LeftShift, true),
            held(Key::Left, true),
            held(Key::Left, false),
            held(Key::Left, true),
            held(Key::Left, false),
            held(Key::LeftShift, false),
        ];
        run(&mut stage, &mut ui, &pick, &mut s);
        assert_eq!(ui.edit.as_ref().map(|e| e.ed.selected()), Some("ld"));
        let copy = [
            held(Key::LeftCtrl, true),
            held(Key::C, true),
            held(Key::C, false),
            held(Key::LeftCtrl, false),
        ];
        run(&mut stage, &mut ui, &copy, &mut s);
        // The paste the clipboard sends back replaces the choice.
        run(
            &mut stage,
            &mut ui,
            &[InputEvent::Paste("LD!".into())],
            &mut s,
        );
        run(&mut stage, &mut ui, &key(Key::Enter), &mut s);
        assert_eq!(s, "hello worLD!");
    }

    #[test]
    fn a_drag_follows_motion_while_the_pointer_is_held_still() {
        let (mut stage, mut ui) = setup();
        let mut v = 0.0;
        let n = Num::default();
        let run = |stage: &mut Stage<u8>, ui: &mut Ui, ev: &[InputEvent], v: &mut f32| {
            frame(stage, ui, ev, |f| {
                f.number("Speed", v, n);
            });
        };
        run(
            &mut stage,
            &mut ui,
            &[to(FIELD.0, FIELD.1), button(true)],
            &mut v,
        );
        // The pointer stays put; only motion arrives, far past the window.
        for _ in 0..10 {
            let far = InputEvent::mouse(PointerChange::Motion { dx: 100.0, dy: 0.0 });
            run(&mut stage, &mut ui, &[far], &mut v);
        }
        assert!((v - 10.0).abs() < 1e-3, "{v}");
    }

    #[test]
    fn a_menu_opens_on_press_and_picks_on_release() {
        let (mut stage, mut ui) = setup();
        let mut chosen = 0;
        let options = ["One", "Two", "Three"];
        let run = |stage: &mut Stage<u8>, ui: &mut Ui, ev: &[InputEvent], c: &mut usize| {
            frame(stage, ui, ev, |f| {
                f.menu("Pick", c, &options);
            });
        };
        run(
            &mut stage,
            &mut ui,
            &[to(FIELD.0, FIELD.1), button(true)],
            &mut chosen,
        );
        let list = ui.menu.as_ref().map(|m| m.list).expect("open");
        let m = ui.theme.metrics;
        let third = widgets::menu_row(list, 2, m.row, m.gap);
        let (x, y) = (third.x + 5.0, third.y + 5.0);
        run(&mut stage, &mut ui, &[to(x, y), button(false)], &mut chosen);
        assert_eq!(chosen, 2);
        assert!(ui.menu.is_none());
    }

    #[test]
    fn a_panel_folds_and_its_rows_go() {
        let (mut stage, mut ui) = setup();
        let mut on = false;
        let mut below = 0.0;
        let mut run = |stage: &mut Stage<u8>, ui: &mut Ui, ev: &[InputEvent], on: &mut bool| {
            frame(stage, ui, ev, |f| {
                if f.begin_panel("Panel") {
                    f.checkbox("Thing", on);
                    f.end_panel();
                }
                below = f.region().y;
            });
            below
        };
        let open = run(&mut stage, &mut ui, &[], &mut on);
        let header = ui.theme.metrics.panel_header;
        let folded = run(
            &mut stage,
            &mut ui,
            &[to(50.0, header * 0.5), button(true), button(false)],
            &mut on,
        );
        assert!(folded < open, "{folded} {open}");
        assert!(!on);
    }

    #[test]
    fn a_colour_is_picked_in_its_square_and_typed_as_hex() {
        let (mut stage, mut ui) = setup();
        let mut c = crate::Color::rgb(0x4B7FD1);
        let hue = c.to_hsv()[0];
        let run = |stage: &mut Stage<u8>, ui: &mut Ui, ev: &[InputEvent], c: &mut crate::Color| {
            frame(stage, ui, ev, |f| {
                f.color("Tint", c);
            });
        };
        run(
            &mut stage,
            &mut ui,
            &[to(FIELD.0, FIELD.1), button(true), button(false)],
            &mut c,
        );
        let list = ui.menu.as_ref().map(|m| m.list).expect("open");
        // The square's top right: the pure hue, as bright as it goes.
        let probe = Painter::new(&mut stage, ui.theme, ui.font);
        let l = widgets::picker_layout(&probe, list, false);
        probe.finish();
        let corner = to(l.square.right() - 0.5, l.square.y + 0.5);
        run(&mut stage, &mut ui, &[corner, button(true)], &mut c);
        run(&mut stage, &mut ui, &[button(false)], &mut c);
        let [h, s, v] = c.to_hsv();
        assert!((h - hue).abs() < 2.0 && s > 0.98 && v > 0.98, "{h} {s} {v}");

        // Typing a hex, Escape cancels the typing but leaves it open.
        let hex = to(l.hex.x + 10.0, l.hex.y + 5.0);
        run(
            &mut stage,
            &mut ui,
            &[hex, button(true), button(false)],
            &mut c,
        );
        run(&mut stage, &mut ui, &key(Key::Escape), &mut c);
        assert!(ui.menu.is_some() && ui.edit.is_none());
        run(&mut stage, &mut ui, &[button(true), button(false)], &mut c);
        run(
            &mut stage,
            &mut ui,
            &[InputEvent::Text("#102030".into())],
            &mut c,
        );
        run(&mut stage, &mut ui, &key(Key::Enter), &mut c);
        assert_eq!(c, crate::Color::rgb(0x102030));
        // A press elsewhere closes it.
        run(
            &mut stage,
            &mut ui,
            &[to(5.0, 590.0), button(true), button(false)],
            &mut c,
        );
        assert!(ui.menu.is_none());
    }

    #[test]
    fn an_opacity_bar_sets_alpha() {
        let (mut stage, mut ui) = setup();
        let mut c = crate::Color::rgb(0x336699);
        let run = |stage: &mut Stage<u8>, ui: &mut Ui, ev: &[InputEvent], c: &mut crate::Color| {
            frame(stage, ui, ev, |f| {
                f.color_alpha("Tint", c);
            });
        };
        run(
            &mut stage,
            &mut ui,
            &[to(FIELD.0, FIELD.1), button(true), button(false)],
            &mut c,
        );
        let list = ui.menu.as_ref().map(|m| m.list).expect("open");
        let probe = Painter::new(&mut stage, ui.theme, ui.font);
        let bar = widgets::picker_layout(&probe, list, true)
            .alpha
            .expect("a bar");
        probe.finish();
        let at = to(bar.x + bar.w * 0.25, bar.y + bar.h * 0.5);
        run(&mut stage, &mut ui, &[at, button(true)], &mut c);
        run(&mut stage, &mut ui, &[button(false)], &mut c);
        assert!((c.alpha() - 0.25).abs() < 0.01, "{}", c.alpha());
        assert_eq!(c.hex(), 0x336699, "the colour stays");
    }

    #[test]
    fn a_tab_is_chosen_on_press() {
        let (mut stage, mut ui) = setup();
        let icons = ui.icons;
        let mut tab = 0;
        let strip = Rect::new(0.0, 0.0, 28.0, 200.0);
        let gap = ui.theme.metrics.gap;
        let second = to(10.0, 28.0 + gap + 10.0);
        frame(&mut stage, &mut ui, &[second, button(true)], |f| {
            f.tabs(strip, &mut tab, &[icons.object, icons.material]);
        });
        assert_eq!(tab, 1);
    }

    #[test]
    fn dragging_a_border_moves_its_split() {
        let (mut stage, mut ui) = setup();
        let mut areas = crate::Areas::split(
            crate::Split::Across,
            0.5,
            crate::Areas::area(0),
            crate::Areas::area(1),
        );
        let screen = Rect::new(0.0, 0.0, 402.0, 300.0);
        let mut boxes = Vec::new();
        let mut run =
            |stage: &mut Stage<u8>, ui: &mut Ui, ev: &[InputEvent], a: &mut crate::Areas| {
                for e in ev {
                    stage.devices.apply(e);
                }
                let mut f = ui.frame(stage);
                boxes = f.areas(a, screen).into_iter().map(|p| p.r).collect();
                f.finish();
                stage.end_tick();
                stage.clear_draws();
                boxes.clone()
            };
        let b = run(&mut stage, &mut ui, &[], &mut areas);
        assert_eq!(b[0].w, 200.0);
        let gap = ui.theme.metrics.area_gap;
        run(
            &mut stage,
            &mut ui,
            &[to(201.0, 100.0), button(true)],
            &mut areas,
        );
        let b = run(&mut stage, &mut ui, &[to(101.0, 100.0)], &mut areas);
        // The border's gap centres on the pointer.
        assert!(
            (b[0].x + b[0].w + gap * 0.5 - 101.0).abs() < 1.0,
            "{:?}",
            b[0]
        );
        // No further than leaves the other area room for two headers.
        let b = run(&mut stage, &mut ui, &[to(399.0, 100.0)], &mut areas);
        let least = ui.theme.metrics.area_header * 2.0;
        assert!(b[1].w >= least - 1.0, "{:?}", b[1]);
    }

    #[test]
    fn a_header_menu_splits_and_closes_areas() {
        let (mut stage, mut ui) = setup();
        let mut areas = crate::Areas::area(0);
        let kinds = ["View", "Log"];
        let screen = Rect::new(0.0, 0.0, 400.0, 300.0);
        let right = |down: bool| {
            InputEvent::mouse(PointerChange::Button {
                button: MouseButton::Right,
                down,
            })
        };
        let run = |stage: &mut Stage<u8>, ui: &mut Ui, ev: &[InputEvent], a: &mut crate::Areas| {
            for e in ev {
                stage.devices.apply(e);
            }
            let mut f = ui.frame(stage);
            for placed in f.areas(a, screen) {
                f.editor_area(a, &placed, &kinds);
            }
            f.finish();
            stage.end_tick();
            stage.clear_draws();
        };
        let m = ui.theme.metrics;
        // Right-click the header, then click the fourth row: split down.
        let header = to(100.0, m.area_header * 0.5);
        run(
            &mut stage,
            &mut ui,
            &[header, right(true), right(false)],
            &mut areas,
        );
        let list = ui.menu.as_ref().map(|m| m.list).expect("open");
        let row = |i| {
            let r = widgets::menu_row(list, i, m.row, m.gap);
            to(r.x + 5.0, r.y + 5.0)
        };
        run(
            &mut stage,
            &mut ui,
            &[row(3), button(true), button(false)],
            &mut areas,
        );
        assert_eq!(areas.to_text(), "down 0.5000 (area 0) (area 0)");
        // The lower one shows the log, then closes.
        let lower = || to(100.0, 151.0 + m.area_header * 0.5);
        run(
            &mut stage,
            &mut ui,
            &[lower(), right(true), right(false)],
            &mut areas,
        );
        let list = ui.menu.as_ref().map(|m| m.list).expect("open");
        let row = |i| {
            let r = widgets::menu_row(list, i, m.row, m.gap);
            to(r.x + 5.0, r.y + 5.0)
        };
        run(
            &mut stage,
            &mut ui,
            &[row(1), button(true), button(false)],
            &mut areas,
        );
        assert_eq!(areas.to_text(), "down 0.5000 (area 0) (area 1)");
        run(
            &mut stage,
            &mut ui,
            &[lower(), right(true), right(false)],
            &mut areas,
        );
        let list = ui.menu.as_ref().map(|m| m.list).expect("open");
        let close = widgets::menu_row(list, 4, m.row, m.gap);
        let at = to(close.x + 5.0, close.y + 5.0);
        run(
            &mut stage,
            &mut ui,
            &[at, button(true), button(false)],
            &mut areas,
        );
        assert_eq!(areas, crate::Areas::area(0));
    }

    #[test]
    fn the_dots_open_and_close_an_areas_menu() {
        let (mut stage, mut ui) = setup();
        let mut areas = crate::Areas::area(0);
        let screen = Rect::new(0.0, 0.0, 400.0, 300.0);
        let run = |stage: &mut Stage<u8>, ui: &mut Ui, ev: &[InputEvent], a: &mut crate::Areas| {
            frame_areas(stage, ui, ev, a, screen);
        };
        let h = ui.theme.metrics.area_header;
        // The dots sit at the header's right end.
        let dots = to(400.0 - 4.0 - (h - 6.0) * 0.5, h * 0.5);
        run(
            &mut stage,
            &mut ui,
            &[dots, button(true), button(false)],
            &mut areas,
        );
        let list = ui.menu.as_ref().map(|m| m.list).expect("open");
        assert!(list.y > h * 0.5 && list.right() <= 400.0, "{list:?}");
        run(
            &mut stage,
            &mut ui,
            &[button(true), button(false)],
            &mut areas,
        );
        assert!(ui.menu.is_none(), "a second click closes it");
    }

    #[test]
    fn an_area_dragged_by_its_header_swaps_or_stays() {
        let (mut stage, mut ui) = setup();
        let two = || {
            crate::Areas::split(
                crate::Split::Across,
                0.5,
                crate::Areas::area(0),
                crate::Areas::area(1),
            )
        };
        let screen = Rect::new(0.0, 0.0, 402.0, 300.0);
        let run = |stage: &mut Stage<u8>, ui: &mut Ui, ev: &[InputEvent], a: &mut crate::Areas| {
            frame_areas(stage, ui, ev, a, screen);
        };
        let h = ui.theme.metrics.area_header;
        let header = to(40.0, h * 0.5);
        // Onto the other's middle: they change places.
        let mut areas = two();
        run(
            &mut stage,
            &mut ui,
            &[header.clone(), button(true)],
            &mut areas,
        );
        run(&mut stage, &mut ui, &[to(150.0, 100.0)], &mut areas);
        run(&mut stage, &mut ui, &[to(300.0, 150.0)], &mut areas);
        run(&mut stage, &mut ui, &[button(false)], &mut areas);
        assert_eq!(areas.to_text(), "across 0.5000 (area 1) (area 0)");
        // Escape lets go without moving it.
        let mut areas = two();
        run(&mut stage, &mut ui, &[header, button(true)], &mut areas);
        run(&mut stage, &mut ui, &[to(300.0, 150.0)], &mut areas);
        run(&mut stage, &mut ui, &key(Key::Escape), &mut areas);
        run(&mut stage, &mut ui, &[button(false)], &mut areas);
        assert_eq!(areas, two());
    }

    /// What a frame of a test menu bar picked.
    #[derive(Default, Debug, PartialEq)]
    struct Picked {
        save: bool,
        quit: bool,
        recent: Option<usize>,
        edit_open: bool,
    }

    /// File (Save greyed, Quit, Recent > three) and Edit, along the top.
    fn bar_frame(stage: &mut Stage<u8>, ui: &mut Ui, ev: &[InputEvent], grid: &mut bool) -> Picked {
        let mut got = Picked::default();
        frame(stage, ui, ev, |f| {
            f.begin_menu_bar(Rect::new(0.0, 300.0, 300.0, 28.0));
            if f.begin_menu("File") {
                got.save = f.menu_item("Save", "Ctrl+S", false);
                got.quit = f.menu_item("Quit", "Ctrl+Q", true);
                f.menu_separator();
                f.menu_check("Grid", grid);
                if f.begin_submenu("Recent") {
                    for i in 0..3 {
                        if f.menu_item(&format!("File {i}"), "", true) {
                            got.recent = Some(i);
                        }
                    }
                    f.end_menu();
                }
                f.end_menu();
            }
            got.edit_open = f.begin_menu("Edit");
            if got.edit_open {
                f.menu_item("Undo", "", true);
                f.end_menu();
            }
            f.end_menu_bar();
        });
        got
    }

    #[test]
    fn a_menu_bar_opens_picks_and_closes() {
        let (mut stage, mut ui) = setup();
        let mut grid = false;
        let m = ui.theme.metrics;
        let file = to(m.gap + 10.0, 314.0);
        let click = [button(true), button(false)];
        let at = |row: f32| to(30.0, 300.0 + 26.0 + 2.0 + m.gap + row * m.row + m.row * 0.5);
        // Open File by a click on its title.
        bar_frame(
            &mut stage,
            &mut ui,
            &[file.clone(), button(true), button(false)],
            &mut grid,
        );
        assert_eq!(ui.bar_open.len(), 1);
        // Save is greyed: a click does nothing and the menu stays.
        let got = bar_frame(
            &mut stage,
            &mut ui,
            &[at(0.0), click[0].clone(), click[1].clone()],
            &mut grid,
        );
        assert!(!got.save && ui.bar_open.len() == 1);
        // Grid, past Quit and the separator, ticks and closes the menu.
        let grid_y = to(
            30.0,
            300.0 + 28.0 + m.gap + m.row * 2.0 + m.gap * 2.0 + m.row * 0.5,
        );
        bar_frame(
            &mut stage,
            &mut ui,
            &[grid_y, click[0].clone(), click[1].clone()],
            &mut grid,
        );
        assert!(grid && ui.bar_open.is_empty());
        // Opened again, moving onto Edit's title switches to Edit.
        bar_frame(
            &mut stage,
            &mut ui,
            &[file, button(true), button(false)],
            &mut grid,
        );
        let edit_x = m.gap + ui_text_width(&mut stage, &ui, "File") + m.pad * 2.0 + 10.0;
        let got = bar_frame(&mut stage, &mut ui, &[to(edit_x, 314.0)], &mut grid);
        assert!(got.edit_open);
        // Escape closes everything.
        bar_frame(&mut stage, &mut ui, &key(Key::Escape), &mut grid);
        assert!(ui.bar_open.is_empty());
    }

    #[test]
    fn a_submenu_opens_on_hover_and_picks() {
        let (mut stage, mut ui) = setup();
        let mut grid = false;
        let m = ui.theme.metrics;
        let file = to(m.gap + 10.0, 314.0);
        bar_frame(
            &mut stage,
            &mut ui,
            &[file, button(true), button(false)],
            &mut grid,
        );
        // Recent's row: past Save, Quit, the separator and Grid.
        let recent_y = 300.0 + 28.0 + m.gap + m.row * 3.0 + m.gap * 2.0 + m.row * 0.5;
        bar_frame(&mut stage, &mut ui, &[to(30.0, recent_y)], &mut grid);
        assert_eq!(ui.bar_open.len(), 2, "the submenu opened");
        // Its second entry, a row below its first beside Recent.
        // Menus close from the inside out, so the submenu's box comes first.
        let sub = *ui.menu_boxes.first().expect("its box");
        let second = to(sub.x + 20.0, sub.y + m.gap + m.row * 1.5);
        let got = bar_frame(
            &mut stage,
            &mut ui,
            &[second, button(true), button(false)],
            &mut grid,
        );
        assert_eq!(got.recent, Some(1));
        assert!(ui.bar_open.is_empty());
    }

    #[test]
    fn a_scroll_stops_at_its_ends_and_hides_what_it_scrolls_past() {
        let (mut stage, mut ui) = setup();
        let view = Rect::new(0.0, 0.0, 300.0, 100.0);
        let mut hits = 0;
        let run = |stage: &mut Stage<u8>, ui: &mut Ui, ev: &[InputEvent], hits: &mut i32| {
            for e in ev {
                stage.devices.apply(e);
            }
            let mut f = ui.frame(stage);
            f.begin_scroll("list", view);
            for i in 0..20 {
                if f.button(&format!("Row {i}")) {
                    *hits += 1;
                }
            }
            f.end_scroll();
            f.finish();
            stage.end_tick();
            stage.clear_draws();
        };
        let scroll = |dy: f32| InputEvent::mouse(PointerChange::Scroll { dx: 0.0, dy });
        run(&mut stage, &mut ui, &[], &mut hits);
        run(
            &mut stage,
            &mut ui,
            &[to(100.0, 50.0), scroll(-5.0)],
            &mut hits,
        );
        let st = *ui.scrolls.values().next().unwrap();
        assert_eq!(st.offset, 0.0, "not above the top");
        run(&mut stage, &mut ui, &[scroll(1000.0)], &mut hits);
        let st = *ui.scrolls.values().next().unwrap();
        assert!(
            (st.offset - (st.content - view.h)).abs() < 0.5,
            "not past the end"
        );
        // A row scrolled out of view, below the box, can't be clicked.
        // Buttons sit in the field column, right of the label's share.
        run(
            &mut stage,
            &mut ui,
            &[to(200.0, 150.0), button(true), button(false)],
            &mut hits,
        );
        assert_eq!(hits, 0);
        run(
            &mut stage,
            &mut ui,
            &[to(200.0, 50.0), button(true), button(false)],
            &mut hits,
        );
        assert_eq!(hits, 1);
    }

    #[test]
    fn a_widget_not_drawn_lets_go_of_the_pointer() {
        let (mut stage, mut ui) = setup();
        frame(
            &mut stage,
            &mut ui,
            &[to(FIELD.0, FIELD.1), button(true)],
            |f| {
                f.button("Gone");
            },
        );
        assert!(ui.active.is_some());
        frame(&mut stage, &mut ui, &[], |_| {});
        assert!(ui.active.is_none());
    }
}
