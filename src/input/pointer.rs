//! Pointers: everything that has a position, told apart by where it comes
//! from.
//!
//! A mouse, a finger on a screen and a gamepad's own cursor all point, so
//! all three are a [`Pointer`]. Its [`Origin`] is its identity, and is also
//! what says whose it is: a pad's cursor belongs to whoever reads that pad.
//! One pointer is the primary, which is what a menu follows, so an app that
//! only ever asks for "the pointer" works with a mouse or a finger alike.

use super::pad::MAX_PADS;

/// A mouse button. A finger holds [`MouseButton::Left`] while it touches.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum MouseButton {
    Left,
    Right,
    Middle,
    Back,
    Forward,
}

pub const ALL_MOUSE_BUTTONS: &[MouseButton] = &[
    MouseButton::Left,
    MouseButton::Right,
    MouseButton::Middle,
    MouseButton::Back,
    MouseButton::Forward,
];

impl MouseButton {
    fn bit(self) -> u8 {
        1 << self as u8
    }

    pub fn name(self) -> String {
        format!("{self:?}")
    }

    pub fn from_name(name: &str) -> Option<MouseButton> {
        ALL_MOUSE_BUTTONS
            .iter()
            .copied()
            .find(|b| b.name().eq_ignore_ascii_case(name))
    }
}

/// Which half of a gamepad: a pad held as two halves has a cursor on each.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum Side {
    Left,
    Right,
}

impl Side {
    pub fn name(self) -> &'static str {
        match self {
            Side::Left => "left",
            Side::Right => "right",
        }
    }

    pub fn from_name(name: &str) -> Option<Side> {
        [Side::Left, Side::Right]
            .into_iter()
            .find(|s| s.name().eq_ignore_ascii_case(name))
    }
}

/// Where a pointer comes from, which is also what tells it from the others.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Origin {
    /// A mouse on the desk, numbered from 0. The first is the desktop's own
    /// pointer; more arrive only where the desktop tells its mice apart.
    Mouse(usize),
    /// A finger on a touch screen, by the number it keeps while it touches.
    Touch(u32),
    /// A gamepad's own cursor, from a sensor on that half of the pad.
    Pad { slot: usize, side: Side },
}

impl Origin {
    /// The desktop's own pointer.
    pub const MOUSE: Origin = Origin::Mouse(0);

    /// Whether Stage keeps this pointer's place: a pad's cursor and a
    /// further mouse say only how far they moved, where the desktop's
    /// pointer and a finger say where they are.
    pub fn kept(self) -> bool {
        matches!(self, Origin::Pad { .. } | Origin::Mouse(1..))
    }
}

/// One change to a pointer.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum PointerChange {
    /// It moved to a point in app pixels.
    Move {
        x: f32,
        y: f32,
    },
    /// It moved by this much, in app pixels, without a place to move to: a
    /// mouse whose pointer is held still (see
    /// [`Engine::lock_pointer`](crate::Engine::lock_pointer)), or a pad's
    /// cursor.
    Motion {
        dx: f32,
        dy: f32,
    },
    Button {
        button: MouseButton,
        down: bool,
    },
    /// Positive `dy` scrolls down, positive `dx` right.
    Scroll {
        dx: f32,
        dy: f32,
    },
    /// Two fingers moved on a touchpad, in app pixels. The same movement
    /// also arrives as a [`Scroll`](Self::Scroll), for what scrolls either
    /// way.
    Swipe {
        dx: f32,
        dy: f32,
    },
    /// A touchpad pinch: `scale` is how much it grew, 1.1 being a tenth
    /// larger.
    Pinch {
        scale: f32,
    },
    /// It came onto the window, or left it. One that left keeps its last
    /// place, which nothing else tells apart from resting there.
    Over(bool),
    /// It is no more: a finger lifted, or a device unplugged. It lasts the
    /// tick out, so its release is seen.
    Gone,
}

/// A pointer, in app pixels, y down.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Pointer {
    pub origin: Origin,
    /// The surface it is on: its place is in that surface's app pixels.
    pub surface: crate::SurfaceId,
    pub x: f32,
    pub y: f32,
    /// Whether it is over the window. A mouse that has left keeps the
    /// place it left from, so what lights up under a pointer checks this.
    pub over: bool,
    held: u8,
    pressed: u8,
    released: u8,
    /// Scrolled this tick.
    pub scroll: (f32, f32),
    /// Two fingers moved on a touchpad this tick, in app pixels: a pan in
    /// an editor. Zero for a wheel, whose turns are only in `scroll`.
    pub swipe: (f32, f32),
    /// How much a touchpad pinch grew this tick, less one: 0.1 is a tenth
    /// larger, and 0 no pinch.
    pub pinch: f32,
    /// Moved this tick, in app pixels: what a drag follows, since it keeps
    /// counting while the pointer is held still.
    pub motion: (f32, f32),
    /// Whether a position has arrived yet, so the first isn't a leap from
    /// the corner.
    placed: bool,
    /// Removed when this tick ends.
    gone: bool,
}

impl Pointer {
    fn new(origin: Origin) -> Pointer {
        Pointer {
            origin,
            surface: crate::SurfaceId::MAIN,
            x: 0.0,
            y: 0.0,
            over: true,
            held: 0,
            pressed: 0,
            released: 0,
            scroll: (0.0, 0.0),
            swipe: (0.0, 0.0),
            pinch: 0.0,
            motion: (0.0, 0.0),
            placed: false,
            gone: false,
        }
    }

    /// Held, or clicked since the previous tick.
    pub fn down(&self, b: MouseButton) -> bool {
        (self.held | self.pressed) & b.bit() != 0
    }

    pub fn pressed(&self, b: MouseButton) -> bool {
        self.pressed & b.bit() != 0
    }

    pub fn released(&self, b: MouseButton) -> bool {
        self.released & b.bit() != 0
    }

    /// Whether this is a pad's cursor: one a game reads on purpose, and
    /// never the primary.
    pub fn of_pad(&self) -> bool {
        matches!(self.origin, Origin::Pad { .. })
    }

    fn end_tick(&mut self) {
        self.pressed = 0;
        self.released = 0;
        self.scroll = (0.0, 0.0);
        self.swipe = (0.0, 0.0);
        self.pinch = 0.0;
        self.motion = (0.0, 0.0);
    }

    fn let_go(&mut self) {
        self.released |= self.held;
        self.held = 0;
    }
}

/// Every pointer, as of this tick. The desktop's own is always among them.
#[derive(Clone, Debug)]
pub struct Pointers {
    list: Vec<Pointer>,
    primary: Origin,
    /// The app's space, which a pad's cursor stays inside. Zero leaves it
    /// free.
    pub bounds: (f32, f32),
    /// How far each slot's cursors move for the motion their pad reports:
    /// the speed its player chose.
    pub pad_speed: [f32; MAX_PADS],
}

impl Default for Pointers {
    fn default() -> Pointers {
        Pointers {
            list: vec![Pointer::new(Origin::MOUSE)],
            primary: Origin::MOUSE,
            bounds: (0.0, 0.0),
            pad_speed: [1.0; MAX_PADS],
        }
    }
}

impl Pointers {
    /// The pointer a menu follows: the mouse or finger that pressed last.
    pub fn primary(&self) -> &Pointer {
        self.get(self.primary).unwrap_or(&self.list[0])
    }

    /// The desktop's own pointer, whoever leads.
    pub fn mouse(&self) -> &Pointer {
        &self.list[0]
    }

    pub fn get(&self, origin: Origin) -> Option<&Pointer> {
        self.list.iter().find(|p| p.origin == origin)
    }

    /// Every pointer there is this tick, the desktop's own first.
    pub fn all(&self) -> &[Pointer] {
        &self.list
    }

    /// Put a pointer somewhere, such as a pad's cursor at the start of a
    /// turn. It doesn't count as motion.
    pub fn place(&mut self, origin: Origin, x: f32, y: f32) {
        let p = self.entry(origin);
        (p.x, p.y, p.placed) = (x, y, true);
    }

    /// Say which surface a pointer is on, as it enters a window or a
    /// finger lands: what it reports next is in that surface's pixels.
    pub fn put_on(&mut self, origin: Origin, surface: crate::SurfaceId) {
        self.entry(origin).surface = surface;
    }

    fn entry(&mut self, origin: Origin) -> &mut Pointer {
        let i = match self.list.iter().position(|p| p.origin == origin) {
            Some(i) => i,
            None => {
                let mut p = Pointer::new(origin);
                // It reports only how far it moves, so it starts mid-app.
                if origin.kept() {
                    (p.x, p.y) = (self.bounds.0 / 2.0, self.bounds.1 / 2.0);
                    p.placed = true;
                }
                self.list.push(p);
                self.list.len() - 1
            }
        };
        &mut self.list[i]
    }

    /// Returns whether a button went down, for the last device used.
    pub(super) fn apply(&mut self, origin: Origin, change: &PointerChange) -> bool {
        if matches!(change, PointerChange::Gone) && self.get(origin).is_none() {
            return false;
        }
        let (bounds, speed) = (self.bounds, self.pad_speed);
        let free = self.primary().held == 0;
        let p = self.entry(origin);
        match *change {
            PointerChange::Move { x, y } => {
                if p.placed {
                    p.motion.0 += x - p.x;
                    p.motion.1 += y - p.y;
                }
                (p.x, p.y, p.placed) = (x, y, true);
                p.over = true;
            }
            PointerChange::Motion { dx, dy } => {
                // The desktop's own pointer is placed by the desktop; this
                // is its motion while held still.
                if !origin.kept() {
                    p.motion.0 += dx;
                    p.motion.1 += dy;
                    return false;
                }
                let s = match origin {
                    Origin::Pad { slot, .. } => speed.get(slot).copied().unwrap_or(1.0),
                    _ => 1.0,
                };
                p.motion.0 += dx * s;
                p.motion.1 += dy * s;
                p.x += dx * s;
                p.y += dy * s;
                if bounds.0 > 0.0 && bounds.1 > 0.0 {
                    p.x = p.x.clamp(0.0, bounds.0);
                    p.y = p.y.clamp(0.0, bounds.1);
                }
            }
            PointerChange::Button { button, down } => {
                let bit = button.bit();
                if down {
                    if p.held & bit == 0 {
                        p.pressed |= bit;
                    }
                    p.held |= bit;
                    // A press takes the lead, unless the leader is mid-drag.
                    if free && !p.of_pad() {
                        self.primary = origin;
                    }
                } else if p.held & bit != 0 {
                    p.held &= !bit;
                    p.released |= bit;
                }
                return true;
            }
            PointerChange::Scroll { dx, dy } => {
                p.scroll.0 += dx;
                p.scroll.1 += dy;
            }
            PointerChange::Swipe { dx, dy } => {
                p.swipe.0 += dx;
                p.swipe.1 += dy;
            }
            PointerChange::Pinch { scale } => p.pinch = (1.0 + p.pinch) * scale - 1.0,
            PointerChange::Over(over) => p.over = over,
            PointerChange::Gone => {
                p.let_go();
                // The desktop's own pointer is always there.
                p.gone = origin != Origin::MOUSE;
            }
        }
        false
    }

    /// A pad left: its cursors go with it.
    pub(super) fn drop_pad(&mut self, slot: usize) {
        for p in &mut self.list {
            if matches!(p.origin, Origin::Pad { slot: s, .. } if s == slot) {
                p.let_go();
                p.gone = true;
            }
        }
    }

    pub(super) fn end_tick(&mut self) {
        self.list.retain(|p| !p.gone);
        for p in &mut self.list {
            p.end_tick();
        }
        if self.get(self.primary).is_none() {
            self.primary = Origin::MOUSE;
        }
    }

    pub(super) fn let_go(&mut self) {
        for p in &mut self.list {
            p.let_go();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const LEFT: MouseButton = MouseButton::Left;

    fn press(down: bool) -> PointerChange {
        PointerChange::Button { button: LEFT, down }
    }

    /// A finger coming down, as a platform reports it.
    fn touch(p: &mut Pointers, finger: u32, x: f32, y: f32) {
        p.apply(Origin::Touch(finger), &PointerChange::Move { x, y });
        p.apply(Origin::Touch(finger), &press(true));
    }

    fn lift(p: &mut Pointers, finger: u32) {
        p.apply(Origin::Touch(finger), &press(false));
        p.apply(Origin::Touch(finger), &PointerChange::Gone);
    }

    #[test]
    fn motion_counts_moves_and_held_still_motion() {
        let mut p = Pointers::default();
        let m = Origin::MOUSE;
        p.apply(m, &PointerChange::Move { x: 100.0, y: 50.0 });
        assert_eq!(
            p.primary().motion,
            (0.0, 0.0),
            "the first place isn't a move"
        );
        p.apply(m, &PointerChange::Move { x: 110.0, y: 45.0 });
        p.apply(m, &PointerChange::Motion { dx: 3.0, dy: 1.0 });
        assert_eq!(p.primary().motion, (13.0, -4.0));
        assert_eq!((p.primary().x, p.primary().y), (110.0, 45.0));
        p.end_tick();
        assert_eq!(p.primary().motion, (0.0, 0.0));
    }

    #[test]
    fn pinches_multiply_and_swipes_add_until_the_tick_ends() {
        let mut p = Pointers::default();
        let m = Origin::MOUSE;
        p.apply(m, &PointerChange::Pinch { scale: 1.25 });
        p.apply(m, &PointerChange::Pinch { scale: 1.2 });
        p.apply(m, &PointerChange::Swipe { dx: 3.0, dy: 1.0 });
        p.apply(m, &PointerChange::Swipe { dx: 2.0, dy: -4.0 });
        assert!((p.primary().pinch - 0.5).abs() < 1e-6);
        assert_eq!(p.primary().swipe, (5.0, -3.0));
        assert_eq!(p.primary().scroll, (0.0, 0.0));
        p.end_tick();
        assert_eq!((p.primary().pinch, p.primary().swipe), (0.0, (0.0, 0.0)));
    }

    #[test]
    fn a_finger_leads_while_it_touches_then_the_mouse_again() {
        let mut p = Pointers::default();
        p.apply(Origin::MOUSE, &PointerChange::Move { x: 5.0, y: 5.0 });
        touch(&mut p, 3, 40.0, 60.0);
        let lead = *p.primary();
        assert_eq!(lead.origin, Origin::Touch(3));
        assert_eq!((lead.x, lead.y), (40.0, 60.0));
        assert!(lead.pressed(LEFT) && lead.down(LEFT));
        p.end_tick();
        lift(&mut p, 3);
        assert!(p.primary().released(LEFT), "the lift lasts its tick");
        p.end_tick();
        assert_eq!(p.primary().origin, Origin::MOUSE);
        assert_eq!(p.all().len(), 1, "a lifted finger is forgotten");
    }

    #[test]
    fn a_tap_within_one_tick_is_a_press_and_a_release() {
        let mut p = Pointers::default();
        touch(&mut p, 0, 10.0, 10.0);
        lift(&mut p, 0);
        let tap = p.primary();
        assert!(tap.pressed(LEFT) && tap.released(LEFT));
        p.end_tick();
        assert_eq!(p.all().len(), 1);
    }

    #[test]
    fn a_second_finger_does_not_take_a_drag() {
        let mut p = Pointers::default();
        touch(&mut p, 0, 10.0, 10.0);
        touch(&mut p, 1, 90.0, 90.0);
        assert_eq!(p.primary().origin, Origin::Touch(0));
        assert_eq!(p.all().len(), 3);
        p.end_tick();
        lift(&mut p, 0);
        p.end_tick();
        // The second finger is still down, but leads only once it presses.
        assert_eq!(p.primary().origin, Origin::MOUSE);
        assert!(p.get(Origin::Touch(1)).unwrap().down(LEFT));
    }

    #[test]
    fn a_mouse_that_left_keeps_its_place_and_says_it_is_not_over() {
        let mut p = Pointers::default();
        let m = Origin::MOUSE;
        assert!(p.mouse().over);
        p.apply(m, &PointerChange::Move { x: 40.0, y: 30.0 });
        p.apply(m, &PointerChange::Over(false));
        assert!(!p.mouse().over);
        assert_eq!((p.mouse().x, p.mouse().y), (40.0, 30.0));
        // Moving again means it is back.
        p.apply(m, &PointerChange::Move { x: 41.0, y: 30.0 });
        assert!(p.mouse().over);
    }

    #[test]
    fn a_pads_cursor_moves_at_its_speed_inside_the_app_and_never_leads() {
        let mut p = Pointers {
            bounds: (200.0, 100.0),
            ..Pointers::default()
        };
        p.pad_speed[2] = 2.0;
        let cursor = Origin::Pad {
            slot: 2,
            side: Side::Right,
        };
        p.apply(cursor, &PointerChange::Motion { dx: 10.0, dy: -5.0 });
        let c = *p.get(cursor).unwrap();
        assert_eq!((c.x, c.y), (120.0, 40.0), "from the middle, doubled");
        assert_eq!(c.motion, (20.0, -10.0));
        p.apply(
            cursor,
            &PointerChange::Motion {
                dx: 500.0,
                dy: 500.0,
            },
        );
        let c = *p.get(cursor).unwrap();
        assert_eq!((c.x, c.y), (200.0, 100.0));
        p.apply(cursor, &press(true));
        assert_eq!(p.primary().origin, Origin::MOUSE);
        p.place(cursor, 1.0, 2.0);
        assert_eq!(p.get(cursor).unwrap().x, 1.0);
        p.drop_pad(2);
        assert!(p.get(cursor).unwrap().released(LEFT));
        p.end_tick();
        assert!(p.get(cursor).is_none());
    }

    #[test]
    fn a_further_mouse_is_kept_a_place_and_can_lead() {
        let mut p = Pointers {
            bounds: (200.0, 100.0),
            ..Pointers::default()
        };
        let second = Origin::Mouse(1);
        p.apply(
            second,
            &PointerChange::Motion {
                dx: -30.0,
                dy: 10.0,
            },
        );
        let m = *p.get(second).unwrap();
        assert_eq!((m.x, m.y), (70.0, 60.0));
        p.apply(second, &press(true));
        assert_eq!(p.primary().origin, second);
        p.apply(second, &PointerChange::Gone);
        p.end_tick();
        assert_eq!(p.primary().origin, Origin::MOUSE);
        // The desktop's own never goes.
        p.apply(Origin::MOUSE, &PointerChange::Gone);
        p.end_tick();
        assert_eq!(p.all().len(), 1);
    }
}
