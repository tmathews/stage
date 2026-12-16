//! Input, decoupled from the platform that produces it.
//!
//! Everything here is plain data with no platform types, so app code and
//! tests consume it the same way on any platform, and a script can stand in
//! for a player. Platforms turn their events into [`InputEvent`]s;
//! [`DeviceState`] holds a tick's worth; an [`InputMap`] turns devices into
//! the app's actions.

mod device;
mod keys;
mod map;
pub mod mapping;
mod motion;
mod pad;
mod pointer;
mod script;

pub use device::{Device, DeviceState, InputEvent};
pub use keys::{Key, ALL_KEYS};
pub use map::{InputMap, PadChoice, Player, PointerChoice, Source, State, Stick};
pub use mapping::add_mappings;
pub use motion::Calibration;
pub use pad::{Axis, Button, Family, Pad, PadEvent, ALL_AXES, ALL_BUTTONS, MAX_PADS, MAX_TOUCHES};
pub use pointer::{MouseButton, Origin, Pointer, PointerChange, Pointers, Side, ALL_MOUSE_BUTTONS};
pub use script::{Script, Step};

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
    /// Whether the pointer is over one of the app's windows.
    pub over: bool,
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
    /// How much a touchpad pinch grew this iteration, as a factor: 1.1 is
    /// a tenth larger. 0 when there was no pinch.
    pub pinch: f64,
    /// Whether Ctrl is held, mirrored from the keyboard's modifier state so
    /// click handling can see it.
    pub ctrl: bool,
    /// Whether Shift is held, mirrored the same way.
    pub shift: bool,
    /// Whether Alt is held, mirrored the same way.
    pub alt: bool,
    /// Accumulated relative motion this iteration, in logical pixels: it
    /// keeps coming while the pointer is held still, and past the screen's
    /// edges.
    pub rel_dx: f64,
    pub rel_dy: f64,
}
