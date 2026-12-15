//! Vulkan context: instance, device, queue, swapchain and per-frame resources.
//! Requires Vulkan 1.3 (dynamicRendering + sync2).
//!
//! [`Gfx`] owns the frame lifecycle but not the frame's *shape*: it acquires an
//! image, hands you a [`Frame`], and presents whatever you recorded. Which
//! passes exist, what they render into and in what order is entirely the app's
//! business — see [`super::frame`].

use std::ffi::{c_void, CStr, CString};

use ash::vk;

use super::frame::{Frame, ReadbackHandle, RecordedRead};
use super::present::{self, MailboxWhileResizing, Present};
use super::swapchain::Swapchain;
use super::target::Target;
use super::upload;
use crate::FRAMES_IN_FLIGHT;

/// Optional device features this crate can use, and whether the chosen device
/// actually offers them.
///
/// Nothing here is required: the crate works with all of it absent. What each
/// flag gates is named on the field, so an app can degrade rather than guess —
/// query with [`Gfx::features`].
///
/// The two Vulkan 1.3 features that *are* required — `dynamicRendering` and
/// `synchronization2` — are not listed, because a device without them is never
/// selected in the first place.
#[derive(Clone, Copy, Debug, Default)]
pub struct Features {
    /// Anisotropic filtering. [`Gfx::create_sampler`] turns it on by itself
    /// when present, so a mipped texture viewed at a grazing angle stays sharp
    /// instead of smearing.
    pub sampler_anisotropy: bool,
    /// The largest anisotropy ratio the device allows, or 0.0 when
    /// [`sampler_anisotropy`](Self::sampler_anisotropy) is false.
    pub max_anisotropy: f32,
    /// Non-solid polygon modes — `PolygonMode::LINE` for wireframe debugging.
    /// Without it, a pipeline built with one is a validation error.
    pub fill_mode_non_solid: bool,
    /// BC-compressed textures can be sampled. Every desktop GPU and the
    /// Steam Deck offer it; without it, BC7 art is decoded on the CPU.
    pub texture_compression_bc: bool,
    /// Colour targets of one pass can blend, and mask their channels, each
    /// its own way. Without it, a pipeline whose targets differ is a
    /// validation error, and every target must share one blend and mask.
    pub independent_blend: bool,
}

/// How a readback recorded with [`Frame::read_back`] stands.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Readback {
    /// The GPU hasn't run the frame yet. Ask again on a later frame.
    Pending,
    /// The region's pixels, tightly packed. The request is finished, and
    /// asking for it again fails.
    Done(Vec<u8>),
    /// The frame was never run, the device was lost, or no such request is
    /// waiting.
    Failed(String),
}

/// A readback between its frame's submission and its pixels being taken.
pub(super) struct PendingRead {
    read: RecordedRead,
    state: ReadState,
}

enum ReadState {
    /// Submitted with this fence, which signals once the copy has run.
    Waiting(vk::Fence),
    Ready,
    Failed(String),
}

struct FrameRes {
    pool: vk::CommandPool,
    cmd: vk::CommandBuffer,
    image_available: vk::Semaphore,
    fence: vk::Fence,
}

/// One presentable surface: a `VkSurfaceKHR` over a `wl_surface`, its
/// swapchain, and the per-frame command buffers and sync it cycles through.
///
/// [`Gfx`] always owns one — the window it was created on — and derefs to it,
/// so `gfx.swapchain` and `gfx.frame(..)` address the primary. More come from
/// [`Gfx::open_window`]: a locker covering every output, say. Each window
/// keeps its own frame slot counter, so anything indexed by
/// [`Frame::frame_idx`] — a `Renderer2d`'s per-frame buffers — must be per
/// window too; sharing one renderer across two windows would have the second
/// overwrite vertex memory the first's command buffer is still reading.
pub struct Window {
    pub surface: vk::SurfaceKHR,
    pub swapchain: Swapchain,
    frames: Vec<FrameRes>,
    /// One present-wait semaphore per swapchain image (a per-frame semaphore
    /// could still be pending when reused).
    present_sems: Vec<vk::Semaphore>,
    frame_idx: usize,
    /// Picks the present mode; see [`set_present`](Window::set_present).
    present: Box<dyn Present>,
    /// What [`Gfx::settle`] last saw of the platform's `resizing`, for
    /// `present` to decide by.
    resizing: bool,
    /// `present` was replaced: [`Gfx::settle`] asks it again.
    pub(crate) repick: bool,
    /// A frame came back out of date and the swapchain hasn't been recreated
    /// since. [`Gfx::settle`] recreates it on its next call rather than at
    /// once; see there for why.
    pub(crate) stale: bool,
}

/// How long [`Gfx::submit_now`] (and so every offscreen frame, upload and
/// readback) waits for the GPU before giving up: a hung GPU becomes an error
/// and a log line instead of a wedged caller.
const SUBMIT_TIMEOUT_NS: u64 = 2_000_000_000;

/// What [`Target::from_dmabuf`] needs from the device.
const DMABUF_EXTS: [&CStr; 3] = [
    ash::khr::external_memory_fd::NAME,
    ash::ext::external_memory_dma_buf::NAME,
    ash::ext::image_drm_format_modifier::NAME,
];
const TIMED_OUT: &str = "GPU fence wait timed out";

pub struct Gfx {
    pub _entry: ash::Entry,
    pub instance: ash::Instance,
    debug: Option<(ash::ext::debug_utils::Instance, vk::DebugUtilsMessengerEXT)>,
    pub surface_loader: ash::khr::surface::Instance,
    wayland_loader: ash::khr::wayland_surface::Instance,
    /// The connection every window's surface is created against. Held as an
    /// owning clone, not a raw `wl_display` pointer, deliberately: the
    /// driver's WSI sends Wayland requests when the surface and swapchain are
    /// destroyed, so this `Gfx` must keep the display alive until its own
    /// `Drop` has run. An app that lets its connection die first segfaults
    /// inside the driver on every clean quit.
    ///
    /// `None` for a [`headless`](Gfx::headless) context, which has no display
    /// and no windows.
    conn: Option<Conn>,
    pub phys: vk::PhysicalDevice,
    pub device: ash::Device,
    pub queue: vk::Queue,
    queue_family: u32,
    pub swapchain_loader: ash::khr::swapchain::Device,
    pub mem_props: vk::PhysicalDeviceMemoryProperties,
    /// Best depth format this device supports as an optimal-tiling depth
    /// attachment. Always depth-only — see [`Gfx::depth_format`].
    depth_format: vk::Format,
    /// The combined depth/stencil format, see [`Gfx::depth_stencil_format`].
    depth_stencil_format: vk::Format,
    /// What this device offers beyond the required baseline.
    features: Features,
    /// Readbacks frames recorded, until they are polled to an end.
    pub(super) readbacks: std::cell::RefCell<Vec<PendingRead>>,
    /// Work submitted without waiting and not yet freed.
    pub(super) later: std::cell::RefCell<Vec<LaterWork>>,
    /// Buffers of finished readbacks, kept for the next.
    pub(super) spare_reads: super::frame::SpareReads,
    /// Transient pool for [`Gfx::submit_now`]. Separate from the per-frame
    /// pools, which belong to a [`Window`] and are reset under the frame
    /// fence; a load-time copy must not touch those.
    upload_pool: vk::CommandPool,
    /// The window this context was created on. A husk with no surface for a
    /// headless context.
    pub(crate) primary: Window,
    /// Set once the Vulkan objects have been destroyed, so `Drop` after a
    /// [`reinit`](Gfx::reinit) that failed part-way cannot free them twice.
    dead: bool,
    /// False for an [`adopt`](Gfx::adopt)ed context: the instance and device
    /// are someone else's, and teardown frees only what this context made.
    owned: bool,
    /// Whether [`DMABUF_EXTS`] are enabled, so [`import_dmabuf`](Gfx::import_dmabuf)
    /// can work at all.
    dmabuf: bool,
    /// The DRM device (`dev_t`) this context was asked to use, if any — kept
    /// so [`reinit`](Gfx::reinit) rebuilds on the same GPU.
    wanted: Option<u64>,
    /// The DRM render node (`dev_t`) of the device in use, when the driver
    /// reports it (`VK_EXT_physical_device_drm`). What an app compares a
    /// compositor's "render on this device" hint against.
    pub drm_device: Option<u64>,
    /// The device's primary (card) node, the other number a hint may name.
    pub drm_primary: Option<u64>,
}

impl Window {
    /// A placeholder with null handles, for the moment a method has to move
    /// the primary out of `Gfx` to borrow both. Never presented.
    fn husk() -> Window {
        Window {
            surface: vk::SurfaceKHR::null(),
            swapchain: Swapchain::husk(),
            frames: Vec::new(),
            present_sems: Vec::new(),
            frame_idx: 0,
            present: Box::new(MailboxWhileResizing),
            resizing: false,
            repick: false,
            stale: false,
        }
    }

    /// How this window picks its present mode; [`MailboxWhileResizing`]
    /// unless set. Takes effect at the next swapchain rebuild:
    /// [`Gfx::settle`] does one when the mode it picks changes, and
    /// [`Gfx::recreate_swapchain_in`] picks it for a secondary window.
    pub fn set_present(&mut self, policy: impl Present + 'static) {
        self.present = Box::new(policy);
        self.repick = true;
    }
}

/// How [`Gfx::try_frame`] went.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Presented {
    Shown,
    /// The swapchain went out of date; recreate it. Nothing was presented.
    OutOfDate,
    /// The previous frame in this slot is still on the GPU, or the
    /// compositor holds every image. Nothing was recorded; try again soon.
    Busy,
}

impl std::ops::Deref for Gfx {
    type Target = Window;
    fn deref(&self) -> &Window {
        &self.primary
    }
}

impl std::ops::DerefMut for Gfx {
    fn deref_mut(&mut self) -> &mut Window {
        &mut self.primary
    }
}

/// Pick a depth format the device can use as an optimal-tiling depth
/// attachment, preferring precision.
///
/// Only depth-only formats are considered: a pass that needs stencil asks
/// for [`pick_depth_stencil_format`]'s instead, and the rest don't pay for
/// bits they never test. `D16_UNORM` is required of every implementation, so
/// the fallback is a formality.
fn pick_depth_format(instance: &ash::Instance, phys: vk::PhysicalDevice) -> vk::Format {
    for format in [vk::Format::D32_SFLOAT, vk::Format::D16_UNORM] {
        let props = unsafe { instance.get_physical_device_format_properties(phys, format) };
        if props
            .optimal_tiling_features
            .contains(vk::FormatFeatureFlags::DEPTH_STENCIL_ATTACHMENT)
        {
            return format;
        }
    }
    vk::Format::D16_UNORM
}

/// Pick a combined depth/stencil format, preferring depth precision. Every
/// implementation supports one of the two as an attachment.
fn pick_depth_stencil_format(instance: &ash::Instance, phys: vk::PhysicalDevice) -> vk::Format {
    for format in [
        vk::Format::D32_SFLOAT_S8_UINT,
        vk::Format::D24_UNORM_S8_UINT,
    ] {
        let props = unsafe { instance.get_physical_device_format_properties(phys, format) };
        if props
            .optimal_tiling_features
            .contains(vk::FormatFeatureFlags::DEPTH_STENCIL_ATTACHMENT)
        {
            return format;
        }
    }
    vk::Format::D24_UNORM_S8_UINT
}

/// Validation errors seen by any context in this process, so a test can
/// assert that what it recorded was valid and not merely accepted.
#[cfg(test)]
pub(crate) static VALIDATION_ERRORS: std::sync::atomic::AtomicUsize =
    std::sync::atomic::AtomicUsize::new(0);

unsafe extern "system" fn debug_callback(
    severity: vk::DebugUtilsMessageSeverityFlagsEXT,
    _types: vk::DebugUtilsMessageTypeFlagsEXT,
    data: *const vk::DebugUtilsMessengerCallbackDataEXT<'_>,
    _user: *mut c_void,
) -> vk::Bool32 {
    let msg = CStr::from_ptr((*data).p_message).to_string_lossy();
    eprintln!("[vulkan {severity:?}] {msg}");
    #[cfg(test)]
    if severity.contains(vk::DebugUtilsMessageSeverityFlagsEXT::ERROR) {
        VALIDATION_ERRORS.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    }
    vk::FALSE
}

/// The display a context's windows live on.
type Conn = wayland_client::Connection;

fn display_ptr(c: &Conn) -> *mut c_void {
    c.backend().display_ptr() as *mut c_void
}

impl Gfx {
    /// `app_name` is reported to the driver and shows up in tooling (RenderDoc,
    /// validation output).
    ///
    /// Takes the connection rather than its `wl_display` pointer so the
    /// context can hold a clone — see the field for why the display must
    /// outlive the `Gfx`, not the other way round.
    pub fn new(
        app_name: &str,
        conn: &wayland_client::Connection,
        surface_ptr: *mut c_void,
        extent: (u32, u32),
    ) -> Result<Gfx, String> {
        Self::new_on(app_name, conn, surface_ptr, extent, None)
    }

    /// [`new`](Self::new) on a particular GPU: the DRM device (`dev_t`, a
    /// render or card node) a compositor's dmabuf feedback named as its main
    /// device for this surface — `Platform::main_device`. Falls back to the
    /// usual choice when no Vulkan device matches it.
    pub fn new_on(
        app_name: &str,
        conn: &wayland_client::Connection,
        surface_ptr: *mut c_void,
        extent: (u32, u32),
        device: Option<u64>,
    ) -> Result<Gfx, String> {
        unsafe { Self::new_inner(app_name, Some((conn, surface_ptr, extent)), device) }
    }

    /// Does this context run on DRM device `dev` (a render or card node)?
    pub fn is_on_device(&self, dev: u64) -> bool {
        self.drm_device == Some(dev) || self.drm_primary == Some(dev)
    }

    /// A context with no display and no window: the device alone, for drawing
    /// into [`Target`]s and reading them back — a render from a TTY, over ssh,
    /// or from a service that has no compositor to ask.
    ///
    /// Nothing that presents works on it. Record with
    /// [`frame_offscreen`](Self::frame_offscreen) rather than
    /// [`frame`](Self::frame), and [`open_window`](Self::open_window) is an
    /// error. [`format`](Self::format) still answers — the format a window's
    /// swapchain would most likely have had — so pipelines built for a
    /// window's targets build unchanged here.
    pub fn headless(app_name: &str) -> Result<Gfx, String> {
        unsafe { Self::new_inner(app_name, None, None) }
    }

    /// A context on a Vulkan instance and device someone else created and
    /// owns — a compositor's renderer sharing its device. Like
    /// [`headless`](Self::headless) it has no windows: draw into
    /// [`Target`]s with [`frame_offscreen`](Self::frame_offscreen).
    ///
    /// The device must be Vulkan 1.3 (on a 1.3 instance) with
    /// `dynamicRendering` and `synchronization2` enabled; that is checked
    /// against what the device *reports*, so the owner must have enabled
    /// everything it reports, for these and for the optional `samplerAnisotropy`, `fillModeNonSolid` and `independentBlend`.
    /// Queue 0 of `queue_family` is used; submit from the owner's thread.
    /// Dropping the context frees only what it created.
    ///
    /// # Safety
    /// The handles are valid, belong together, and outlive the context.
    pub unsafe fn adopt(
        instance: vk::Instance,
        phys: vk::PhysicalDevice,
        device: vk::Device,
        queue_family: u32,
    ) -> Result<Gfx, String> {
        let entry = unsafe { ash::Entry::load() }.map_err(|e| format!("load libvulkan: {e}"))?;
        let instance = unsafe { ash::Instance::load(entry.static_fn(), instance) };
        let props = unsafe { instance.get_physical_device_properties(phys) };
        if props.api_version < vk::API_VERSION_1_3 {
            return Err("adopted device is not Vulkan 1.3".into());
        }
        let mut f13 = vk::PhysicalDeviceVulkan13Features::default();
        let mut f2 = vk::PhysicalDeviceFeatures2::default().push_next(&mut f13);
        unsafe { instance.get_physical_device_features2(phys, &mut f2) };
        let supported = f2.features;
        if f13.dynamic_rendering == vk::FALSE || f13.synchronization2 == vk::FALSE {
            return Err("adopted device lacks dynamicRendering or synchronization2".into());
        }
        let features = Features {
            sampler_anisotropy: supported.sampler_anisotropy == vk::TRUE,
            max_anisotropy: if supported.sampler_anisotropy == vk::TRUE {
                props.limits.max_sampler_anisotropy
            } else {
                0.0
            },
            fill_mode_non_solid: supported.fill_mode_non_solid == vk::TRUE,
            // Whoever made the device chose what to enable; assume not.
            texture_compression_bc: false,
            independent_blend: supported.independent_blend == vk::TRUE,
        };
        let device = unsafe { ash::Device::load(instance.fp_v1_0(), device) };
        let queue = unsafe { device.get_device_queue(queue_family, 0) };
        let mem_props = unsafe { instance.get_physical_device_memory_properties(phys) };
        let depth_format = pick_depth_format(&instance, phys);
        let depth_stencil_format = pick_depth_stencil_format(&instance, phys);
        let upload_pool = unsafe {
            device.create_command_pool(
                &vk::CommandPoolCreateInfo::default()
                    .queue_family_index(queue_family)
                    .flags(vk::CommandPoolCreateFlags::TRANSIENT),
                None,
            )
        }
        .map_err(|e| format!("upload pool: {e}"))?;
        let surface_loader = ash::khr::surface::Instance::new(&entry, &instance);
        let wayland_loader = ash::khr::wayland_surface::Instance::new(&entry, &instance);
        let swapchain_loader = ash::khr::swapchain::Device::new(&instance, &device);
        let mut primary = Window::husk();
        primary.swapchain.format = vk::Format::B8G8R8A8_UNORM;
        let (drm_device, drm_primary) = unsafe { drm_nodes(&instance, phys) };
        Ok(Gfx {
            _entry: entry,
            instance,
            debug: None,
            surface_loader,
            wayland_loader,
            conn: None,
            wanted: None,
            drm_device,
            drm_primary,
            phys,
            device,
            queue,
            queue_family,
            swapchain_loader,
            mem_props,
            depth_format,
            depth_stencil_format,
            features,
            readbacks: Default::default(),
            later: Default::default(),
            spare_reads: Default::default(),
            upload_pool,
            primary,
            dead: false,
            owned: false,
            // A compositor's device: it enabled the import extensions itself.
            dmabuf: true,
        })
    }

    /// `on` is the window to create the context on: its connection, its
    /// `wl_surface` and its size. `None` builds a headless context.
    unsafe fn new_inner(
        app_name: &str,
        on: Option<(&Conn, *mut c_void, (u32, u32))>,
        wanted: Option<u64>,
    ) -> Result<Gfx, String> {
        let entry = ash::Entry::load().map_err(|e| format!("load libvulkan: {e}"))?;

        // Keep off external GPUs: the loader makes every driver open the cards
        // it serves — enumerating layers and extensions as much as creating the
        // instance — and holds them for the instance's life. An eGPU held that
        // way can't be disconnected; and a driver whose GPU has fallen off the
        // bus blocks right here. Apps render where the compositor does, unless
        // asked for a GPU by name (`wanted`).
        //
        // The loader only reads its environment, and the environment is the
        // process's: the lock keeps another thread's context (parallel tests,
        // an app with two) from seeing our setting, taking it for the user's,
        // and creating its instance unprotected after we've removed it.
        // The guard also unsets it on every way out, early returns included.
        struct IcdEnv {
            _lock: std::sync::MutexGuard<'static, ()>,
            set: bool,
        }
        impl Drop for IcdEnv {
            fn drop(&mut self) {
                if self.set {
                    std::env::remove_var("VK_LOADER_DRIVERS_DISABLE");
                }
            }
        }
        static ICD_ENV: std::sync::Mutex<()> = std::sync::Mutex::new(());
        let mut icd_env = IcdEnv {
            _lock: ICD_ENV.lock().unwrap_or_else(|e| e.into_inner()),
            set: false,
        };
        if let Some(globs) = external_only_icds(wanted) {
            crate::log_d!(
                "Gpu",
                "Vulkan: skipping drivers that only serve external GPUs: {globs}"
            );
            std::env::set_var("VK_LOADER_DRIVERS_DISABLE", globs);
            icd_env.set = true;
        }

        let app_name_c = CString::new(app_name).map_err(|_| "app name contains a nul byte")?;
        let app_info = vk::ApplicationInfo::default()
            .application_name(&app_name_c)
            .api_version(vk::API_VERSION_1_3);
        // Headless asks for no surface extensions at all, so it does not
        // depend on the loader offering WSI.
        let mut exts = match on {
            Some(_) => vec![
                ash::khr::surface::NAME.as_ptr(),
                ash::khr::wayland_surface::NAME.as_ptr(),
            ],
            None => Vec::new(),
        };
        let mut layers = Vec::new();
        let mut want_debug = false;
        if cfg!(debug_assertions) {
            let has_validation = entry
                .enumerate_instance_layer_properties()
                .map(|ls| {
                    ls.iter()
                        .any(|l| l.layer_name_as_c_str() == Ok(c"VK_LAYER_KHRONOS_validation"))
                })
                .unwrap_or(false);
            let has_debug_ext = entry
                .enumerate_instance_extension_properties(None)
                .map(|es| {
                    es.iter()
                        .any(|e| e.extension_name_as_c_str() == Ok(ash::ext::debug_utils::NAME))
                })
                .unwrap_or(false);
            if has_validation && has_debug_ext {
                layers.push(c"VK_LAYER_KHRONOS_validation".as_ptr());
                exts.push(ash::ext::debug_utils::NAME.as_ptr());
                want_debug = true;
            }
        }
        let instance_info = vk::InstanceCreateInfo::default()
            .application_info(&app_info)
            .enabled_extension_names(&exts)
            .enabled_layer_names(&layers);
        let instance = entry.create_instance(&instance_info, None);
        drop(icd_env); // unsets it, and lets the next context in
        let instance = instance.map_err(|e| format!("create instance: {e}"))?;

        let debug = if want_debug {
            let loader = ash::ext::debug_utils::Instance::new(&entry, &instance);
            let info = vk::DebugUtilsMessengerCreateInfoEXT::default()
                .message_severity(
                    vk::DebugUtilsMessageSeverityFlagsEXT::WARNING
                        | vk::DebugUtilsMessageSeverityFlagsEXT::ERROR,
                )
                .message_type(
                    vk::DebugUtilsMessageTypeFlagsEXT::VALIDATION
                        | vk::DebugUtilsMessageTypeFlagsEXT::PERFORMANCE
                        | vk::DebugUtilsMessageTypeFlagsEXT::GENERAL,
                )
                .pfn_user_callback(Some(debug_callback));
            let messenger = loader
                .create_debug_utils_messenger(&info, None)
                .map_err(|e| format!("debug messenger: {e}"))?;
            Some((loader, messenger))
        } else {
            None
        };

        // Wayland surface, when there is a window. The loaders are built either
        // way — they are only tables — but a headless context never calls them.
        let wayland_loader = ash::khr::wayland_surface::Instance::new(&entry, &instance);
        let surface_loader = ash::khr::surface::Instance::new(&entry, &instance);
        let surface = match on {
            Some((conn, surface_ptr, _)) => {
                let surface_info = vk::WaylandSurfaceCreateInfoKHR::default()
                    .display(display_ptr(conn))
                    .surface(surface_ptr);
                wayland_loader
                    .create_wayland_surface(&surface_info, None)
                    .map_err(|e| format!("create wayland surface: {e}"))?
            }
            None => vk::SurfaceKHR::null(),
        };

        // Physical device + queue family: graphics, with present support when
        // there is a surface to present to.
        let devices = instance
            .enumerate_physical_devices()
            .map_err(|e| format!("enumerate devices: {e}"))?;
        let mut picked = None;
        let mut matched = None;
        for phys in devices {
            let props = instance.get_physical_device_properties(phys);
            if props.api_version < vk::API_VERSION_1_3 {
                continue;
            }
            // Reporting 1.3 and offering 1.3's features are separate claims.
            // Checking here turns "create_device: ERROR_FEATURE_NOT_PRESENT"
            // — which names nothing — into skipping the device.
            let mut f13 = vk::PhysicalDeviceVulkan13Features::default();
            let mut f2 = vk::PhysicalDeviceFeatures2::default().push_next(&mut f13);
            instance.get_physical_device_features2(phys, &mut f2);
            if f13.dynamic_rendering == vk::FALSE || f13.synchronization2 == vk::FALSE {
                continue;
            }
            let qfams = instance.get_physical_device_queue_family_properties(phys);
            for (i, fam) in qfams.iter().enumerate() {
                let graphics = fam.queue_flags.contains(vk::QueueFlags::GRAPHICS);
                let present = surface == vk::SurfaceKHR::null()
                    || surface_loader
                        .get_physical_device_surface_support(phys, i as u32, surface)
                        .unwrap_or(false);
                if graphics && present {
                    // The GPU the caller asked for wins outright.
                    if let Some(want) = wanted {
                        let (render, primary) = drm_nodes(&instance, phys);
                        if matched.is_none() && (render == Some(want) || primary == Some(want)) {
                            matched = Some((phys, i as u32, true));
                        }
                    }
                    let discrete = props.device_type == vk::PhysicalDeviceType::DISCRETE_GPU;
                    if picked.is_none() || discrete {
                        picked = Some((phys, i as u32, discrete));
                    }
                    break;
                }
            }
            if matches!(picked, Some((_, _, true))) {
                break;
            }
        }
        if wanted.is_some() && matched.is_none() {
            crate::log_w!(
                "Gpu",
                "Vulkan: no device matches the requested DRM device; using the default choice"
            );
        }
        let (phys, queue_family, _) = matched.or(picked).ok_or(match on {
            Some(_) => {
                "no Vulkan 1.3 device with graphics+present and dynamicRendering+synchronization2"
            }
            None => "no Vulkan 1.3 device with graphics and dynamicRendering+synchronization2",
        })?;

        // Which of the optional features this device can actually give us.
        // Everything here is enabled if offered and simply absent otherwise —
        // asking for an unsupported feature fails device creation outright, so
        // the request has to be built from what was reported.
        let supported = instance.get_physical_device_features(phys);
        let limits = instance.get_physical_device_properties(phys).limits;
        let features = Features {
            sampler_anisotropy: supported.sampler_anisotropy == vk::TRUE,
            max_anisotropy: if supported.sampler_anisotropy == vk::TRUE {
                limits.max_sampler_anisotropy
            } else {
                0.0
            },
            fill_mode_non_solid: supported.fill_mode_non_solid == vk::TRUE,
            texture_compression_bc: supported.texture_compression_bc == vk::TRUE,
            independent_blend: supported.independent_blend == vk::TRUE,
        };

        // Logical device with dynamic rendering + synchronization2, plus
        // whatever optional features survived the check above.
        let mut f13 = vk::PhysicalDeviceVulkan13Features::default()
            .dynamic_rendering(true)
            .synchronization2(true);
        let core_features = vk::PhysicalDeviceFeatures::default()
            .sampler_anisotropy(features.sampler_anisotropy)
            .fill_mode_non_solid(features.fill_mode_non_solid)
            .texture_compression_bc(features.texture_compression_bc)
            .independent_blend(features.independent_blend);
        let queue_prios = [1.0f32];
        let queue_infos = [vk::DeviceQueueCreateInfo::default()
            .queue_family_index(queue_family)
            .queue_priorities(&queue_prios)];
        let mut dev_exts = match on {
            Some(_) => vec![ash::khr::swapchain::NAME.as_ptr()],
            None => Vec::new(),
        };
        // Importing another process's dmabufs — a web engine's frames — is
        // enabled whenever the device offers the whole set, so
        // `import_dmabuf` works on any context, not only an adopted one.
        let offered = instance
            .enumerate_device_extension_properties(phys)
            .unwrap_or_default();
        let has = |n: &CStr| offered.iter().any(|e| e.extension_name_as_c_str() == Ok(n));
        let dmabuf = DMABUF_EXTS.iter().all(|n| has(n));
        if dmabuf {
            dev_exts.extend(DMABUF_EXTS.iter().map(|n| n.as_ptr()));
            if has(ash::ext::queue_family_foreign::NAME) {
                dev_exts.push(ash::ext::queue_family_foreign::NAME.as_ptr());
            }
        }
        let device_info = vk::DeviceCreateInfo::default()
            .queue_create_infos(&queue_infos)
            .enabled_extension_names(&dev_exts)
            .enabled_features(&core_features)
            .push_next(&mut f13);
        let device = instance
            .create_device(phys, &device_info, None)
            .map_err(|e| format!("create device: {e}"))?;
        let queue = device.get_device_queue(queue_family, 0);
        let mem_props = instance.get_physical_device_memory_properties(phys);
        let depth_format = pick_depth_format(&instance, phys);
        let depth_stencil_format = pick_depth_stencil_format(&instance, phys);
        let upload_pool = device
            .create_command_pool(
                &vk::CommandPoolCreateInfo::default()
                    .queue_family_index(queue_family)
                    .flags(vk::CommandPoolCreateFlags::TRANSIENT),
                None,
            )
            .map_err(|e| format!("upload pool: {e}"))?;

        let swapchain_loader = ash::khr::swapchain::Device::new(&instance, &device);
        let primary = match on {
            Some((_, _, extent)) => Self::make_window(
                &device,
                &swapchain_loader,
                &surface_loader,
                phys,
                queue_family,
                surface,
                extent,
            )?,
            None => {
                // The format `Swapchain::new` prefers, so a pipeline built
                // against `format()` matches what a window would have had.
                let mut w = Window::husk();
                w.swapchain.format = vk::Format::B8G8R8A8_UNORM;
                w
            }
        };

        let (drm_device, drm_primary) = drm_nodes(&instance, phys);
        Ok(Gfx {
            _entry: entry,
            instance,
            debug,
            surface_loader,
            wayland_loader,
            conn: on.map(|(conn, _, _)| conn.clone()),
            wanted,
            drm_device,
            drm_primary,
            phys,
            device,
            queue,
            queue_family,
            swapchain_loader,
            mem_props,
            depth_format,
            depth_stencil_format,
            features,
            readbacks: Default::default(),
            later: Default::default(),
            spare_reads: Default::default(),
            upload_pool,
            primary,
            dead: false,
            owned: true,
            dmabuf,
        })
    }

    /// Swapchain plus per-frame resources over an existing Vulkan surface.
    unsafe fn make_window(
        device: &ash::Device,
        swapchain_loader: &ash::khr::swapchain::Device,
        surface_loader: &ash::khr::surface::Instance,
        phys: vk::PhysicalDevice,
        queue_family: u32,
        surface: vk::SurfaceKHR,
        extent: (u32, u32),
    ) -> Result<Window, String> {
        let swapchain = Swapchain::new(
            device,
            swapchain_loader,
            surface_loader,
            phys,
            surface,
            extent,
            vk::PresentModeKHR::FIFO,
            vk::SwapchainKHR::null(),
        )?;

        let mut frames = Vec::new();
        for _ in 0..FRAMES_IN_FLIGHT {
            let pool = device
                .create_command_pool(
                    &vk::CommandPoolCreateInfo::default().queue_family_index(queue_family),
                    None,
                )
                .map_err(|e| format!("command pool: {e}"))?;
            let cmd = device
                .allocate_command_buffers(
                    &vk::CommandBufferAllocateInfo::default()
                        .command_pool(pool)
                        .level(vk::CommandBufferLevel::PRIMARY)
                        .command_buffer_count(1),
                )
                .map_err(|e| format!("command buffer: {e}"))?[0];
            let image_available = device
                .create_semaphore(&vk::SemaphoreCreateInfo::default(), None)
                .map_err(|e| format!("semaphore: {e}"))?;
            let fence = device
                .create_fence(
                    &vk::FenceCreateInfo::default().flags(vk::FenceCreateFlags::SIGNALED),
                    None,
                )
                .map_err(|e| format!("fence: {e}"))?;
            frames.push(FrameRes {
                pool,
                cmd,
                image_available,
                fence,
            });
        }
        let present_sems = Self::make_present_sems(device, swapchain.images.len())?;
        Ok(Window {
            surface,
            swapchain,
            frames,
            present_sems,
            frame_idx: 0,
            present: Box::new(MailboxWhileResizing),
            resizing: false,
            repick: false,
            stale: false,
        })
    }

    /// Open a second presentable window on this device, over another
    /// `wl_surface` of the same display. Close it with
    /// [`close_window`](Self::close_window) before the context goes.
    pub fn open_window(
        &self,
        surface_ptr: *mut c_void,
        extent: (u32, u32),
    ) -> Result<Window, String> {
        let conn = self
            .conn
            .as_ref()
            .ok_or("a headless context cannot open a window")?;
        unsafe {
            let info = vk::WaylandSurfaceCreateInfoKHR::default()
                .display(display_ptr(conn))
                .surface(surface_ptr);
            let surface = self
                .wayland_loader
                .create_wayland_surface(&info, None)
                .map_err(|e| format!("create wayland surface: {e}"))?;
            let made = Self::make_window(
                &self.device,
                &self.swapchain_loader,
                &self.surface_loader,
                self.phys,
                self.queue_family,
                surface,
                extent,
            );
            if made.is_err() {
                self.surface_loader.destroy_surface(surface, None);
            }
            made
        }
    }

    pub fn close_window(&self, mut w: Window) {
        unsafe {
            self.device.device_wait_idle().ok();
            // Its fences go with it, and the idle device has run their frames.
            for f in &w.frames {
                self.settle_reads(f.fence, None);
            }
            Self::destroy_window_parts(&self.device, &self.swapchain_loader, &mut w);
            self.surface_loader.destroy_surface(w.surface, None);
        }
    }

    unsafe fn destroy_window_parts(
        device: &ash::Device,
        swapchain_loader: &ash::khr::swapchain::Device,
        w: &mut Window,
    ) {
        for f in &w.frames {
            device.destroy_semaphore(f.image_available, None);
            device.destroy_fence(f.fence, None);
            device.destroy_command_pool(f.pool, None);
        }
        for s in w.present_sems.drain(..) {
            device.destroy_semaphore(s, None);
        }
        w.swapchain.destroy(device, swapchain_loader);
    }

    fn make_present_sems(device: &ash::Device, count: usize) -> Result<Vec<vk::Semaphore>, String> {
        (0..count)
            .map(|_| unsafe {
                device
                    .create_semaphore(&vk::SemaphoreCreateInfo::default(), None)
                    .map_err(|e| format!("semaphore: {e}"))
            })
            .collect()
    }

    /// Format of the swapchain images. Targets that get composited into the
    /// screen — and the effects that write them — normally match this.
    pub fn format(&self) -> vk::Format {
        self.swapchain.format
    }

    /// Current swapchain size in physical pixels.
    pub fn extent(&self) -> vk::Extent2D {
        self.swapchain.extent
    }

    /// What this device offers beyond the required baseline — see
    /// [`Features`]. Nothing in the crate requires any of it.
    pub fn features(&self) -> Features {
        self.features
    }

    /// Whether this device can import dmabufs ([`import_dmabuf`](Self::import_dmabuf)).
    /// An app that offers its device to a producer — a web engine — checks
    /// this before asking it for dmabufs rather than shared memory.
    pub fn can_import_dmabuf(&self) -> bool {
        self.dmabuf
    }

    /// The queue family every submit goes to — the destination of an
    /// ownership transfer from `QUEUE_FAMILY_FOREIGN_EXT` when sampling a
    /// buffer another process keeps writing.
    pub fn queue_family(&self) -> u32 {
        self.queue_family
    }

    /// The depth format to build depth targets and depth-testing pipelines
    /// with. Depth-only, never a combined depth/stencil format — for that see
    /// [`depth_stencil_format`](Self::depth_stencil_format).
    pub fn depth_format(&self) -> vk::Format {
        self.depth_format
    }

    /// The format to build depth targets and pipelines with when a pass
    /// needs a stencil buffer: depth and 8 bits of stencil in one image.
    pub fn depth_stencil_format(&self) -> vk::Format {
        self.depth_stencil_format
    }

    /// Allocate a depth buffer with stencil, in
    /// [`depth_stencil_format`](Self::depth_stencil_format).
    pub fn create_depth_stencil_target(&self, extent: vk::Extent2D) -> Result<Target, String> {
        Target::depth(
            &self.device,
            &self.mem_props,
            extent,
            self.depth_stencil_format,
        )
    }

    /// Allocate a depth buffer in [`depth_format`](Self::depth_format). Like a
    /// colour target the app owns it: recreate it on resize, destroy it before
    /// dropping the context.
    pub fn create_depth_target(&self, extent: vk::Extent2D) -> Result<Target, String> {
        Target::depth(&self.device, &self.mem_props, extent, self.depth_format)
    }

    /// Allocate an offscreen render target. The app owns it: recreate it on
    /// resize, destroy it before dropping the context.
    pub fn create_target(
        &self,
        extent: vk::Extent2D,
        format: vk::Format,
    ) -> Result<Target, String> {
        Target::new(&self.device, &self.mem_props, extent, format)
    }

    /// A target filled with `pixels` (tightly packed, `extent` × 4 bytes for
    /// an RGBA format): a sampleable source for an effect.
    pub fn upload_target(
        &self,
        extent: vk::Extent2D,
        format: vk::Format,
        pixels: &[u8],
    ) -> Result<Target, String> {
        Ok(self
            .upload_targets(extent, format, &[pixels])?
            .pop()
            .expect("one in, one out"))
    }

    /// [`upload_target`](Self::upload_target) for many targets of one size
    /// and format in one submit: one staging buffer and one queue stall
    /// however many there are — what makes opening a drawing of a few
    /// hundred tiles quick. The targets come back in the order given, each
    /// in `TRANSFER_DST_OPTIMAL` (a pass's `reads` moves them on).
    pub fn upload_targets(
        &self,
        extent: vk::Extent2D,
        format: vk::Format,
        pixels: &[&[u8]],
    ) -> Result<Vec<Target>, String> {
        let mut targets = Vec::with_capacity(pixels.len());
        for _ in pixels {
            match self.create_target(extent, format) {
                Ok(t) => targets.push(t),
                Err(e) => {
                    targets
                        .iter()
                        .for_each(|t: &Target| t.destroy(&self.device));
                    return Err(e);
                }
            }
        }
        let refs: Vec<&Target> = targets.iter().collect();
        if let Err(e) = self.write_targets(&refs, pixels) {
            targets.iter().for_each(|t| t.destroy(&self.device));
            return Err(e);
        }
        Ok(targets)
    }

    /// Fill targets the caller already has (from a [`Slab`](super::Slab),
    /// say) with `pixels`, tightly packed, in one submit. Whatever they held
    /// is replaced; each is left in `TRANSFER_DST_OPTIMAL`. The targets must
    /// be distinct and not in use by a frame in flight.
    pub fn write_targets(&self, targets: &[&Target], pixels: &[&[u8]]) -> Result<(), String> {
        if targets.len() != pixels.len() {
            return Err(format!(
                "{} targets for {} images",
                targets.len(),
                pixels.len()
            ));
        }
        let total: usize = pixels.iter().map(|p| p.len()).sum();
        if total == 0 {
            return Ok(());
        }
        let staging = self.host_buffer(total as u64, vk::BufferUsageFlags::TRANSFER_SRC)?;
        let r = unsafe {
            self.device
                .map_memory(staging.1, 0, total as u64, vk::MemoryMapFlags::empty())
                .map_err(|e| format!("map: {e}"))
                .map(|p| {
                    let mut at = 0;
                    for px in pixels {
                        std::ptr::copy_nonoverlapping(
                            px.as_ptr(),
                            p.cast::<u8>().add(at),
                            px.len(),
                        );
                        at += px.len();
                    }
                    self.device.unmap_memory(staging.1);
                })
        }
        .and_then(|()| {
            self.submit_now(|d, cmd| unsafe {
                let mut offset = 0u64;
                for (t, px) in targets.iter().zip(pixels) {
                    let image = t.image();
                    barrier(
                        d,
                        cmd,
                        image,
                        vk::ImageLayout::UNDEFINED,
                        vk::ImageLayout::TRANSFER_DST_OPTIMAL,
                    );
                    let region = vk::BufferImageCopy::default()
                        .buffer_offset(offset)
                        .image_subresource(
                            vk::ImageSubresourceLayers::default()
                                .aspect_mask(vk::ImageAspectFlags::COLOR)
                                .layer_count(1),
                        )
                        .image_extent(vk::Extent3D {
                            width: t.extent.width,
                            height: t.extent.height,
                            depth: 1,
                        });
                    d.cmd_copy_buffer_to_image(
                        cmd,
                        staging.0,
                        image,
                        vk::ImageLayout::TRANSFER_DST_OPTIMAL,
                        &[region],
                    );
                    offset += px.len() as u64;
                }
            })
        });
        unsafe {
            self.device.destroy_buffer(staging.0, None);
            super::ledger::free(&self.device, staging.1);
        }
        r?;
        for t in targets {
            t.set_layout(vk::ImageLayout::TRANSFER_DST_OPTIMAL);
        }
        Ok(())
    }

    /// Copy a colour target back to the host: its pixels, tightly packed.
    /// Stalls the queue — for readback paths and tests, not per frame.
    pub fn read_target(&self, t: &Target) -> Result<Vec<u8>, String> {
        Ok(self
            .read_targets(&[t])?
            .pop()
            .expect("one target in, one out"))
    }

    /// [`read_target`](Self::read_target) for many targets in one submit:
    /// one queue stall however many there are, which is what makes reading
    /// back a few hundred canvas tiles quick. Each comes back tightly packed,
    /// in the order given, at its format's size a pixel (4 bytes for one
    /// this crate does not know). The targets must be distinct.
    pub fn read_targets(&self, ts: &[&Target]) -> Result<Vec<Vec<u8>>, String> {
        let bpp = |t: &Target| u64::from(upload::bytes_per_pixel(t.format).unwrap_or(4));
        let sizes: Vec<u64> = ts
            .iter()
            .map(|t| u64::from(t.extent.width) * u64::from(t.extent.height) * bpp(t))
            .collect();
        let total: u64 = sizes.iter().sum();
        if total == 0 {
            return Ok(ts.iter().map(|_| Vec::new()).collect());
        }
        let (buf, mem) = self.host_buffer(total, vk::BufferUsageFlags::TRANSFER_DST)?;
        let r = self.submit_now(|d, cmd| unsafe {
            let mut offset = 0;
            for (t, size) in ts.iter().zip(&sizes) {
                barrier(
                    d,
                    cmd,
                    t.image(),
                    t.layout(),
                    vk::ImageLayout::TRANSFER_SRC_OPTIMAL,
                );
                let region = vk::BufferImageCopy::default()
                    .buffer_offset(offset)
                    .image_subresource(
                        vk::ImageSubresourceLayers::default()
                            .aspect_mask(vk::ImageAspectFlags::COLOR)
                            .layer_count(1),
                    )
                    .image_extent(vk::Extent3D {
                        width: t.extent.width,
                        height: t.extent.height,
                        depth: 1,
                    });
                d.cmd_copy_image_to_buffer(
                    cmd,
                    t.image(),
                    vk::ImageLayout::TRANSFER_SRC_OPTIMAL,
                    buf,
                    &[region],
                );
                offset += size;
            }
        });
        let out = r.and_then(|()| unsafe {
            for t in ts {
                t.set_layout(vk::ImageLayout::TRANSFER_SRC_OPTIMAL);
            }
            let p = self
                .device
                .map_memory(mem, 0, total, vk::MemoryMapFlags::empty())
                .map_err(|e| format!("map: {e}"))?;
            let all = std::slice::from_raw_parts(p.cast::<u8>(), total as usize);
            let mut v = Vec::with_capacity(ts.len());
            let mut at = 0usize;
            for &size in &sizes {
                v.push(all[at..at + size as usize].to_vec());
                at += size as usize;
            }
            self.device.unmap_memory(mem);
            Ok(v)
        });
        unsafe {
            self.device.destroy_buffer(buf, None);
            super::ledger::free(&self.device, mem);
        }
        out
    }

    /// [`Target::from_dmabuf`] on this context's device.
    pub fn import_dmabuf(&self, d: &super::target::Dmabuf) -> Result<Target, String> {
        Target::from_dmabuf(&self.instance, &self.device, d)
    }

    /// [`Target::from_dmabuf_with`] on this context's device.
    pub fn import_dmabuf_with(
        &self,
        d: &super::target::Dmabuf,
        extra: vk::ImageUsageFlags,
    ) -> Result<Target, String> {
        Target::from_dmabuf_with(&self.instance, &self.device, d, extra)
    }

    /// A host-visible, coherent buffer of `size` bytes.
    fn host_buffer(
        &self,
        size: u64,
        usage: vk::BufferUsageFlags,
    ) -> Result<(vk::Buffer, vk::DeviceMemory), String> {
        unsafe {
            let buf = self
                .device
                .create_buffer(
                    &vk::BufferCreateInfo::default().size(size).usage(usage),
                    None,
                )
                .map_err(|e| format!("buffer: {e}"))?;
            let req = self.device.get_buffer_memory_requirements(buf);
            let want =
                vk::MemoryPropertyFlags::HOST_VISIBLE | vk::MemoryPropertyFlags::HOST_COHERENT;
            let Some(ty) = (0..self.mem_props.memory_type_count).find(|&i| {
                req.memory_type_bits & (1 << i) != 0
                    && self.mem_props.memory_types[i as usize]
                        .property_flags
                        .contains(want)
            }) else {
                self.device.destroy_buffer(buf, None);
                return Err("no host-visible memory".into());
            };
            match super::ledger::allocate(
                &self.device,
                &vk::MemoryAllocateInfo::default()
                    .allocation_size(req.size)
                    .memory_type_index(ty),
                "staging",
            ) {
                Ok(mem) => {
                    self.device
                        .bind_buffer_memory(buf, mem, 0)
                        .map_err(|e| format!("bind: {e}"))?;
                    Ok((buf, mem))
                }
                Err(e) => {
                    self.device.destroy_buffer(buf, None);
                    Err(format!("memory: {e}"))
                }
            }
        }
    }

    /// Record a one-shot command buffer and submit it without waiting. Later
    /// work on the queue sees its results through the barriers it records,
    /// so a texture copied here can be drawn in the next frame. Poll
    /// [`is_done`](Self::is_done), then [`release`](Self::release) it and
    /// whatever it read from.
    ///
    /// The [`Submission`] owns the work. Dropped unreleased, it is freed
    /// once the GPU has finished it, so one that is lost cannot pile up.
    pub fn submit_later<F>(&self, record: F) -> Result<Submission, String>
    where
        F: FnOnce(&ash::Device, vk::CommandBuffer),
    {
        unsafe {
            let cmd = self
                .device
                .allocate_command_buffers(
                    &vk::CommandBufferAllocateInfo::default()
                        .command_pool(self.upload_pool)
                        .level(vk::CommandBufferLevel::PRIMARY)
                        .command_buffer_count(1),
                )
                .map_err(|e| format!("upload cmd: {e}"))?[0];
            let run = || -> Result<vk::Fence, String> {
                self.device
                    .begin_command_buffer(
                        cmd,
                        &vk::CommandBufferBeginInfo::default()
                            .flags(vk::CommandBufferUsageFlags::ONE_TIME_SUBMIT),
                    )
                    .map_err(|e| format!("begin upload cmd: {e}"))?;
                record(&self.device, cmd);
                self.device
                    .end_command_buffer(cmd)
                    .map_err(|e| format!("end upload cmd: {e}"))?;
                let fence = self
                    .device
                    .create_fence(&vk::FenceCreateInfo::default(), None)
                    .map_err(|e| format!("upload fence: {e}"))?;
                let cmd_info = vk::CommandBufferSubmitInfo::default().command_buffer(cmd);
                let submit = vk::SubmitInfo2::default()
                    .command_buffer_infos(std::slice::from_ref(&cmd_info));
                if let Err(e) = self.device.queue_submit2(self.queue, &[submit], fence) {
                    self.device.destroy_fence(fence, None);
                    return Err(format!("upload submit: {e}"));
                }
                Ok(fence)
            };
            self.free_given_up_work();
            match run() {
                Ok(fence) => {
                    let held = std::sync::Arc::new(());
                    self.later.borrow_mut().push(LaterWork {
                        cmd,
                        fence,
                        held: held.clone(),
                    });
                    Ok(Submission { fence, _held: held })
                }
                Err(e) => {
                    self.device.free_command_buffers(self.upload_pool, &[cmd]);
                    Err(e)
                }
            }
        }
    }

    /// Whether the GPU has finished a [`submit_later`](Self::submit_later).
    /// A lost device counts as finished, so its resources can be let go.
    pub fn is_done(&self, s: &Submission) -> bool {
        self.fence_done(s.fence)
    }

    fn fence_done(&self, fence: vk::Fence) -> bool {
        !matches!(unsafe { self.device.get_fence_status(fence) }, Ok(false))
    }

    /// Free a finished [`submit_later`](Self::submit_later), or any once the
    /// device is idle.
    pub fn release(&self, s: Submission) {
        let mut later = self.later.borrow_mut();
        if let Some(at) = later.iter().position(|w| w.fence == s.fence) {
            let work = later.swap_remove(at);
            unsafe { self.free_work(&work) };
        }
    }

    /// Free the work whose [`Submission`]s were dropped, once the GPU is
    /// done with it: no one is left to release it.
    fn free_given_up_work(&self) {
        self.later.borrow_mut().retain(|w| {
            let given_up = std::sync::Arc::strong_count(&w.held) == 1;
            if !given_up || !self.fence_done(w.fence) {
                return true;
            }
            unsafe { self.free_work(w) };
            false
        });
    }

    /// Only once the GPU has finished `work`, or is idle.
    unsafe fn free_work(&self, work: &LaterWork) {
        unsafe {
            self.device.destroy_fence(work.fence, None);
            self.device
                .free_command_buffers(self.upload_pool, &[work.cmd]);
        }
    }

    /// Record a one-shot command buffer, submit it, and block until the GPU
    /// has finished it.
    ///
    /// **This stalls the queue**, so it is a load-time tool: uploading a mesh,
    /// filling a texture, generating mipmaps. Anything that happens per frame
    /// belongs in [`Frame::upload`], which rides along with the frame that is
    /// already being recorded.
    ///
    /// The wait is bounded (2 s): past it the GPU is presumed hung, the call
    /// fails with a logged warning, and the submitted work is abandoned.
    pub fn submit_now<F>(&self, record: F) -> Result<(), String>
    where
        F: FnOnce(&ash::Device, vk::CommandBuffer),
    {
        unsafe { self.submit_now_inner(record) }
    }

    unsafe fn submit_now_inner<F>(&self, record: F) -> Result<(), String>
    where
        F: FnOnce(&ash::Device, vk::CommandBuffer),
    {
        let cmd = self
            .device
            .allocate_command_buffers(
                &vk::CommandBufferAllocateInfo::default()
                    .command_pool(self.upload_pool)
                    .level(vk::CommandBufferLevel::PRIMARY)
                    .command_buffer_count(1),
            )
            .map_err(|e| format!("upload cmd: {e}"))?[0];

        // From here on every exit must free `cmd`, so the work is done in a
        // closure and the cleanup runs on both paths.
        let run = || -> Result<(), String> {
            self.device
                .begin_command_buffer(
                    cmd,
                    &vk::CommandBufferBeginInfo::default()
                        .flags(vk::CommandBufferUsageFlags::ONE_TIME_SUBMIT),
                )
                .map_err(|e| format!("begin upload cmd: {e}"))?;
            record(&self.device, cmd);
            self.device
                .end_command_buffer(cmd)
                .map_err(|e| format!("end upload cmd: {e}"))?;

            let fence = self
                .device
                .create_fence(&vk::FenceCreateInfo::default(), None)
                .map_err(|e| format!("upload fence: {e}"))?;
            let cmd_info = vk::CommandBufferSubmitInfo::default().command_buffer(cmd);
            let submit =
                vk::SubmitInfo2::default().command_buffer_infos(std::slice::from_ref(&cmd_info));
            let submitted = self
                .device
                .queue_submit2(self.queue, &[submit], fence)
                .map_err(|e| format!("upload submit: {e}"));
            if let Err(e) = submitted {
                self.device.destroy_fence(fence, None);
                return Err(e);
            }
            match self
                .device
                .wait_for_fences(&[fence], true, SUBMIT_TIMEOUT_NS)
            {
                Ok(()) => {
                    self.device.destroy_fence(fence, None);
                    Ok(())
                }
                // A hung GPU must not hang the caller — a compositor waits here
                // on its event loop. The fence and command buffer may still be
                // in flight, so they are leaked, not freed.
                Err(vk::Result::TIMEOUT) => {
                    crate::log_w!("Gpu", "fence wait timed out after 2s — GPU hung?");
                    Err(TIMED_OUT.into())
                }
                Err(e) => {
                    self.device.destroy_fence(fence, None);
                    Err(format!("upload wait: {e}"))
                }
            }
        };
        let result = run();
        if !matches!(&result, Err(e) if e == TIMED_OUT) {
            self.device.free_command_buffers(self.upload_pool, &[cmd]);
        }
        result
    }

    /// Create a device-local buffer holding `data`, staged through a temporary
    /// host buffer. Blocks — see [`submit_now`](Self::submit_now).
    ///
    /// `TRANSFER_DST` is added to `usage`, so a mesh is
    /// `VERTEX_BUFFER`/`INDEX_BUFFER` and nothing more. The returned buffer is
    /// the caller's to [`destroy_buffer`](upload::destroy_buffer).
    pub fn upload_buffer(
        &self,
        data: &[u8],
        usage: vk::BufferUsageFlags,
    ) -> Result<upload::Buffer, String> {
        let size = data.len() as u64;
        let dst = upload::create_device_buffer(&self.device, &self.mem_props, size, usage)?;
        let staging = upload::create_host_buffer(
            &self.device,
            &self.mem_props,
            size,
            vk::BufferUsageFlags::TRANSFER_SRC,
        )
        .and_then(|s| s.write_at(0, data).map(|()| s));
        let staging = match staging {
            Ok(s) => s,
            Err(e) => {
                unsafe { upload::destroy_buffer(&self.device, &dst) };
                return Err(e);
            }
        };

        let copied = self.submit_now(|device, cmd| unsafe {
            let region = vk::BufferCopy::default().size(size);
            device.cmd_copy_buffer(cmd, staging.buf, dst.buf, &[region]);
            // Make the copy visible to everything that follows. Fence-waiting
            // on the host orders the submits but is not itself a memory
            // dependency for the device, and this is paid once at load.
            let barrier = vk::BufferMemoryBarrier2::default()
                .src_stage_mask(vk::PipelineStageFlags2::TRANSFER)
                .src_access_mask(vk::AccessFlags2::TRANSFER_WRITE)
                .dst_stage_mask(vk::PipelineStageFlags2::ALL_COMMANDS)
                .dst_access_mask(vk::AccessFlags2::MEMORY_READ)
                .src_queue_family_index(vk::QUEUE_FAMILY_IGNORED)
                .dst_queue_family_index(vk::QUEUE_FAMILY_IGNORED)
                .buffer(dst.buf)
                .size(size);
            device.cmd_pipeline_barrier2(
                cmd,
                &vk::DependencyInfo::default()
                    .buffer_memory_barriers(std::slice::from_ref(&barrier)),
            );
        });

        unsafe { upload::destroy_buffer(&self.device, &staging) };
        match copied {
            Ok(()) => Ok(dst),
            Err(e) => {
                unsafe { upload::destroy_buffer(&self.device, &dst) };
                Err(e)
            }
        }
    }

    /// Whether `format` can have a mip chain generated for it — the blit that
    /// builds each level filters linearly, which not every format supports.
    ///
    /// [`upload_texture`](Self::upload_texture) checks this itself and falls
    /// back to a single level; call it directly only to decide something else.
    pub fn supports_mip_blit(&self, format: vk::Format) -> bool {
        let props = unsafe {
            self.instance
                .get_physical_device_format_properties(self.phys, format)
        };
        props.optimal_tiling_features.contains(
            vk::FormatFeatureFlags::BLIT_SRC
                | vk::FormatFeatureFlags::BLIT_DST
                | vk::FormatFeatureFlags::SAMPLED_IMAGE_FILTER_LINEAR,
        )
    }

    /// Create a texture from `pixels` and leave it sampleable, generating the
    /// mip chain if the desc asked for one. Blocks — see
    /// [`submit_now`](Self::submit_now).
    ///
    /// ```ignore
    /// let tex = gfx.upload_texture(
    ///     TextureDesc::color(w, h, vk::Format::R8G8B8A8_SRGB).with_mips(),
    ///     &pixels,
    /// )?;
    /// ```
    ///
    /// `pixels` is level 0 only, tightly packed: for an array or a volume,
    /// every layer or slice in order. A format whose blit cannot
    /// filter linearly degrades to one level rather than failing, with a word
    /// on stderr — a blurry-at-distance texture beats no texture.
    pub fn upload_texture(
        &self,
        desc: upload::TextureDesc,
        pixels: &[u8],
    ) -> Result<upload::Texture, String> {
        let mut desc = desc;
        if desc.mip_levels > 1 && !self.supports_mip_blit(desc.format) {
            eprintln!(
                "stage: {:?} cannot be linearly blitted on this device — \
                 uploading without mipmaps",
                desc.format
            );
            desc.mip_levels = 1;
        }
        if let Some(bpp) = upload::bytes_per_pixel(desc.format) {
            let count = desc.kind.count_at(0) as usize;
            let want = desc.width as usize * desc.height as usize * count * bpp as usize;
            if pixels.len() != want {
                return Err(format!(
                    "{} bytes for a {}x{} {:?} texture, want {want}",
                    pixels.len(),
                    desc.width,
                    desc.height,
                    desc.format
                ));
            }
        }

        let tex = upload::create_texture_with(&self.device, &self.mem_props, desc)?;
        let staging = upload::create_host_buffer(
            &self.device,
            &self.mem_props,
            pixels.len().max(1) as u64,
            vk::BufferUsageFlags::TRANSFER_SRC,
        )
        .and_then(|s| s.write_at(0, pixels).map(|()| s));
        let staging = match staging {
            Ok(s) => s,
            Err(e) => {
                unsafe { upload::destroy_texture(&self.device, &tex) };
                return Err(e);
            }
        };

        let level = upload::BoxCopy::level(&desc, 0);
        let done = self.submit_now(|device, cmd| {
            upload::record_upload_start(device, cmd, &tex);
            upload::record_box_copies(device, cmd, &tex, staging.buf, &[level]);
            upload::record_upload_finish(device, cmd, &tex, desc.width, desc.height, true);
        });

        unsafe { upload::destroy_buffer(&self.device, &staging) };
        match done {
            Ok(()) => Ok(tex),
            Err(e) => {
                unsafe { upload::destroy_texture(&self.device, &tex) };
                Err(e)
            }
        }
    }

    /// Replace a box of a sampleable texture with `pixels`: some rows of a
    /// mip level, in some layers of an array or slices of a volume. `desc`
    /// is what `tex` was made from, and `to.offset` is where in `pixels` the
    /// box's bytes start. Blocks — see [`submit_now`](Self::submit_now).
    ///
    /// Only the level named changes: the levels below it aren't rebuilt, so
    /// a mipped texture is written level by level. The texture must not be
    /// in use by a frame in flight.
    pub fn write_texture(
        &self,
        tex: &upload::Texture,
        desc: &upload::TextureDesc,
        to: upload::BoxCopy,
        pixels: &[u8],
    ) -> Result<(), String> {
        to.check(desc)?;
        if let Some(bpp) = upload::bytes_per_pixel(desc.format) {
            let want = to.width as u64 * to.height as u64 * to.depth as u64 * u64::from(bpp);
            if to.offset + want > pixels.len() as u64 {
                return Err(format!(
                    "{} bytes hold no {want}-byte box at {}",
                    pixels.len(),
                    to.offset
                ));
            }
        }
        let staging = upload::create_host_buffer(
            &self.device,
            &self.mem_props,
            pixels.len().max(1) as u64,
            vk::BufferUsageFlags::TRANSFER_SRC,
        )
        .and_then(|s| s.write_at(0, pixels).map(|()| s))?;
        let level = |old, new, src_access, dst_access| {
            vk::ImageMemoryBarrier2::default()
                .src_stage_mask(vk::PipelineStageFlags2::ALL_COMMANDS)
                .src_access_mask(src_access)
                .dst_stage_mask(vk::PipelineStageFlags2::ALL_COMMANDS)
                .dst_access_mask(dst_access)
                .old_layout(old)
                .new_layout(new)
                .image(tex.image)
                .subresource_range(
                    vk::ImageSubresourceRange::default()
                        .aspect_mask(vk::ImageAspectFlags::COLOR)
                        .base_mip_level(to.level)
                        .level_count(1)
                        .layer_count(vk::REMAINING_ARRAY_LAYERS),
                )
        };
        let done = self.submit_now(|device, cmd| unsafe {
            let to_dst = level(
                vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL,
                vk::ImageLayout::TRANSFER_DST_OPTIMAL,
                vk::AccessFlags2::empty(),
                vk::AccessFlags2::TRANSFER_WRITE,
            );
            device.cmd_pipeline_barrier2(
                cmd,
                &vk::DependencyInfo::default().image_memory_barriers(std::slice::from_ref(&to_dst)),
            );
            upload::record_box_copies(device, cmd, tex, staging.buf, &[to]);
            let back = level(
                vk::ImageLayout::TRANSFER_DST_OPTIMAL,
                vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL,
                vk::AccessFlags2::TRANSFER_WRITE,
                vk::AccessFlags2::SHADER_SAMPLED_READ,
            );
            device.cmd_pipeline_barrier2(
                cmd,
                &vk::DependencyInfo::default().image_memory_barriers(std::slice::from_ref(&back)),
            );
        });
        unsafe { upload::destroy_buffer(&self.device, &staging) };
        done
    }

    /// How a readback recorded with [`Frame::read_back`] stands. Never
    /// waits: until the GPU has run the frame that recorded it, the answer
    /// is [`Readback::Pending`].
    ///
    /// [`Readback::Done`] carries the pixels, and a failure its reason.
    /// Either ends the request: asked again, it is no longer known.
    pub fn poll_readback(&self, handle: &ReadbackHandle) -> Readback {
        let mut reads = self.readbacks.borrow_mut();
        let Some(at) = reads.iter().position(|r| r.read.id == handle.id) else {
            return Readback::Failed("no such readback is waiting".into());
        };
        if let ReadState::Waiting(fence) = reads[at].state {
            reads[at].state = match unsafe { self.device.get_fence_status(fence) } {
                Ok(false) => return Readback::Pending,
                Ok(true) => ReadState::Ready,
                Err(e) => ReadState::Failed(format!("readback: {e}")),
            };
        }
        let done = reads.swap_remove(at);
        drop(reads);
        let answer = match done.state {
            ReadState::Failed(why) => Readback::Failed(why),
            _ => {
                let bytes =
                    unsafe { std::slice::from_raw_parts(done.read.buf.mapped, done.read.len) };
                Readback::Done(bytes.to_vec())
            }
        };
        self.keep_spare(done.read.buf);
        answer
    }

    /// Keep a finished readback's buffer for the next of its size; the
    /// oldest kept makes room.
    fn keep_spare(&self, buf: upload::Buffer) {
        let mut spare = self.spare_reads.borrow_mut();
        if spare.len() == super::frame::SPARE_READS {
            let old = spare.remove(0);
            unsafe { upload::destroy_buffer(&self.device, &old) };
        }
        spare.push(buf);
    }

    /// Let go of the readbacks whose handles were dropped, once the GPU is
    /// done with them: no one can ask for their pixels.
    fn drop_given_up(&self) {
        let mut reads = self.readbacks.borrow_mut();
        let mut at = 0;
        while at < reads.len() {
            let waiting = matches!(reads[at].state, ReadState::Waiting(_));
            if waiting || !reads[at].read.given_up() {
                at += 1;
                continue;
            }
            let gone = reads.swap_remove(at);
            self.keep_spare(gone.read.buf);
        }
    }

    /// Track a submitted frame's readbacks until `fence` signals.
    fn track_reads(&self, reads: Vec<RecordedRead>, fence: vk::Fence) {
        // Every frame comes through here, which keeps both lists swept.
        self.drop_given_up();
        self.free_given_up_work();
        let waiting = reads.into_iter().map(|read| PendingRead {
            read,
            state: ReadState::Waiting(fence),
        });
        self.readbacks.borrow_mut().extend(waiting);
    }

    /// Settle every readback waiting on `fence`: ready, or failed with
    /// `error`. Called while the fence still speaks for their frame, before
    /// it is reset for the next or destroyed.
    fn settle_reads(&self, fence: vk::Fence, error: Option<&str>) {
        for r in self.readbacks.borrow_mut().iter_mut() {
            if matches!(r.state, ReadState::Waiting(f) if f == fence) {
                r.state = match error {
                    None => ReadState::Ready,
                    Some(e) => ReadState::Failed(e.into()),
                };
            }
        }
    }

    /// A sampler whose LOD range actually reaches `mip_levels`.
    ///
    /// The default `max_lod` is 0, so a mipped texture sampled through a
    /// default sampler silently uses level 0 and nothing else — the mips are
    /// built, paid for, and never read. Pass the texture's
    /// [`mip_levels`](upload::Texture::mip_levels) and the chain is used, with
    /// trilinear filtering between levels.
    ///
    /// Anisotropic filtering is turned on whenever the device supports it
    /// ([`Features::sampler_anisotropy`]), capped at 16x — past that the
    /// returns vanish while the bandwidth does not. It is what keeps a mipped
    /// floor sharp when viewed at a grazing angle, where an isotropic sampler
    /// has to pick one mip for a footprint that is long in one axis and narrow
    /// in the other, and blurs along the length of it.
    ///
    /// The caller owns the sampler and must destroy it.
    pub fn create_sampler(
        &self,
        filter: vk::Filter,
        address: vk::SamplerAddressMode,
        mip_levels: u32,
    ) -> Result<vk::Sampler, String> {
        let aniso = self.features.max_anisotropy.min(16.0);
        let info = vk::SamplerCreateInfo::default()
            .anisotropy_enable(self.features.sampler_anisotropy)
            .max_anisotropy(aniso)
            .mag_filter(filter)
            .min_filter(filter)
            .mipmap_mode(if mip_levels > 1 {
                vk::SamplerMipmapMode::LINEAR
            } else {
                vk::SamplerMipmapMode::NEAREST
            })
            .address_mode_u(address)
            .address_mode_v(address)
            .address_mode_w(address)
            .min_lod(0.0)
            .max_lod(mip_levels.max(1) as f32);
        unsafe { self.device.create_sampler(&info, None) }
            .map_err(|e| format!("create sampler: {e}"))
    }

    pub fn recreate_swapchain(&mut self, extent: (u32, u32)) -> Result<(), String> {
        let mut w = std::mem::replace(&mut self.primary, Window::husk());
        let r = self.recreate_swapchain_in(&mut w, extent);
        self.primary = w;
        r
    }

    /// [`recreate_swapchain`](Self::recreate_swapchain) for any window.
    pub fn recreate_swapchain_in(&self, w: &mut Window, extent: (u32, u32)) -> Result<(), String> {
        if w.surface == vk::SurfaceKHR::null() {
            return Err("a headless context has no swapchain".into());
        }
        unsafe {
            self.device.device_wait_idle().ok();
        }
        let old = w.swapchain.handle;
        let mode = self.wanted_mode_in(w)?;
        let new = Swapchain::new(
            &self.device,
            &self.swapchain_loader,
            &self.surface_loader,
            self.phys,
            w.surface,
            extent,
            mode,
            old,
        )?;
        if new.mode != w.swapchain.mode {
            crate::log_d!(
                "Gpu",
                "present mode {:?} -> {:?} (resizing: {})",
                w.swapchain.mode,
                new.mode,
                w.resizing
            );
        }
        let mut old_sc = std::mem::replace(&mut w.swapchain, new);
        unsafe {
            old_sc.destroy(&self.device, &self.swapchain_loader);
            for s in w.present_sems.drain(..) {
                self.device.destroy_semaphore(s, None);
            }
        }
        w.present_sems = Self::make_present_sems(&self.device, w.swapchain.images.len())?;
        w.stale = false;
        w.repick = false;
        Ok(())
    }

    /// The present mode the primary window's policy picks now, from what its
    /// surface offers.
    pub(crate) fn wanted_mode(&self) -> Result<vk::PresentModeKHR, String> {
        self.wanted_mode_in(&self.primary)
    }

    /// Hand the primary window's policy the platform's `resizing`: whether
    /// the swapchain must be rebuilt for a new present mode. Asks the policy
    /// only when something it decides by changed.
    pub(crate) fn present_changed(&mut self, resizing: bool) -> Result<bool, String> {
        let w = &mut self.primary;
        if w.resizing == resizing && !w.repick {
            return Ok(false);
        }
        w.resizing = resizing;
        w.repick = false;
        Ok(self.wanted_mode()? != self.primary.swapchain.mode)
    }

    fn wanted_mode_in(&self, w: &Window) -> Result<vk::PresentModeKHR, String> {
        let supported = unsafe {
            self.surface_loader
                .get_physical_device_surface_present_modes(self.phys, w.surface)
        }
        .map_err(|e| format!("surface present modes: {e}"))?;
        Ok(present::resolve(w.present.as_ref(), w.resizing, &supported))
    }

    /// Record and present one frame. The closure declares the frame's passes;
    /// see [`super::frame`].
    ///
    /// Returns `Ok(false)` if the swapchain went out of date and must be
    /// recreated — nothing was presented in that case.
    pub fn frame<F>(&mut self, record: F) -> Result<bool, String>
    where
        F: FnOnce(&mut Frame<'_>) -> Result<(), String>,
    {
        let mut w = std::mem::replace(&mut self.primary, Window::husk());
        let r = unsafe { self.frame_inner(&mut w, u64::MAX, record) };
        self.primary = w;
        r.map(|p| p == Presented::Shown)
    }

    /// [`frame`](Self::frame) on any window.
    pub fn frame_in<F>(&self, w: &mut Window, record: F) -> Result<bool, String>
    where
        F: FnOnce(&mut Frame<'_>) -> Result<(), String>,
    {
        unsafe { self.frame_inner(w, u64::MAX, record) }.map(|p| p == Presented::Shown)
    }

    /// [`frame`](Self::frame) that never waits: when the GPU or the
    /// compositor is not ready it records nothing and says
    /// [`Presented::Busy`]. For a loop that shares its thread with work the
    /// frame itself depends on — a web engine whose buffers are handed back
    /// from the same loop — where blocking would deadlock. Pair it with
    /// `Fixed(MAILBOX)` ([`Window::set_present`]) so the present cannot
    /// block either.
    /// [`frame_in`](Self::frame_in) that never waits: for a further window,
    /// which must not hold up the main one when the compositor has no image
    /// free for it, such as while it is covered.
    pub fn try_frame_in<F>(&self, w: &mut Window, record: F) -> Result<Presented, String>
    where
        F: FnOnce(&mut Frame<'_>) -> Result<(), String>,
    {
        unsafe { self.frame_inner(w, 0, record) }
    }

    pub fn try_frame<F>(&mut self, record: F) -> Result<Presented, String>
    where
        F: FnOnce(&mut Frame<'_>) -> Result<(), String>,
    {
        let mut w = std::mem::replace(&mut self.primary, Window::husk());
        let r = unsafe { self.frame_inner(&mut w, 0, record) };
        self.primary = w;
        r
    }

    /// `wait` bounds both the frame-slot fence and the acquire, in
    /// nanoseconds; running out of it is [`Presented::Busy`].
    unsafe fn frame_inner<F>(
        &self,
        w: &mut Window,
        wait: u64,
        record: F,
    ) -> Result<Presented, String>
    where
        F: FnOnce(&mut Frame<'_>) -> Result<(), String>,
    {
        let r = unsafe { self.frame_present(w, wait, record) };
        if let Ok(Presented::OutOfDate) = r {
            w.stale = true;
        }
        r
    }

    unsafe fn frame_present<F>(
        &self,
        w: &mut Window,
        wait: u64,
        record: F,
    ) -> Result<Presented, String>
    where
        F: FnOnce(&mut Frame<'_>) -> Result<(), String>,
    {
        if w.frames.is_empty() {
            return Err("a headless context has no window; use frame_offscreen".into());
        }
        // Copy the handles out so the borrow of `w.frames` ends here.
        let (pool, cmd, image_available, fence) = {
            let f = &w.frames[w.frame_idx];
            (f.pool, f.cmd, f.image_available, f.fence)
        };
        let frame_idx = w.frame_idx;

        match self.device.wait_for_fences(&[fence], true, wait) {
            Ok(()) => {}
            Err(vk::Result::TIMEOUT) => return Ok(Presented::Busy),
            Err(e) => return Err(format!("wait fence: {e}")),
        }
        // The slot's last frame has run, and its fence is about to be reset.
        self.settle_reads(fence, None);

        // Nothing is reset before this succeeds, so a busy return leaves the
        // slot exactly as it was.
        let acquired = self.swapchain_loader.acquire_next_image(
            w.swapchain.handle,
            wait,
            image_available,
            vk::Fence::null(),
        );
        let (image_index, _suboptimal) = match acquired {
            Ok(v) => v,
            Err(vk::Result::ERROR_OUT_OF_DATE_KHR) => return Ok(Presented::OutOfDate),
            Err(vk::Result::NOT_READY | vk::Result::TIMEOUT) => return Ok(Presented::Busy),
            Err(e) => return Err(format!("acquire: {e}")),
        };
        self.device
            .reset_fences(&[fence])
            .map_err(|e| format!("reset fence: {e}"))?;

        self.device
            .reset_command_pool(pool, vk::CommandPoolResetFlags::empty())
            .map_err(|e| format!("reset pool: {e}"))?;
        self.device
            .begin_command_buffer(
                cmd,
                &vk::CommandBufferBeginInfo::default()
                    .flags(vk::CommandBufferUsageFlags::ONE_TIME_SUBMIT),
            )
            .map_err(|e| format!("begin cmd: {e}"))?;

        let image = w.swapchain.images[image_index as usize];
        let view = w.swapchain.views[image_index as usize];
        let extent = w.swapchain.extent;

        let mut frame = Frame::new(
            &self.device,
            &self.mem_props,
            cmd,
            frame_idx,
            (image, view, extent),
            &self.spare_reads,
        );
        let result = record(&mut frame);
        frame.finish();
        self.track_reads(frame.take_readbacks(), fence);

        self.device
            .end_command_buffer(cmd)
            .map_err(|e| format!("end cmd: {e}"))
            .inspect_err(|e| self.settle_reads(fence, Some(e)))?;

        // Submit even if the closure failed. The fence was already reset, so
        // skipping the submit would leave it unsignalled and deadlock the next
        // frame that reuses this slot. The app's error is returned below, after
        // the fence contract is honoured.
        let present_sem = w.present_sems[image_index as usize];
        let wait_info = vk::SemaphoreSubmitInfo::default()
            .semaphore(image_available)
            .stage_mask(vk::PipelineStageFlags2::COLOR_ATTACHMENT_OUTPUT);
        let signal_info = vk::SemaphoreSubmitInfo::default()
            .semaphore(present_sem)
            .stage_mask(vk::PipelineStageFlags2::ALL_COMMANDS);
        let cmd_info = vk::CommandBufferSubmitInfo::default().command_buffer(cmd);
        let submit = vk::SubmitInfo2::default()
            .wait_semaphore_infos(std::slice::from_ref(&wait_info))
            .command_buffer_infos(std::slice::from_ref(&cmd_info))
            .signal_semaphore_infos(std::slice::from_ref(&signal_info));
        self.device
            .queue_submit2(self.queue, &[submit], fence)
            .map_err(|e| format!("submit: {e}"))
            .inspect_err(|e| self.settle_reads(fence, Some(e)))?;

        w.frame_idx = (w.frame_idx + 1) % FRAMES_IN_FLIGHT;
        result?;

        let swapchains = [w.swapchain.handle];
        let indices = [image_index];
        let wait_sems = [present_sem];
        let present_info = vk::PresentInfoKHR::default()
            .wait_semaphores(&wait_sems)
            .swapchains(&swapchains)
            .image_indices(&indices);
        match self
            .swapchain_loader
            .queue_present(self.queue, &present_info)
        {
            Ok(false) => Ok(Presented::Shown),
            Ok(true) | Err(vk::Result::ERROR_OUT_OF_DATE_KHR) => Ok(Presented::OutOfDate),
            Err(e) => Err(format!("present: {e}")),
        }
    }

    /// Record one frame that draws only into [`Target`]s, submit it, and block
    /// until the GPU has finished it. Nothing is acquired or presented, so it
    /// works on a [`headless`](Self::headless) context as well as a windowed
    /// one, and it never comes back out of date the way
    /// [`frame`](Self::frame) can.
    ///
    /// The frame has no screen: a pass or an effect into
    /// [`Screen`](super::Screen) is an error. [`Frame::frame_idx`] is always
    /// 0, which is safe for per-frame buffers because nothing else is in
    /// flight by the time this returns — and, like
    /// [`submit_now`](Self::submit_now), **it stalls the queue**, so it is for
    /// a render taken once, not for a loop.
    pub fn frame_offscreen<F>(&self, record: F) -> Result<(), String>
    where
        F: FnOnce(&mut Frame<'_>) -> Result<(), String>,
    {
        let mut result = Ok(());
        // No fence outlives the wait, so the readbacks are tracked under a
        // null one and settled by how the submit went.
        let submitted = self.submit_now(|device, cmd| {
            let mut frame = Frame::new(
                device,
                &self.mem_props,
                cmd,
                0,
                Default::default(),
                &self.spare_reads,
            );
            result = record(&mut frame);
            frame.finish();
            self.track_reads(frame.take_readbacks(), vk::Fence::null());
        });
        self.settle_reads(
            vk::Fence::null(),
            submitted.as_ref().err().map(|e| e.as_str()),
        );
        submitted?;
        result
    }
}

/// Work submitted without waiting ([`Gfx::submit_later`]), to poll and
/// release.
///
/// It owns the work. Dropping it gives up knowing when the work is done,
/// and the context frees the work once the GPU has finished it.
#[must_use = "only this says when what the work read from can be freed"]
pub struct Submission {
    fence: vk::Fence,
    /// Shared with the context, which sees the work is given up when it
    /// holds the last of it.
    _held: std::sync::Arc<()>,
}

/// What the context keeps of a [`Submission`], to free.
pub(super) struct LaterWork {
    cmd: vk::CommandBuffer,
    fence: vk::Fence,
    held: std::sync::Arc<()>,
}

/// An offscreen frame submitted without waiting
/// ([`Gfx::frame_offscreen_async`]): its command buffer, to give back with
/// [`Gfx::release_submitted`] once the caller's fence has signalled.
#[must_use = "release it with Gfx::release_submitted once its fence signals"]
pub struct Submitted {
    cmd: vk::CommandBuffer,
    /// What it was submitted with, to settle its readbacks on release.
    fence: vk::Fence,
}

impl Gfx {
    /// [`frame_offscreen`](Self::frame_offscreen) without the wait: record,
    /// submit signalling `fence` (the caller's — unsignalled, and exportable
    /// if the caller wants a sync_file of it), and return at once. The frame
    /// is recorded as `frame_idx`, so per-frame resources (a renderer's
    /// vertex buffers) are the caller's to rotate and to fence before reuse.
    /// For a compositor: the GPU renders while the event loop carries on, and
    /// the display waits on the fence instead (KMS IN_FENCE_FD).
    ///
    /// A readback the frame records is ready once `fence` signals, so poll
    /// it to an end before resetting or destroying the fence.
    pub fn frame_offscreen_async<F>(
        &self,
        frame_idx: usize,
        fence: vk::Fence,
        record: F,
    ) -> Result<Submitted, String>
    where
        F: FnOnce(&mut Frame<'_>) -> Result<(), String>,
    {
        unsafe {
            let cmd = self
                .device
                .allocate_command_buffers(
                    &vk::CommandBufferAllocateInfo::default()
                        .command_pool(self.upload_pool)
                        .level(vk::CommandBufferLevel::PRIMARY)
                        .command_buffer_count(1),
                )
                .map_err(|e| format!("frame cmd: {e}"))?[0];
            let run = || -> Result<(), String> {
                self.device
                    .begin_command_buffer(
                        cmd,
                        &vk::CommandBufferBeginInfo::default()
                            .flags(vk::CommandBufferUsageFlags::ONE_TIME_SUBMIT),
                    )
                    .map_err(|e| format!("begin frame cmd: {e}"))?;
                let mut frame = Frame::new(
                    &self.device,
                    &self.mem_props,
                    cmd,
                    frame_idx,
                    Default::default(),
                    &self.spare_reads,
                );
                let recorded = record(&mut frame);
                frame.finish();
                self.track_reads(frame.take_readbacks(), fence);
                self.device
                    .end_command_buffer(cmd)
                    .map_err(|e| format!("end frame cmd: {e}"))?;
                recorded?;
                let cmd_info = vk::CommandBufferSubmitInfo::default().command_buffer(cmd);
                let submit = vk::SubmitInfo2::default()
                    .command_buffer_infos(std::slice::from_ref(&cmd_info));
                self.device
                    .queue_submit2(self.queue, &[submit], fence)
                    .map_err(|e| format!("frame submit: {e}"))
            };
            match run() {
                Ok(()) => Ok(Submitted { cmd, fence }),
                Err(e) => {
                    // Never submitted: nothing can be using it.
                    self.settle_reads(fence, Some(&e));
                    self.device.free_command_buffers(self.upload_pool, &[cmd]);
                    Err(e)
                }
            }
        }
    }

    /// Give back a [`Submitted`] frame's command buffer. Only once the fence
    /// it was submitted with has signalled.
    pub fn release_submitted(&self, s: Submitted) {
        // The frame has run, so its readbacks are ready whether or not
        // anyone polled them, and those given up can be let go.
        self.settle_reads(s.fence, None);
        self.drop_given_up();
        unsafe { self.device.free_command_buffers(self.upload_pool, &[s.cmd]) };
    }
}

impl Gfx {
    /// Destroy every Vulkan object this context owns, leaving the struct a
    /// husk of dangling handles.
    ///
    /// Split out of [`Drop`] so [`reinit`](Self::reinit) can tear the context
    /// down and build a fresh one into the same binding. Nothing but those two
    /// may call it, and the husk must be either dropped-without-Drop
    /// (`mem::forget`) or immediately overwritten.
    unsafe fn destroy_inner(&mut self) {
        if self.dead {
            return;
        }
        self.dead = true;
        unsafe {
            self.device.device_wait_idle().ok();
            for r in self.readbacks.borrow_mut().drain(..) {
                upload::destroy_buffer(&self.device, &r.read.buf);
            }
            for b in self.spare_reads.borrow_mut().drain(..) {
                upload::destroy_buffer(&self.device, &b);
            }
            // The pool frees their command buffers.
            for work in self.later.borrow_mut().drain(..) {
                self.device.destroy_fence(work.fence, None);
            }
            let mut w = std::mem::replace(&mut self.primary, Window::husk());
            Self::destroy_window_parts(&self.device, &self.swapchain_loader, &mut w);
            self.device.destroy_command_pool(self.upload_pool, None);
            if !self.owned {
                return; // an adopted device and instance are not ours to free
            }
            self.device.destroy_device(None);
            // Headless has no surface, and no surface extension to destroy one
            // with.
            if w.surface != vk::SurfaceKHR::null() {
                self.surface_loader.destroy_surface(w.surface, None);
            }
            if let Some((loader, messenger)) = self.debug.take() {
                loader.destroy_debug_utils_messenger(messenger, None);
            }
            self.instance.destroy_instance(None);
        }
    }

    /// Tear this context down and build a fresh one in its place, on the same
    /// window surface. A headless context is rebuilt headless, and
    /// `surface_ptr` and `extent` are ignored.
    ///
    /// For recovering from state that outlived a suspend: a hibernate/resume
    /// cycle can leave the kernel's per-fd GPU bookkeeping stale, and only
    /// closing the DRM fd — which happens when the device and instance go —
    /// clears it. [`recreate_swapchain`](Self::recreate_swapchain) is not
    /// enough; it keeps the same fd.
    ///
    /// **Everything derived from the old device must already be destroyed** —
    /// renderers, textures, descriptor sets — because this frees the device out
    /// from under them. The old context is destroyed *before* the new one is
    /// built, deliberately: two swapchains on one `wl_surface` is not safe, so
    /// they must never overlap.
    pub fn reinit(
        &mut self,
        app_name: &str,
        surface_ptr: *mut c_void,
        extent: (u32, u32),
    ) -> Result<(), String> {
        if !self.owned {
            return Err("an adopted context cannot be rebuilt".into());
        }
        let wanted = self.wanted;
        self.rebuild(app_name, surface_ptr, extent, wanted)
    }

    /// [`reinit`](Self::reinit) onto another GPU: `device` as for
    /// [`new_on`](Self::new_on). The same contract — everything derived from
    /// the old device must already be destroyed.
    pub fn retarget(
        &mut self,
        app_name: &str,
        surface_ptr: *mut c_void,
        extent: (u32, u32),
        device: Option<u64>,
    ) -> Result<(), String> {
        if !self.owned {
            return Err("an adopted context cannot be rebuilt".into());
        }
        self.rebuild(app_name, surface_ptr, extent, device)
    }

    fn rebuild(
        &mut self,
        app_name: &str,
        surface_ptr: *mut c_void,
        extent: (u32, u32),
        wanted: Option<u64>,
    ) -> Result<(), String> {
        // The same connection the old context was made on: the surface being
        // reused lives on it, so the fresh context could not go anywhere else.
        let conn = self.conn.clone();
        let present = std::mem::replace(&mut self.primary.present, Box::new(MailboxWhileResizing));
        let resizing = self.primary.resizing;
        unsafe { self.destroy_inner() };
        // `self` is now an inert husk: `dead` makes its `Drop` a no-op, so the
        // `?` below can leave it in place for the caller to drop without
        // freeing anything twice. That is the whole reason for the flag.
        let on = conn.as_ref().map(|c| (c, surface_ptr, extent));
        let fresh = unsafe { Self::new_inner(app_name, on, wanted) }?;
        *self = fresh;
        // The window's policy carries over; a fresh swapchain is FIFO.
        self.primary.present = present;
        self.primary.resizing = resizing;
        if self.primary.surface != vk::SurfaceKHR::null()
            && self.wanted_mode()? != self.primary.swapchain.mode
        {
            self.recreate_swapchain(extent)?;
        }
        Ok(())
    }
}

impl Drop for Gfx {
    fn drop(&mut self) {
        unsafe { self.destroy_inner() };
    }
}

/// A whole-image colour layout transition, waiting on everything before it.
unsafe fn barrier(
    d: &ash::Device,
    cmd: vk::CommandBuffer,
    image: vk::Image,
    old: vk::ImageLayout,
    new: vk::ImageLayout,
) {
    let b = vk::ImageMemoryBarrier2::default()
        .src_stage_mask(vk::PipelineStageFlags2::ALL_COMMANDS)
        .src_access_mask(vk::AccessFlags2::MEMORY_WRITE)
        .dst_stage_mask(vk::PipelineStageFlags2::ALL_COMMANDS)
        .dst_access_mask(vk::AccessFlags2::MEMORY_READ | vk::AccessFlags2::MEMORY_WRITE)
        .old_layout(old)
        .new_layout(new)
        .image(image)
        .subresource_range(
            vk::ImageSubresourceRange::default()
                .aspect_mask(vk::ImageAspectFlags::COLOR)
                .level_count(1)
                .layer_count(1),
        );
    unsafe {
        d.cmd_pipeline_barrier2(
            cmd,
            &vk::DependencyInfo::default().image_memory_barriers(std::slice::from_ref(&b)),
        )
    };
}

/// Loader globs (`VK_LOADER_DRIVERS_DISABLE`) for the Vulkan drivers of every
/// GPU vendor with no *internal* display device — so an eGPU's driver (NVIDIA
/// for a Core X with a 3090) is never loaded by an app unless it asks for
/// that GPU by name (`wanted`, the compositor's hint for its surface).
/// `None` when nothing needs disabling, or the user chose drivers themselves.
///
/// Decided by PCI vendor, from every display-class device under
/// `/sys/bus/pci/devices`, not by DRM card nodes: a GPU that has fallen off
/// the bus loses its card node but stays known to its driver, and loading that
/// driver then blocks in it (stuck in `nvkms_open_common` after a bad unplug).
fn external_only_icds(wanted: Option<u64>) -> Option<String> {
    if std::env::var_os("VK_LOADER_DRIVERS_SELECT").is_some()
        || std::env::var_os("VK_LOADER_DRIVERS_DISABLE").is_some()
    {
        return None;
    }
    // Asked for an external GPU by name: its driver has to load.
    if let Some(dev) = wanted {
        let sys = format!(
            "/sys/dev/char/{}:{}/device/removable",
            libc::major(dev as libc::dev_t),
            libc::minor(dev as libc::dev_t)
        );
        if std::fs::read_to_string(sys).is_ok_and(|r| r.trim() == "removable") {
            return None;
        }
    }
    icds_without_internal_gpu(std::path::Path::new("/sys/bus/pci/devices"))
}

/// The Vulkan loader globs (`VK_LOADER_DRIVERS_DISABLE`) for every GPU vendor
/// with no internal display device — what a [`Gfx`] skips by default. For a
/// process that creates its Vulkan instance some other way (a compositor's
/// renderer). `None` when there's nothing to
/// skip.
pub fn drivers_without_internal_gpu() -> Option<String> {
    icds_without_internal_gpu(std::path::Path::new("/sys/bus/pci/devices"))
}

/// [`external_only_icds`]' sysfs half, over `pci` (a `/sys/bus/pci/devices`).
fn icds_without_internal_gpu(pci: &std::path::Path) -> Option<String> {
    // PCI vendor -> globs over the ICD manifest names (radeon_icd…,
    // intel_icd…, nouveau_icd…, nvidia_icd.json).
    const VENDORS: &[(&str, &[&str])] = &[
        ("0x1002", &["*radeon*"]),
        ("0x8086", &["*intel*"]),
        ("0x10de", &["*nvidia*", "*nouveau*"]),
    ];
    let read = |p: std::path::PathBuf| {
        std::fs::read_to_string(p)
            .map(|v| v.trim().to_string())
            .ok()
    };
    let mut internal: Vec<String> = Vec::new();
    for e in std::fs::read_dir(pci).ok()?.flatten() {
        let dev = e.path();
        // Display controllers only (VGA, 3D, other): class 0x03xxxx.
        if !read(dev.join("class")).is_some_and(|c| c.starts_with("0x03")) {
            continue;
        }
        if read(dev.join("removable")).as_deref() == Some("removable") {
            continue;
        }
        if let Some(v) = read(dev.join("vendor")) {
            internal.push(v);
        }
    }
    let globs: Vec<&str> = VENDORS
        .iter()
        .filter(|(v, _)| !internal.iter().any(|i| i == v))
        .flat_map(|(_, g)| g.iter().copied())
        .collect();
    (!globs.is_empty()).then(|| globs.join(","))
}

#[cfg(test)]
mod icd_tests {
    use super::icds_without_internal_gpu;

    fn dev(root: &std::path::Path, addr: &str, class: &str, vendor: &str, removable: bool) {
        let d = root.join(addr);
        std::fs::create_dir_all(&d).unwrap();
        std::fs::write(d.join("class"), format!("{class}\n")).unwrap();
        std::fs::write(d.join("vendor"), format!("{vendor}\n")).unwrap();
        if removable {
            std::fs::write(d.join("removable"), "removable\n").unwrap();
        }
    }

    /// The laptop: an internal AMD iGPU, and an eGPU's NVIDIA card (VGA plus
    /// its HDMI audio), whatever state its DRM node is in. Only AMD's driver
    /// may load; NVIDIA's and nouveau's are disabled, and so is Intel's
    /// (no Intel GPU at all).
    #[test]
    fn only_internal_vendors_drivers_load() {
        let root = std::env::temp_dir().join(format!("icd-test-{}", std::process::id()));
        dev(&root, "0000:c2:00.0", "0x030000", "0x1002", false);
        dev(&root, "0000:65:00.0", "0x030000", "0x10de", true);
        dev(&root, "0000:65:00.1", "0x040300", "0x10de", true);
        dev(&root, "0000:00:14.0", "0x0c0330", "0x8086", false); // a USB controller
        let got = icds_without_internal_gpu(&root).unwrap();
        assert!(
            got.contains("*nvidia*") && got.contains("*nouveau*"),
            "{got}"
        );
        assert!(
            got.contains("*intel*"),
            "an Intel USB controller is no GPU: {got}"
        );
        assert!(!got.contains("*radeon*"), "{got}");
        std::fs::remove_dir_all(&root).unwrap();
    }

    /// A desktop with an internal NVIDIA card keeps NVIDIA's driver.
    #[test]
    fn an_internal_nvidia_keeps_its_driver() {
        let root = std::env::temp_dir().join(format!("icd-test-nv-{}", std::process::id()));
        dev(&root, "0000:01:00.0", "0x030000", "0x10de", false);
        let got = icds_without_internal_gpu(&root).unwrap();
        assert!(!got.contains("*nvidia*"), "{got}");
        std::fs::remove_dir_all(&root).unwrap();
    }
}

/// A physical device's DRM render and primary nodes as `dev_t`s, when the
/// driver offers `VK_EXT_physical_device_drm` (Mesa and NVIDIA both do).
unsafe fn drm_nodes(
    instance: &ash::Instance,
    phys: vk::PhysicalDevice,
) -> (Option<u64>, Option<u64>) {
    let has = unsafe { instance.enumerate_device_extension_properties(phys) }
        .map(|exts| {
            exts.iter()
                .any(|e| e.extension_name_as_c_str() == Ok(ash::ext::physical_device_drm::NAME))
        })
        .unwrap_or(false);
    if !has {
        return (None, None);
    }
    let mut drm = vk::PhysicalDeviceDrmPropertiesEXT::default();
    let mut props = vk::PhysicalDeviceProperties2::default().push_next(&mut drm);
    unsafe { instance.get_physical_device_properties2(phys, &mut props) };
    let node = |has: vk::Bool32, major: i64, minor: i64| {
        (has == vk::TRUE).then(|| libc::makedev(major as u32, minor as u32) as u64)
    };
    (
        node(drm.has_render, drm.render_major, drm.render_minor),
        node(drm.has_primary, drm.primary_major, drm.primary_minor),
    )
}
