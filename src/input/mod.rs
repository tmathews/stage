//! Input events, decoupled from the windowing backend.
//!
//! These types are plain data — no Wayland objects, no Vulkan handles — so
//! game code can consume them without depending on [`crate::window`]. That
//! keeps input handling testable without a compositor, and leaves room for a
//! second event source (headless, replayed) later.
//!
//! [`crate::window`] produces these; game code consumes them.

mod keys;
mod pad;

pub use keys::{Key, ALL_KEYS};
pub use pad::{Axis, Button, Family, Pad, PadEvent, ALL_AXES, ALL_BUTTONS, MAX_PADS};

use xkbcommon::xkb;

/// Pointer state accumulated over one event-loop iteration.
///
/// Edge flags (`pressed`, `released`, `*_pressed`) are true only on the
/// iteration the transition happened; level flags (`is_down`, `middle_down`,
/// `ctrl`) reflect the current state. Scroll deltas accumulate within the
/// iteration and reset after it.
#[derive(Clone, Copy, Default)]
pub struct PointerState {
    pub x: f64,
    pub y: f64,
    pub is_down: bool,
    pub pressed: bool,
    pub released: bool,
    /// Middle button: held / just-pressed this iteration.
    pub middle_down: bool,
    pub middle_pressed: bool,
    /// Right button pressed this iteration.
    pub right_pressed: bool,
    /// Right button held, for chorded drags (left+right together).
    pub right_down: bool,
    /// The extra mouse buttons held, one bit each from `BTN_SIDE` (bit 0) to
    /// `BTN_TASK` (bit 4). Which physical button is which depends on the
    /// mouse: the thumb's back and forward buttons are usually bits 0 and 1.
    pub extra_down: u8,
    /// Accumulated scroll this iteration (positive dy = down, dx = right).
    pub scroll_dx: f64,
    pub scroll_dy: f64,
    /// True when this iteration's scroll came from a touchpad (2-finger)
    /// rather than a mouse wheel: a wheel notch is a discrete jump, while a
    /// finger tracks 1:1.
    pub scroll_finger: bool,
    /// Whether Ctrl is held, mirrored from the keyboard's modifier state so
    /// click handling can see it.
    pub ctrl: bool,
    /// Whether Shift is held, mirrored the same way.
    pub shift: bool,
    /// Whether Alt is held, mirrored the same way.
    pub alt: bool,
}

/// A resolved key press (or repeat) ready for game code to consume.
///
/// Carries an xkb keysym — a keysym table, not a display connection, so this
/// stays backend-neutral.
#[derive(Clone, Debug)]
pub struct KeyEvent {
    pub keysym: xkb::Keysym,
    /// Committed text for this key (empty for e.g. arrows).
    pub utf8: String,
    pub ctrl: bool,
    pub shift: bool,
}
