//! A window's `VkSurfaceKHR`, made the platform's way: over a `wl_surface`
//! on Linux, over an `HWND` on Windows.
//!
//! Everything else in [`super`] is the same on both. What differs is the
//! instance extension that makes surfaces, what a surface is created
//! against (a [`Display`]), and the native handle that names the window,
//! which the rest of the crate passes around as a `*mut c_void`.

use std::ffi::{c_void, CStr};

use ash::vk;

/// What every window's surface is created against: the Wayland connection
/// on Linux, the module instance that registered the window class on
/// Windows.
///
/// A [`Gfx`](super::Gfx) keeps a clone of it for as long as it has
/// surfaces. On Wayland that matters: the driver's WSI talks to the
/// display while it tears a swapchain down, so the connection must outlive
/// the context.
#[cfg(target_os = "linux")]
pub type Display = wayland_client::Connection;

/// What every window's surface is created against: the module instance that
/// registered the window class.
///
/// A [`Window`](crate::Window)'s display also holds its window open, so the
/// context's swapchain and surface go before it, as Vulkan asks.
#[cfg(windows)]
#[derive(Clone)]
pub struct Display {
    pub hinstance: *mut c_void,
    /// Held, never read: it closes the window when the last holder goes.
    #[allow(dead_code)]
    pub(crate) window: Option<std::sync::Arc<crate::window::win32::OwnedWindow>>,
}

#[cfg(windows)]
impl Display {
    /// The display for windows of the module `hinstance`, for an app that
    /// makes its own windows. It must keep each window open until the
    /// surfaces made over it are gone.
    pub fn new(hinstance: *mut c_void) -> Display {
        Display {
            hinstance,
            window: None,
        }
    }
}

/// The instance extension that makes this platform's surfaces.
#[cfg(target_os = "linux")]
pub const EXTENSION: &CStr = ash::khr::wayland_surface::NAME;
#[cfg(windows)]
pub const EXTENSION: &CStr = ash::khr::win32_surface::NAME;

/// The platform's surface entry points: only a table, so building one on an
/// instance without the extension is harmless as long as nothing calls it.
#[derive(Clone)]
pub(crate) struct Loader {
    #[cfg(target_os = "linux")]
    inner: ash::khr::wayland_surface::Instance,
    #[cfg(windows)]
    inner: ash::khr::win32_surface::Instance,
}

impl Loader {
    pub fn new(entry: &ash::Entry, instance: &ash::Instance) -> Loader {
        Loader {
            #[cfg(target_os = "linux")]
            inner: ash::khr::wayland_surface::Instance::new(entry, instance),
            #[cfg(windows)]
            inner: ash::khr::win32_surface::Instance::new(entry, instance),
        }
    }

    /// A surface over `window`: a `wl_surface` pointer on Linux, an `HWND`
    /// on Windows. The pointer is handed to the driver, never read here; it
    /// must name a live window of `display`, as for
    /// [`Gfx::new`](super::Gfx::new).
    pub fn create(&self, display: &Display, window: *mut c_void) -> Result<vk::SurfaceKHR, String> {
        #[cfg(target_os = "linux")]
        {
            let info = vk::WaylandSurfaceCreateInfoKHR::default()
                .display(display.backend().display_ptr() as *mut c_void)
                .surface(window);
            unsafe { self.inner.create_wayland_surface(&info, None) }
                .map_err(|e| format!("create wayland surface: {e}"))
        }
        #[cfg(windows)]
        {
            let info = vk::Win32SurfaceCreateInfoKHR::default()
                .hinstance(display.hinstance as vk::HINSTANCE)
                .hwnd(window as vk::HWND);
            unsafe { self.inner.create_win32_surface(&info, None) }
                .map_err(|e| format!("create win32 surface: {e}"))
        }
    }
}
