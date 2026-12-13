//! Gamepads read from the platform, as [`crate::input::PadEvent`]s.
//!
//! On Linux the kernel's event devices are read directly, so pads work
//! without a compositor's help and without extra libraries. Each pad keeps
//! a stable slot while connected, rumbles where its driver allows, and
//! reports motion where its driver gives the sensors. A compositor that
//! hands out pads itself is read in the window instead
//! (`window::wayland`), and this reader isn't opened.

mod evdev;

pub use evdev::Pads;
