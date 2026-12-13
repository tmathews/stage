//! How a window presents: the present mode its swapchain asks for, chosen by
//! the window's [`Present`] policy whenever the situation changes.
//!
//! The default, [`MailboxWhileResizing`], exists because of what FIFO does
//! under an interactive resize. Every configure rebuilds the swapchain, and
//! each rebuild leaves a FIFO frame queued for a vblank; NVIDIA's WSI shows
//! them one after another, so a window that keeps up with the compositor
//! still falls further and further behind the drag on screen (seen on an
//! eGPU's monitor). MAILBOX replaces
//! a waiting frame instead of queueing behind it.

use ash::vk;

/// What a [`Present`] policy decides from.
#[derive(Clone, Copy, Debug)]
pub struct PresentCx<'a> {
    /// An interactive resize is under way
    /// ([`Platform::resizing`](crate::window::wayland::Platform::resizing)).
    pub resizing: bool,
    /// The modes this surface offers. FIFO is always among them.
    pub supported: &'a [vk::PresentModeKHR],
}

/// A window's present-mode policy, set with [`Window::set_present`]
/// (`gfx.set_present(..)` for the primary window).
///
/// [`Gfx::settle`] asks it every iteration and rebuilds the swapchain when
/// the answer changes, so a switch costs one rebuild — none when it comes
/// with a resize anyway. A mode the surface lacks falls back to FIFO.
///
/// [`Window::set_present`]: super::Window::set_present
/// [`Gfx::settle`]: super::Gfx::settle
pub trait Present {
    fn mode(&self, cx: &PresentCx<'_>) -> vk::PresentModeKHR;
}

/// FIFO, paced to the display, except during an interactive resize, when
/// MAILBOX keeps the window up with the drag. The default.
#[derive(Clone, Copy, Debug, Default)]
pub struct MailboxWhileResizing;

impl Present for MailboxWhileResizing {
    fn mode(&self, cx: &PresentCx<'_>) -> vk::PresentModeKHR {
        if cx.resizing {
            vk::PresentModeKHR::MAILBOX
        } else {
            vk::PresentModeKHR::FIFO
        }
    }
}

/// One mode always: MAILBOX for a loop that must never wait on a present
/// (live brush strokes, a `try_frame` loop), FIFO for strict pacing.
#[derive(Clone, Copy, Debug)]
pub struct Fixed(pub vk::PresentModeKHR);

impl Present for Fixed {
    fn mode(&self, _: &PresentCx<'_>) -> vk::PresentModeKHR {
        self.0
    }
}

/// `policy`'s mode, or FIFO when the surface lacks it.
pub(crate) fn resolve(
    policy: &dyn Present,
    resizing: bool,
    supported: &[vk::PresentModeKHR],
) -> vk::PresentModeKHR {
    let mode = policy.mode(&PresentCx {
        resizing,
        supported,
    });
    if supported.contains(&mode) {
        mode
    } else {
        vk::PresentModeKHR::FIFO
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const ALL: &[vk::PresentModeKHR] = &[vk::PresentModeKHR::FIFO, vk::PresentModeKHR::MAILBOX];
    const FIFO_ONLY: &[vk::PresentModeKHR] = &[vk::PresentModeKHR::FIFO];

    #[test]
    fn mailbox_only_while_resizing() {
        assert_eq!(
            resolve(&MailboxWhileResizing, false, ALL),
            vk::PresentModeKHR::FIFO
        );
        assert_eq!(
            resolve(&MailboxWhileResizing, true, ALL),
            vk::PresentModeKHR::MAILBOX
        );
    }

    #[test]
    fn a_missing_mode_falls_back_to_fifo() {
        assert_eq!(
            resolve(&MailboxWhileResizing, true, FIFO_ONLY),
            vk::PresentModeKHR::FIFO
        );
        assert_eq!(
            resolve(&Fixed(vk::PresentModeKHR::IMMEDIATE), false, ALL),
            vk::PresentModeKHR::FIFO
        );
    }
}
