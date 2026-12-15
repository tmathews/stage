//! Offscreen render targets.
//!
//! A [`Target`] is an image the app can both render into and sample from,
//! which is what makes multi-pass work possible: you cannot sample the image you
//! are currently rendering into, so anything you want to post-process has to
//! land in a target first.
//!
//! [`Target::new`] makes a colour target; [`Target::depth`] makes a depth
//! buffer, which a pass attaches with
//! [`PassBuilder::depth`](super::frame::PassBuilder::depth). Both are sampleable
//! — a depth target is how a shadow map gets read back. A depth target in a
//! combined depth/stencil format also gives its pass a stencil buffer.
//!
//! Targets track their own Vulkan image layout so [`super::frame::Frame`] can
//! insert the right barriers on its own — the app declares what it draws and
//! what it reads, never a barrier.

use std::cell::Cell;
use std::sync::atomic::{AtomicU64, Ordering};

use ash::vk;

use super::upload::{self, Texture};

static NEXT_TARGET_ID: AtomicU64 = AtomicU64::new(1);

/// A dmabuf to render into ([`Target::from_dmabuf`]): the first plane's fd,
/// the DRM format modifier, and each plane's (offset, stride).
pub struct Dmabuf {
    pub fd: std::os::fd::RawFd,
    pub width: u32,
    pub height: u32,
    pub format: vk::Format,
    pub modifier: u64,
    pub planes: Vec<(u64, u64)>,
}

pub struct Target {
    pub texture: Texture,
    pub extent: vk::Extent2D,
    pub format: vk::Format,
    /// Unique per allocation, never reused. Descriptor caches key on this rather
    /// than on the image view: a recreated target gets a fresh id, so a stale
    /// cache entry can never quietly match a new image that happened to land on
    /// the same handle.
    id: u64,
    /// Layout the image is in right now. Persists across frames — a target
    /// keeps whatever layout the last pass left it in, so the next barrier can
    /// state a truthful `old_layout` instead of discarding with UNDEFINED.
    layout: Cell<vk::ImageLayout>,
    /// `COLOR`, `DEPTH`, or `DEPTH | STENCIL`: every aspect the image has,
    /// which is what a barrier must name. Getting it wrong is a validation
    /// error rather than a compile one — so the target carries it instead of
    /// every call site restating it.
    aspect: vk::ImageAspectFlags,
    /// The view a pass attaches, when it isn't the one a shader samples: a
    /// depth/stencil target is attached by both aspects and sampled by depth
    /// alone.
    attach_view: Option<vk::ImageView>,
}

impl Target {
    /// What a colour target is for: attachment, sampling, and copies both
    /// ways (see [`Target::new`]). Shared with [`Slab`](super::Slab), whose
    /// targets are the same.
    pub(crate) const COLOR_USAGE: vk::ImageUsageFlags = vk::ImageUsageFlags::from_raw(
        vk::ImageUsageFlags::SAMPLED.as_raw()
            | vk::ImageUsageFlags::COLOR_ATTACHMENT.as_raw()
            | vk::ImageUsageFlags::TRANSFER_SRC.as_raw()
            | vk::ImageUsageFlags::TRANSFER_DST.as_raw(),
    );

    /// A target over a texture made elsewhere (a slab's slot).
    pub(crate) fn from_texture(
        texture: Texture,
        extent: vk::Extent2D,
        format: vk::Format,
        aspect: vk::ImageAspectFlags,
    ) -> Target {
        Target {
            texture,
            extent,
            format,
            id: NEXT_TARGET_ID.fetch_add(1, Ordering::Relaxed),
            layout: Cell::new(vk::ImageLayout::UNDEFINED),
            aspect,
            attach_view: None,
        }
    }

    /// Allocate a target usable as a colour attachment, a sampled texture, and
    /// the source of a copy. Contents start undefined; the first pass into it
    /// should clear, or fully cover it.
    ///
    /// `TRANSFER_SRC` costs nothing and is what lets a target be read back to
    /// the host — which is the only way to see what a renderer actually
    /// produced without a screen to look at. `TRANSFER_DST` lets one be filled
    /// from the host ([`Gfx::upload_target`](super::Gfx::upload_target)).
    pub fn new(
        device: &ash::Device,
        mem_props: &vk::PhysicalDeviceMemoryProperties,
        extent: vk::Extent2D,
        format: vk::Format,
    ) -> Result<Target, String> {
        Self::make(
            device,
            mem_props,
            extent,
            format,
            Self::COLOR_USAGE,
            vk::ImageAspectFlags::COLOR,
        )
    }

    /// Allocate a target a compute shader writes as a storage image, then
    /// any pass samples — and a render pass may draw into, or the host read
    /// back. Its format must support storage images (`R16G16B16A16_SFLOAT`,
    /// `R32_SFLOAT` and `R8G8B8A8_UNORM` always do).
    pub fn storage(
        device: &ash::Device,
        mem_props: &vk::PhysicalDeviceMemoryProperties,
        extent: vk::Extent2D,
        format: vk::Format,
    ) -> Result<Target, String> {
        Self::make(
            device,
            mem_props,
            extent,
            format,
            Self::COLOR_USAGE | vk::ImageUsageFlags::STORAGE,
            vk::ImageAspectFlags::COLOR,
        )
    }

    /// Allocate a depth buffer, usable as a depth attachment and as a sampled
    /// texture (a shadow map is read back in a later pass).
    ///
    /// `format` is depth-only ([`Gfx::depth_format`](super::Gfx::depth_format))
    /// or a combined depth/stencil format
    /// ([`Gfx::depth_stencil_format`](super::Gfx::depth_stencil_format)),
    /// which gives the pass a stencil buffer too. Either way a shader samples
    /// the depth. A stencil-only format is rejected.
    pub fn depth(
        device: &ash::Device,
        mem_props: &vk::PhysicalDeviceMemoryProperties,
        extent: vk::Extent2D,
        format: vk::Format,
    ) -> Result<Target, String> {
        if format == vk::Format::S8_UINT {
            return Err("S8_UINT has no depth; use a depth/stencil format".into());
        }
        let aspect = match has_stencil(format) {
            true => vk::ImageAspectFlags::DEPTH | vk::ImageAspectFlags::STENCIL,
            false => vk::ImageAspectFlags::DEPTH,
        };
        Self::make(
            device,
            mem_props,
            extent,
            format,
            // TRANSFER_SRC so depth can be read back: one pixel of it, copied
            // to a host buffer, is where the cursor is in the world, and it is
            // far cheaper than any of the alternatives. Free to ask for --
            // every implementation supports it on a depth format it supports
            // at all, and it does not change how the image is laid out.
            vk::ImageUsageFlags::SAMPLED
                | vk::ImageUsageFlags::DEPTH_STENCIL_ATTACHMENT
                | vk::ImageUsageFlags::TRANSFER_SRC,
            aspect,
        )
    }

    fn make(
        device: &ash::Device,
        mem_props: &vk::PhysicalDeviceMemoryProperties,
        extent: vk::Extent2D,
        format: vk::Format,
        usage: vk::ImageUsageFlags,
        aspect: vk::ImageAspectFlags,
    ) -> Result<Target, String> {
        let extent = vk::Extent2D {
            width: extent.width.max(1),
            height: extent.height.max(1),
        };
        // A sampled view names one aspect, so a depth/stencil target's own
        // view is of its depth, and a second view of both is what attaches.
        let both = aspect.contains(vk::ImageAspectFlags::STENCIL);
        let sampled = match both {
            true => vk::ImageAspectFlags::DEPTH,
            false => aspect,
        };
        let texture = upload::create_texture_with(
            device,
            mem_props,
            upload::TextureDesc::color(extent.width, extent.height, format)
                .usage(usage)
                .aspect(sampled),
        )?;
        super::ledger::relabel(device.handle(), texture.mem, "target");
        let attach_view = match both {
            false => None,
            true => {
                let info = vk::ImageViewCreateInfo::default()
                    .image(texture.image)
                    .view_type(vk::ImageViewType::TYPE_2D)
                    .format(format)
                    .subresource_range(
                        vk::ImageSubresourceRange::default()
                            .aspect_mask(aspect)
                            .level_count(1)
                            .layer_count(1),
                    );
                match unsafe { device.create_image_view(&info, None) } {
                    Ok(v) => Some(v),
                    Err(e) => {
                        unsafe { upload::destroy_texture(device, &texture) };
                        return Err(format!("depth/stencil view: {e}"));
                    }
                }
            }
        };
        Ok(Target {
            texture,
            extent,
            format,
            id: NEXT_TARGET_ID.fetch_add(1, Ordering::Relaxed),
            layout: Cell::new(vk::ImageLayout::UNDEFINED),
            aspect,
            attach_view,
        })
    }

    /// A colour target over a dmabuf someone else allocated — a compositor's
    /// buffer it will sample (zero-copy). The fd is duplicated; Vulkan owns the
    /// duplicate, the caller keeps its own. Needs the device's dmabuf
    /// extensions (`VK_EXT_external_memory_dma_buf`,
    /// `VK_EXT_image_drm_format_modifier`), which a compositor's device has.
    pub fn from_dmabuf(
        instance: &ash::Instance,
        device: &ash::Device,
        d: &Dmabuf,
    ) -> Result<Target, String> {
        Self::from_dmabuf_with(instance, device, d, vk::ImageUsageFlags::empty())
    }

    /// [`Target::from_dmabuf`] with `extra` usage on top of colour
    /// attachment — e.g. `TRANSFER_SRC` for a scanout buffer that is also
    /// read back (screenshots of a KMS output). The caller vouches the
    /// buffer's modifier supports it (a LINEAR dumb buffer does).
    pub fn from_dmabuf_with(
        instance: &ash::Instance,
        device: &ash::Device,
        d: &Dmabuf,
        extra: vk::ImageUsageFlags,
    ) -> Result<Target, String> {
        let fd_api = ash::khr::external_memory_fd::Device::new(instance, device);
        let planes: Vec<vk::SubresourceLayout> = d
            .planes
            .iter()
            .map(|&(offset, stride)| {
                vk::SubresourceLayout::default()
                    .offset(offset)
                    .row_pitch(stride)
            })
            .collect();
        let mut modifier = vk::ImageDrmFormatModifierExplicitCreateInfoEXT::default()
            .drm_format_modifier(d.modifier)
            .plane_layouts(&planes);
        let mut ext = vk::ExternalMemoryImageCreateInfo::default()
            .handle_types(vk::ExternalMemoryHandleTypeFlags::DMA_BUF_EXT);
        let info = vk::ImageCreateInfo::default()
            .push_next(&mut ext)
            .push_next(&mut modifier)
            .image_type(vk::ImageType::TYPE_2D)
            .format(d.format)
            .extent(vk::Extent3D {
                width: d.width,
                height: d.height,
                depth: 1,
            })
            .mip_levels(1)
            .array_layers(1)
            .samples(vk::SampleCountFlags::TYPE_1)
            .tiling(vk::ImageTiling::DRM_FORMAT_MODIFIER_EXT)
            .usage(vk::ImageUsageFlags::COLOR_ATTACHMENT | extra)
            .sharing_mode(vk::SharingMode::EXCLUSIVE)
            .initial_layout(vk::ImageLayout::UNDEFINED);
        unsafe {
            let image = device
                .create_image(&info, None)
                .map_err(|e| format!("dmabuf image: {e}"))?;
            let fail = |msg: String| {
                device.destroy_image(image, None);
                msg
            };
            let req = device.get_image_memory_requirements(image);
            let fd = libc::dup(d.fd);
            if fd < 0 {
                return Err(fail("dup dmabuf fd".into()));
            }
            let mut fd_props = vk::MemoryFdPropertiesKHR::default();
            if let Err(e) = fd_api.get_memory_fd_properties(
                vk::ExternalMemoryHandleTypeFlags::DMA_BUF_EXT,
                fd,
                &mut fd_props,
            ) {
                libc::close(fd);
                return Err(fail(format!("dmabuf fd properties: {e}")));
            }
            let bits = req.memory_type_bits & fd_props.memory_type_bits;
            if bits == 0 {
                libc::close(fd);
                return Err(fail("no memory type for the dmabuf".into()));
            }
            let mut dedicated = vk::MemoryDedicatedAllocateInfo::default().image(image);
            let mut import = vk::ImportMemoryFdInfoKHR::default()
                .handle_type(vk::ExternalMemoryHandleTypeFlags::DMA_BUF_EXT)
                .fd(fd);
            let alloc = vk::MemoryAllocateInfo::default()
                .push_next(&mut import)
                .push_next(&mut dedicated)
                .allocation_size(req.size)
                .memory_type_index(bits.trailing_zeros());
            let mem = match super::ledger::allocate(device, &alloc, "dmabuf-import") {
                Ok(m) => m, // the fd is Vulkan's now
                Err(e) => {
                    libc::close(fd);
                    return Err(fail(format!("import dmabuf: {e}")));
                }
            };
            if let Err(e) = device.bind_image_memory(image, mem, 0) {
                super::ledger::free(device, mem);
                return Err(fail(format!("bind dmabuf: {e}")));
            }
            let view_info = vk::ImageViewCreateInfo::default()
                .image(image)
                .view_type(vk::ImageViewType::TYPE_2D)
                .format(d.format)
                .subresource_range(
                    vk::ImageSubresourceRange::default()
                        .aspect_mask(vk::ImageAspectFlags::COLOR)
                        .level_count(1)
                        .layer_count(1),
                );
            let view = match device.create_image_view(&view_info, None) {
                Ok(v) => v,
                Err(e) => {
                    super::ledger::free(device, mem);
                    return Err(fail(format!("dmabuf view: {e}")));
                }
            };
            Ok(Target {
                texture: upload::Texture {
                    image,
                    mem,
                    view,
                    mip_levels: 1,
                    kind: upload::TextureKind::Flat,
                },
                extent: vk::Extent2D {
                    width: d.width,
                    height: d.height,
                },
                format: d.format,
                id: NEXT_TARGET_ID.fetch_add(1, Ordering::Relaxed),
                layout: Cell::new(vk::ImageLayout::UNDEFINED),
                aspect: vk::ImageAspectFlags::COLOR,
                attach_view: None,
            })
        }
    }

    /// True for a target made by [`Target::depth`].
    pub fn is_depth(&self) -> bool {
        self.aspect.contains(vk::ImageAspectFlags::DEPTH)
    }

    /// True for a depth target whose format carries stencil.
    pub fn has_stencil(&self) -> bool {
        self.aspect.contains(vk::ImageAspectFlags::STENCIL)
    }

    pub(crate) fn aspect(&self) -> vk::ImageAspectFlags {
        self.aspect
    }

    pub fn image(&self) -> vk::Image {
        self.texture.image
    }

    pub(crate) fn id(&self) -> u64 {
        self.id
    }

    /// The view a shader samples: the colour, or a depth target's depth.
    pub fn view(&self) -> vk::ImageView {
        self.texture.view
    }

    /// The view a pass attaches. [`view`](Self::view) for every target but a
    /// depth/stencil one, whose attachment names both aspects.
    pub fn attachment_view(&self) -> vk::ImageView {
        self.attach_view.unwrap_or(self.texture.view)
    }

    /// The layout the last pass (or [`set_layout`](Self::set_layout)) left
    /// the image in.
    pub fn layout(&self) -> vk::ImageLayout {
        self.layout.get()
    }

    /// Record a transition made outside this crate's frames — raw commands on
    /// a shared device (a compositor sampling the target in its own pass), so
    /// the next barrier here states a truthful old layout.
    pub fn set_layout(&self, layout: vk::ImageLayout) {
        self.layout.set(layout);
    }

    /// Free the image. The caller must have waited for the device to be idle.
    pub fn destroy(&self, device: &ash::Device) {
        unsafe {
            if let Some(view) = self.attach_view {
                device.destroy_image_view(view, None);
            }
            upload::destroy_texture(device, &self.texture)
        };
    }
}

/// Whether a depth format carries a stencil aspect alongside the depth one.
pub(crate) fn has_stencil(format: vk::Format) -> bool {
    matches!(
        format,
        vk::Format::D16_UNORM_S8_UINT
            | vk::Format::D24_UNORM_S8_UINT
            | vk::Format::D32_SFLOAT_S8_UINT
            | vk::Format::S8_UINT
    )
}
