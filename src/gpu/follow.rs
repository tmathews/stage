//! Keeping a window's swapchain up to date, and following the window onto
//! the GPU that composites it.
//!
//! A Wayland compositor driving monitors from more than one GPU names, in
//! each surface's dmabuf feedback, the GPU it composites that surface on —
//! `Platform::main_device`. An app drawing on the other one has every frame
//! copied across GPUs: slow, and on an eGPU's monitor visibly so.
//! [`Gfx::settle`] moves the context when that hint changes, and owns the
//! swapchain upkeep around it, because the order matters (see there).
//!
//! The window tells it what changed through [`SurfaceState`], which each
//! platform's window implements. What the app made on the device —
//! renderers, atlases, textures, targets, descriptor sets — it hands over
//! through [`GpuState`], usually a struct of borrows built at the call site.

use std::ffi::c_void;

use super::Gfx;

/// What [`Gfx::settle`] reads from a window: its size and scale, and what
/// changed since it last looked. Each `take_` clears what it reports.
pub trait SurfaceState {
    /// The native window a surface is made over: a `wl_surface` on Linux,
    /// an `HWND` on Windows.
    fn surface_ptr(&self) -> *mut c_void;
    /// The swapchain's size, in physical pixels.
    fn physical_extent(&self) -> (u32, u32);
    /// A GPU (DRM `dev_t`) the window is now composited on, if that changed.
    /// Only a Wayland compositor says.
    fn take_gpu_change(&mut self) -> Option<u64> {
        None
    }
    /// The window was resized.
    fn take_resized(&mut self) -> bool;
    /// The window's scale changed.
    fn take_scale_changed(&mut self) -> bool;
    /// Tell the display how the next buffers map onto the window, after a
    /// resize or a new scale.
    fn apply_scale(&mut self) {}
    /// An interactive resize is under way, for the [`Present`](super::Present)
    /// policy.
    fn resizing(&self) -> bool {
        false
    }
}

/// Everything an app made on a [`Gfx`]'s device, so the context can move to
/// another GPU underneath it.
pub trait GpuState {
    /// Destroy every object made on `gfx`'s device, in reverse dependency
    /// order. The device is idle. Queued uploads naming those objects must go
    /// too.
    fn release(&mut self, gfx: &Gfx);
    /// Build it all again on `gfx`'s (new) device, at its current swapchain
    /// extent and format.
    fn rebuild(&mut self, gfx: &Gfx) -> Result<(), String>;
    /// The swapchain was recreated on the same device (new size or scale):
    /// redo what follows its extent — offscreen targets and their sets.
    fn resized(&mut self, gfx: &Gfx) -> Result<(), String> {
        let _ = gfx;
        Ok(())
    }
}

/// What [`Gfx::settle`] did. Anything set wants a redraw.
#[derive(Clone, Copy, Debug, Default)]
pub struct Settled {
    /// Moved to another GPU; [`GpuState::rebuild`] ran.
    pub moved: bool,
    /// The swapchain was recreated in place (resize, scale, a new present
    /// mode or an out-of-date frame); [`GpuState::resized`] ran.
    pub recreated: bool,
    /// The surface's scale changed ([`SurfaceState::take_scale_changed`]):
    /// rescale what lives in CPU memory, like a text system.
    pub scale_changed: bool,
}

impl Settled {
    pub fn any(&self) -> bool {
        self.moved || self.recreated || self.scale_changed
    }
}

impl Gfx {
    /// Bring the primary window's context up to date with `platform`: onto
    /// the GPU the compositor composites it on, then to its size and scale.
    /// Call once per loop iteration, after dispatching the window's events
    /// and before drawing, and leave the changes [`SurfaceState`] reports to
    /// it.
    ///
    /// A frame that came back out of date is recreated here, on the next
    /// call, not straight away: an out-of-date present is often the driver's
    /// WSI reacting to feedback naming another GPU, which its own queue has
    /// read and ours not yet. Recreated on the old GPU then, NVIDIA's driver
    /// segfaults in `vkCreateSwapchainKHR` (a window opened on a laptop panel
    /// right after an eGPU's monitor). Dispatching first lets the move run before any
    /// recreate.
    ///
    /// An error leaves the context unusable (a failed move has already torn
    /// the old device down); the app should exit.
    pub fn settle(
        &mut self,
        app_name: &str,
        platform: &mut impl SurfaceState,
        state: &mut impl GpuState,
    ) -> Result<Settled, String> {
        let mut out = Settled::default();
        let move_to = platform
            .take_gpu_change()
            .filter(|d| !self.is_on_device(*d));
        let resized = platform.take_resized();
        out.scale_changed = platform.take_scale_changed();
        if resized || out.scale_changed {
            platform.apply_scale();
        }
        // The window's [`Present`](super::Present) policy may want another
        // mode now (a drag began or ended).
        let present = self.present_changed(platform.resizing())?;
        if let Some(dev) = move_to {
            unsafe { self.device.device_wait_idle().ok() };
            state.release(self);
            let surface_ptr = platform.surface_ptr();
            // A fresh swapchain at the current extent: no recreate after.
            self.retarget(app_name, surface_ptr, platform.physical_extent(), Some(dev))?;
            state.rebuild(self)?;
            out.moved = true;
        } else if resized || out.scale_changed || present || self.primary.stale {
            self.recreate_swapchain(platform.physical_extent())?;
            state.resized(self)?;
            out.recreated = true;
        }
        Ok(out)
    }
}
