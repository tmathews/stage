//! Windowing: Wayland on Linux, Win32 on Windows. There is no backend
//! trait; each platform has its own module, and the app's
//! [`Window`](crate::Window) picks the one it was built for.
//!
//! Event *types* live in [`crate::input`] so game code can consume them
//! without depending on this module; they are re-exported here for
//! convenience.

#[cfg(target_os = "linux")]
pub mod wayland;
#[cfg(windows)]
pub mod win32;

pub use crate::input::PointerState;
#[cfg(target_os = "linux")]
pub use wayland::KeyEvent;
#[cfg(windows)]
pub use win32::KeyEvent;
