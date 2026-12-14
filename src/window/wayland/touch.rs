//! Fingers on a touch screen, from the seat's `wl_touch`.
//!
//! Each finger keeps a number while it touches, and its positions are in the
//! surface's logical pixels like the pointer's. What it did is gathered
//! here until the window takes it, since several changes can arrive between
//! two frames.

use wayland_client::protocol::{wl_seat, wl_touch};
use wayland_client::{Connection, Dispatch, Proxy, QueueHandle};

use super::Platform;

/// What a finger did.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum TouchChange {
    Down { x: f64, y: f64 },
    Move { x: f64, y: f64 },
    Up,
}

/// The seat's touch screen, and what happened on it since last taken.
#[derive(Default)]
pub(super) struct Touch {
    device: Option<wl_touch::WlTouch>,
    /// The fingers down, to lift when the compositor takes them away.
    down: Vec<u32>,
    changes: Vec<(u32, TouchChange)>,
}

impl Touch {
    fn lift_all(&mut self) {
        for finger in self.down.drain(..) {
            self.changes.push((finger, TouchChange::Up));
        }
    }

    fn apply(&mut self, finger: u32, change: TouchChange) {
        let at = self.down.iter().position(|f| *f == finger);
        match (change, at) {
            (TouchChange::Down { .. }, None) => self.down.push(finger),
            (TouchChange::Up, Some(i)) => {
                self.down.remove(i);
            }
            (TouchChange::Move { .. }, Some(_)) => {}
            // A move or lift of a finger that never came down here, or a
            // second landing of one that is.
            _ => return,
        }
        self.changes.push((finger, change));
    }
}

impl Platform {
    /// Follows the seat's touch screen as it comes and goes.
    pub(super) fn follow_touch(
        &mut self,
        seat: &wl_seat::WlSeat,
        has: bool,
        qh: &QueueHandle<Self>,
    ) {
        if has && self.touch.device.is_none() {
            self.touch.device = Some(seat.get_touch(qh, ()));
        } else if !has {
            if let Some(t) = self.touch.device.take() {
                if t.version() >= 3 {
                    t.release();
                }
                self.touch.lift_all();
            }
        }
    }

    /// What fingers did since the last call, in the surface's logical
    /// pixels, in order.
    pub fn take_touches(&mut self) -> Vec<(u32, TouchChange)> {
        std::mem::take(&mut self.touch.changes)
    }
}

impl Dispatch<wl_touch::WlTouch, ()> for Platform {
    fn event(
        state: &mut Self,
        _: &wl_touch::WlTouch,
        event: wl_touch::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        use wl_touch::Event;
        match event {
            Event::Down {
                surface, id, x, y, ..
            } => {
                // The cursor's surface is this client's too, but not the window.
                if surface == state.surface {
                    state.touch.apply(id as u32, TouchChange::Down { x, y });
                }
            }
            Event::Motion { id, x, y, .. } => {
                state.touch.apply(id as u32, TouchChange::Move { x, y });
            }
            Event::Up { id, .. } => state.touch.apply(id as u32, TouchChange::Up),
            // The compositor took the touches for a gesture of its own.
            Event::Cancel => state.touch.lift_all(),
            _ => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_fingers_that_landed_move_and_lift() {
        let mut t = Touch::default();
        t.apply(1, TouchChange::Move { x: 1.0, y: 1.0 });
        t.apply(1, TouchChange::Up);
        assert!(t.changes.is_empty(), "it came down on another surface");
        t.apply(1, TouchChange::Down { x: 2.0, y: 3.0 });
        t.apply(1, TouchChange::Down { x: 9.0, y: 9.0 });
        t.apply(2, TouchChange::Down { x: 4.0, y: 5.0 });
        t.apply(1, TouchChange::Move { x: 6.0, y: 3.0 });
        assert_eq!(t.changes.len(), 3);
        t.changes.clear();
        t.lift_all();
        assert_eq!(t.changes, [(1, TouchChange::Up), (2, TouchChange::Up)]);
        assert!(t.down.is_empty());
    }
}
