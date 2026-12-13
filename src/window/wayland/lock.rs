//! Holding the pointer still while it's dragged (`zwp_pointer_constraints_v1`
//! and `zwp_relative_pointer_v1`).
//!
//! Dragging a value sideways stops when the pointer meets the screen's edge,
//! and an app can't move the pointer itself on Wayland. So the app asks the
//! compositor to hold the pointer where it is, and reads how far the mouse
//! moves from relative motion, which keeps coming past any edge. Let go, the
//! pointer is asked back to where it was held.
//!
//! A compositor without the protocols doesn't hold the pointer; the drag then
//! stops at the edge as it always did.

use wayland_client::{delegate_noop, Connection, Dispatch, QueueHandle};
use wayland_protocols::wp::pointer_constraints::zv1::client::{
    zwp_locked_pointer_v1, zwp_pointer_constraints_v1,
};
use wayland_protocols::wp::relative_pointer::zv1::client::{
    zwp_relative_pointer_manager_v1, zwp_relative_pointer_v1,
};

use super::Platform;

pub(super) type Constraints = zwp_pointer_constraints_v1::ZwpPointerConstraintsV1;
pub(super) type RelativeManager = zwp_relative_pointer_manager_v1::ZwpRelativePointerManagerV1;
pub(super) type Relative = zwp_relative_pointer_v1::ZwpRelativePointerV1;
pub(super) type Locked = zwp_locked_pointer_v1::ZwpLockedPointerV1;

/// The protocols' objects, and the hold while there is one.
#[derive(Default)]
pub(super) struct Lock {
    pub constraints: Option<Constraints>,
    pub relative_manager: Option<RelativeManager>,
    pub relative: Option<Relative>,
    /// The hold, and where in the window the pointer was when it began.
    pub held: Option<(Locked, f64, f64)>,
    /// The compositor is holding it now: it may wait, or let go while the
    /// window is out of focus.
    pub active: bool,
}

impl Platform {
    /// Hold the pointer where it is, or let it go back there. While held,
    /// motion arrives in [`PointerState::rel_dx`](crate::input::PointerState::rel_dx)
    /// and the pointer itself doesn't move.
    pub fn lock_pointer(&mut self, on: bool) {
        if on == self.lock.held.is_some() {
            return;
        }
        if !on {
            if let Some((locked, x, y)) = self.lock.held.take() {
                locked.set_cursor_position_hint(x, y);
                locked.destroy();
                // The hint takes effect on the surface's next commit.
                self.surface.commit();
            }
            self.lock.active = false;
            return;
        }
        let (Some(c), Some(pointer)) = (&self.lock.constraints, &self.pointer) else {
            return;
        };
        let lifetime = zwp_pointer_constraints_v1::Lifetime::Persistent;
        let locked = c.lock_pointer(&self.surface, pointer, None, lifetime, &self.qh, ());
        self.lock.held = Some((locked, self.pointer_state.x, self.pointer_state.y));
    }

    /// Whether the compositor is holding the pointer still.
    pub fn pointer_locked(&self) -> bool {
        self.lock.active
    }

    /// Follow a new pointer's relative motion, when the compositor has it.
    pub(super) fn follow_relative(
        &mut self,
        pointer: &wayland_client::protocol::wl_pointer::WlPointer,
        qh: &QueueHandle<Self>,
    ) {
        self.lock.relative = self
            .lock
            .relative_manager
            .as_ref()
            .map(|m| m.get_relative_pointer(pointer, qh, ()));
    }
}

impl Dispatch<Relative, ()> for Platform {
    fn event(
        state: &mut Self,
        _: &Relative,
        event: zwp_relative_pointer_v1::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let zwp_relative_pointer_v1::Event::RelativeMotion { dx, dy, .. } = event {
            state.pointer_state.rel_dx += dx;
            state.pointer_state.rel_dy += dy;
        }
    }
}

impl Dispatch<Locked, ()> for Platform {
    fn event(
        state: &mut Self,
        _: &Locked,
        event: zwp_locked_pointer_v1::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        match event {
            zwp_locked_pointer_v1::Event::Locked => state.lock.active = true,
            zwp_locked_pointer_v1::Event::Unlocked => state.lock.active = false,
            _ => {}
        }
    }
}

delegate_noop!(Platform: ignore Constraints);
delegate_noop!(Platform: ignore RelativeManager);
