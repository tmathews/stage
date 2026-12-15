//! Each mouse of the seat on its own, through an experimental Wayland
//! protocol (`vendor/kallos-protocols/wayland/kallos-pointers-v1.xml`), when
//! the compositor offers it.
//!
//! A seat's one pointer sums every mouse, which is wrong for two people at
//! one screen. With this the window is given each mouse apart. The first
//! stays the seat's pointer, read as it always was; the others arrive here
//! as how far they moved, and Stage keeps a place for each.
//!
//! Without the protocol there is one mouse, and nothing else changes.

use wayland_client::{delegate_noop, Connection, Dispatch, QueueHandle, WEnum};

use super::Platform;
use crate::input::{MouseButton, PointerChange};

/// The client code, generated from the XML.
#[allow(dead_code, non_camel_case_types, unused_unsafe, unused_variables)]
#[allow(non_upper_case_globals, non_snake_case, unused_imports, missing_docs)]
#[allow(clippy::all)]
mod protocol {
    use wayland_client;
    use wayland_client::protocol::*;

    pub mod __interfaces {
        use wayland_client::protocol::__interfaces::*;
        wayland_scanner::generate_interfaces!("vendor/kallos-protocols/wayland/kallos-pointers-v1.xml");
    }
    use self::__interfaces::*;

    wayland_scanner::generate_client_code!("vendor/kallos-protocols/wayland/kallos-pointers-v1.xml");
}

use protocol::{
    kallos_pointer_v1 as pointer_v1, kallos_pointers_listener_v1 as listener_v1,
    kallos_pointers_manager_v1 as manager_v1, kallos_pointers_seat_v1 as seat_v1,
};

pub(super) type Manager = manager_v1::KallosPointersManagerV1;
type Seat = seat_v1::KallosPointersSeatV1;
type Listener = listener_v1::KallosPointersListenerV1;
type Object = pointer_v1::KallosPointerV1;

/// One mouse's state, apart from the object the compositor names it by.
#[derive(Default)]
struct Mouse {
    /// The compositor's number, from 1; 0 until it says.
    number: u32,
    /// Buttons down, to let go of on leave.
    down: Vec<MouseButton>,
    /// A frame's changes, sent when it ends.
    pending: Vec<PointerChange>,
}

impl Mouse {
    /// Which of Stage's mice this is: the compositor's number less one.
    /// The first is the seat's own pointer, read elsewhere, so it has none.
    fn index(&self) -> Option<usize> {
        (self.number as usize).checked_sub(1).filter(|n| *n > 0)
    }

    fn button(&mut self, code: u32, down: bool) {
        let Some(button) = button(code) else {
            return;
        };
        if self.down.contains(&button) == down {
            return;
        }
        if down {
            self.down.push(button);
        } else {
            self.down.retain(|b| *b != button);
        }
        self.pending.push(PointerChange::Button { button, down });
    }

    /// Ends a frame: its changes go out under the mouse's number.
    fn frame(&mut self, out: &mut Vec<(usize, PointerChange)>) {
        match self.index() {
            Some(n) => out.extend(self.pending.drain(..).map(|c| (n, c))),
            None => self.pending.clear(),
        }
    }

    /// Lets go of every button, as the protocol has it on leave.
    fn let_go(&mut self, out: &mut Vec<(usize, PointerChange)>) {
        for button in std::mem::take(&mut self.down) {
            self.pending.push(PointerChange::Button {
                button,
                down: false,
            });
        }
        self.frame(out);
    }
}

/// A button by its Linux event code, as `wl_pointer` names them too.
fn button(code: u32) -> Option<MouseButton> {
    Some(match code {
        0x110 => MouseButton::Left,
        0x111 => MouseButton::Right,
        0x112 => MouseButton::Middle,
        0x113 => MouseButton::Back,
        0x114 => MouseButton::Forward,
        _ => return None,
    })
}

/// The seat's mice, through the protocol.
pub(super) struct Mice {
    _manager: Manager,
    _seat: Seat,
    _listener: Listener,
    entries: Vec<(Object, Mouse)>,
    changes: Vec<(usize, PointerChange)>,
}

impl Mice {
    /// Asks for the seat's mice, and for the window to be given them apart.
    pub(super) fn new(
        manager: Manager,
        seat: &super::wl_seat::WlSeat,
        surface: &super::wl_surface::WlSurface,
        qh: &QueueHandle<Platform>,
    ) -> Mice {
        let mice = manager.get_seat(seat, qh, ());
        let listener = mice.listen(surface, qh, ());
        Mice {
            _manager: manager,
            _seat: mice,
            _listener: listener,
            entries: Vec::new(),
            changes: Vec::new(),
        }
    }
}

impl Platform {
    /// What the mice beyond the first did since the last call: each by its
    /// number from 1, with motion in the surface's logical pixels.
    pub fn take_mice(&mut self) -> Vec<(usize, PointerChange)> {
        self.mice
            .as_mut()
            .map_or_else(Vec::new, |m| std::mem::take(&mut m.changes))
    }
}

impl Dispatch<Seat, ()> for Platform {
    fn event(
        state: &mut Self,
        _: &Seat,
        event: seat_v1::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        let seat_v1::Event::Pointer { id } = event;
        if let Some(m) = state.mice.as_mut() {
            m.entries.push((id, Mouse::default()));
        }
    }

    wayland_client::event_created_child!(Platform, Seat, [
        seat_v1::EVT_POINTER_OPCODE => (Object, ()),
    ]);
}

impl Dispatch<Object, ()> for Platform {
    fn event(
        state: &mut Self,
        object: &Object,
        event: pointer_v1::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        use pointer_v1::Event;
        let Some(m) = state.mice.as_mut() else {
            return;
        };
        let Some(i) = m.entries.iter().position(|(o, _)| o == object) else {
            return;
        };
        let mouse = &mut m.entries[i].1;
        match event {
            Event::Number { number } => {
                // Renumbered: the mouse it was is gone, as far as the app
                // can tell, and another has come.
                mouse.let_go(&mut m.changes);
                if let Some(n) = mouse.index() {
                    m.changes.push((n, PointerChange::Gone));
                }
                mouse.number = number;
            }
            Event::Removed => {
                let (object, mut mouse) = m.entries.remove(i);
                mouse.let_go(&mut m.changes);
                if let Some(n) = mouse.index() {
                    m.changes.push((n, PointerChange::Gone));
                }
                object.destroy();
            }
            Event::Leave { .. } => mouse.let_go(&mut m.changes),
            Event::Motion { dx, dy } => mouse.pending.push(PointerChange::Motion {
                dx: dx as f32,
                dy: dy as f32,
            }),
            Event::Button {
                button: code,
                state,
                ..
            } => {
                let down = matches!(state, WEnum::Value(pointer_v1::ButtonState::Pressed));
                mouse.button(code, down);
            }
            Event::Axis { axis, value } => {
                // A wheel notch is about ten units; Stage scrolls in notches.
                let v = (value / 10.0) as f32;
                let (dx, dy) = match axis {
                    WEnum::Value(pointer_v1::Axis::HorizontalScroll) => (v, 0.0),
                    _ => (0.0, v),
                };
                mouse.pending.push(PointerChange::Scroll { dx, dy });
            }
            Event::Frame { .. } => mouse.frame(&mut m.changes),
            // Its name and identity, and coming into the window, which
            // needs nothing done.
            _ => {}
        }
    }
}

delegate_noop!(Platform: ignore Manager);
delegate_noop!(Platform: ignore Listener);

#[cfg(test)]
mod tests {
    use super::*;

    fn press(button: MouseButton, down: bool) -> PointerChange {
        PointerChange::Button { button, down }
    }

    #[test]
    fn the_first_mouse_is_the_seats_and_says_nothing_here() {
        let mut m = Mouse {
            number: 1,
            ..Mouse::default()
        };
        let mut out = Vec::new();
        m.button(0x110, true);
        m.frame(&mut out);
        assert!(out.is_empty());
        assert_eq!(Mouse::default().index(), None, "not numbered yet");
    }

    #[test]
    fn a_further_mouse_reports_by_frame_and_lets_go_on_leave() {
        let mut m = Mouse {
            number: 3,
            ..Mouse::default()
        };
        let mut out = Vec::new();
        m.button(0x110, true);
        m.button(0x110, true);
        m.button(0x111, true);
        m.button(0x999, true);
        assert!(out.is_empty(), "nothing goes out before the frame ends");
        m.frame(&mut out);
        let left = MouseButton::Left;
        let right = MouseButton::Right;
        assert_eq!(out, [(2, press(left, true)), (2, press(right, true))]);
        out.clear();
        m.button(0x111, false);
        m.let_go(&mut out);
        assert_eq!(out, [(2, press(right, false)), (2, press(left, false))]);
    }
}
