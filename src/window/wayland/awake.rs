//! Keeping the screen awake (`zwp_idle_inhibit_manager_v1`).
//!
//! A desktop blanks or locks the screen when no one has touched it for a
//! while. An app that is watched without being touched, such as one playing
//! a video, asks the compositor not to while its window is shown.
//!
//! A compositor without the protocol goes idle as it always did.

use wayland_client::delegate_noop;
use wayland_protocols::wp::idle_inhibit::zv1::client::{
    zwp_idle_inhibit_manager_v1, zwp_idle_inhibitor_v1,
};

use super::Platform;

pub(super) type Manager = zwp_idle_inhibit_manager_v1::ZwpIdleInhibitManagerV1;
pub(super) type Inhibitor = zwp_idle_inhibitor_v1::ZwpIdleInhibitorV1;

/// The protocol's manager, and the hold on the screen while there is one.
#[derive(Default)]
pub(super) struct Awake {
    pub manager: Option<Manager>,
    pub held: Option<Inhibitor>,
}

impl Platform {
    /// Keep the screen from blanking or locking while the window is shown,
    /// or let it again. Stating what is already so does nothing, so this can
    /// be called every frame.
    pub fn keep_awake(&mut self, on: bool) {
        if on == self.awake.held.is_some() {
            return;
        }
        if !on {
            if let Some(held) = self.awake.held.take() {
                held.destroy();
            }
            return;
        }
        if let Some(manager) = &self.awake.manager {
            self.awake.held = Some(manager.create_inhibitor(&self.surface, &self.qh, ()));
        }
    }
}

delegate_noop!(Platform: Manager);
delegate_noop!(Platform: Inhibitor);
