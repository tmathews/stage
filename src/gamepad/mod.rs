//! Gamepads read from the platform, as [`crate::input::PadEvent`]s.
//!
//! On Linux the kernel's event devices are read directly, so pads work
//! without a compositor's help and without extra libraries. Each pad keeps
//! a stable slot while connected and rumbles where its driver allows.

mod evdev;

pub use evdev::Pads;
