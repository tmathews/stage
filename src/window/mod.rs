//! Windowing. Wayland is the only backend; there is no backend trait, and
//! adding one is not a goal until a second platform exists.
//!
//! Event *types* live in [`crate::input`] so game code can consume them
//! without depending on this module; they are re-exported here for
//! convenience.

pub mod wayland;

pub use crate::input::PointerState;
pub use wayland::KeyEvent;
