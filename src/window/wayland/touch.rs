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

/// A finger's number, the window it landed on (`None` is the main one, else
/// the further window numbered), and what it did. A finger stays with the
/// window it landed on, wherever it slides.
pub type Touched = (u32, Option<usize>, TouchChange);

/// The seat's touch screen, and what happened on it since last taken.
#[derive(Default)]
pub(super) struct Touch {
    device: Option<wl_touch::WlTouch>,
    /// The fingers down and where each landed, to lift when the compositor
    /// takes them away.
    down: Vec<(u32, Option<usize>)>,
    changes: Vec<Touched>,
}

impl Touch {
    fn lift_all(&mut self) {
        for (finger, window) in self.down.drain(..) {
            self.changes.push((finger, window, TouchChange::Up));
        }
    }

    /// `window` is where a finger coming down landed; a finger already
    /// down keeps its own.
    fn apply(&mut self, finger: u32, change: TouchChange, window: Option<usize>) {
        let at = self.down.iter().position(|(f, _)| *f == finger);
        let window = match (change, at) {
            (TouchChange::Down { .. }, None) => {
                self.down.push((finger, window));
                window
            }
            (TouchChange::Up, Some(i)) => self.down.remove(i).1,
            (TouchChange::Move { .. }, Some(i)) => self.down[i].1,
            // A move or lift of a finger that never came down here, or a
            // second landing of one that is.
            _ => return,
        };
        self.changes.push((finger, window, change));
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

    /// What fingers did since the last call, in the logical pixels of the
    /// window each landed on, in order.
    pub fn take_touches(&mut self) -> Vec<Touched> {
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
                // The cursor's surface is this client's too, but no window.
                let window = state.extra_of(&surface);
                if surface == state.surface || window.is_some() {
                    let down = TouchChange::Down { x, y };
                    state.touch.apply(id as u32, down, window);
                }
            }
            Event::Motion { id, x, y, .. } => {
                state
                    .touch
                    .apply(id as u32, TouchChange::Move { x, y }, None);
            }
            Event::Up { id, .. } => state.touch.apply(id as u32, TouchChange::Up, None),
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
        t.apply(1, TouchChange::Move { x: 1.0, y: 1.0 }, None);
        t.apply(1, TouchChange::Up, None);
        assert!(t.changes.is_empty(), "it came down on another surface");
        t.apply(1, TouchChange::Down { x: 2.0, y: 3.0 }, None);
        t.apply(1, TouchChange::Down { x: 9.0, y: 9.0 }, Some(0));
        t.apply(2, TouchChange::Down { x: 4.0, y: 5.0 }, Some(0));
        t.apply(2, TouchChange::Move { x: 6.0, y: 3.0 }, None);
        assert_eq!(t.changes.len(), 3);
        // A finger stays with the window it landed on.
        assert_eq!(t.changes[2].1, Some(0));
        t.changes.clear();
        t.lift_all();
        let up = TouchChange::Up;
        assert_eq!(t.changes, [(1, None, up), (2, Some(0), up)]);
        assert!(t.down.is_empty());
    }
}
