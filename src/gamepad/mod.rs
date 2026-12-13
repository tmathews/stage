//! Gamepads read from the platform, as [`crate::input::PadEvent`]s.
//!
//! On Linux the kernel's event devices are read directly, so pads work
//! without a compositor's help and without extra libraries. Each pad keeps
//! a stable slot while connected, rumbles where its driver allows, and
//! reports motion where its driver gives the sensors. A compositor that
//! hands out pads itself is read in the window instead
//! (`window::wayland`), and this reader isn't opened.
//!
//! On Windows they come through XInput: Xbox pads and those that present
//! themselves as one, without motion.

#[cfg(target_os = "linux")]
mod evdev;
#[cfg(windows)]
mod xinput;

#[cfg(target_os = "linux")]
pub use evdev::Pads;
#[cfg(windows)]
pub use xinput::Pads;
