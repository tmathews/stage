//! Buffer/texture creation and upload helpers. Allocation strategy is plain
//! vkAllocateMemory per resource — this app has a handful of allocations
//! total, far under maxMemoryAllocationCount.
//!
//! Buffers come in two flavours. A *host* buffer
//! ([`create_host_buffer`]) is host-visible, coherent and permanently
//! mapped: the right thing for data rewritten every frame, like the 2D
//! renderer's vertex stream. A *device* buffer ([`create_device_buffer`]) lives
//! in device-local memory the CPU cannot touch, and is filled once through a
//! staging copy — the right thing for a mesh loaded at startup and drawn for
//! the lifetime of the process. [`super::Gfx::upload_buffer`] does that whole
//! dance in one call.

use ash::vk;

pub struct Buffer {
    pub buf: vk::Buffer,
    pub mem: vk::DeviceMemory,
    pub size: u64,
    /// The persistent mapping, or null for a device-local buffer. Check
    /// [`Buffer::is_mapped`] before dereferencing; prefer
    /// [`Buffer::write_at`], which checks for you.
    pub mapped: *mut u8,
}

impl Buffer {
    /// Whether the CPU can write this buffer directly. False for device-local
    /// buffers, which must be filled through a staging copy.
    pub fn is_mapped(&self) -> bool {
        !self.mapped.is_null()
    }

    /// Copy `bytes` into the mapping at `offset`, refusing to write a
    /// device-local buffer or to run off the end of a host one.
    ///
    /// The memory is coherent, so there is no flush to remember.
    pub fn write_at(&self, offset: u64, bytes: &[u8]) -> Result<(), String> {
        if !self.is_mapped() {
            return Err("write_at on a device-local buffer — stage the copy instead".into());
        }
        if offset + bytes.len() as u64 > self.size {
            return Err(format!(
                "write of {} bytes at {offset} overruns a {}-byte buffer",
                bytes.len(),
                self.size
            ));
        }
        unsafe {
            std::ptr::copy_nonoverlapping(
                bytes.as_ptr(),
                self.mapped.add(offset as usize),
                bytes.len(),
            )
        };
        Ok(())
    }
}

pub struct Texture {
    pub image: vk::Image,
    pub mem: vk::DeviceMemory,
    /// Covers every mip level, so sampling one covers the whole chain.
    pub view: vk::ImageView,
    /// 1 for a plain texture. The sampler's `max_lod` must reach this for the
    /// smaller levels to ever be sampled — see
    /// [`Gfx::create_sampler`](super::Gfx::create_sampler).
    pub mip_levels: u32,
    /// Whether it is one image, an array of layers or a volume, which decides
    /// how a shader samples it and how a copy addresses it.
    pub kind: TextureKind,
}

/// A texture's shape beyond its width and height.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum TextureKind {
    /// One 2D image, sampled as `sampler2D`.
    #[default]
    Flat,
    /// This many 2D layers of one size, sampled as `sampler2DArray` by layer
    /// index. Layers don't blend into each other, so a flipbook's frames
    /// stay apart.
    Array(u32),
    /// A volume this many slices deep, sampled as `sampler3D`, which filters
    /// between slices. Each mip level halves the depth too.
    Volume(u32),
}

impl TextureKind {
    /// Array layers, for image creation and subresource ranges.
    fn layers(self) -> u32 {
        match self {
            TextureKind::Array(n) => n.max(1),
            _ => 1,
        }
    }

    /// Slices at `level`: a volume's depth halves with each level.
    fn depth_at(self, level: u32) -> u32 {
        match self {
            TextureKind::Volume(d) => (d.max(1) >> level).max(1),
            _ => 1,
        }
    }

    /// Layers or slices a copy can address along z at `level`.
    pub fn count_at(self, level: u32) -> u32 {
        match self {
            TextureKind::Flat => 1,
            TextureKind::Array(n) => n.max(1),
            TextureKind::Volume(_) => self.depth_at(level),
        }
    }
}

/// What a texture is made of. Built from one of the constructors below and
/// adjusted, rather than passed as eight positional arguments.
#[derive(Clone, Copy, Debug)]
pub struct TextureDesc {
    pub width: u32,
    pub height: u32,
    pub format: vk::Format,
    pub usage: vk::ImageUsageFlags,
    pub aspect: vk::ImageAspectFlags,
    pub mip_levels: u32,
    pub kind: TextureKind,
}

impl TextureDesc {
    /// A sampled colour texture filled by copy: one mip level, `COLOR` aspect.
    pub fn color(width: u32, height: u32, format: vk::Format) -> TextureDesc {
        TextureDesc {
            width: width.max(1),
            height: height.max(1),
            format,
            usage: vk::ImageUsageFlags::SAMPLED | vk::ImageUsageFlags::TRANSFER_DST,
            aspect: vk::ImageAspectFlags::COLOR,
            mip_levels: 1,
            kind: TextureKind::Flat,
        }
    }

    /// [`color`](Self::color) as an array of `layers` images.
    pub fn array(width: u32, height: u32, layers: u32, format: vk::Format) -> TextureDesc {
        TextureDesc {
            kind: TextureKind::Array(layers.max(1)),
            ..TextureDesc::color(width, height, format)
        }
    }

    /// [`color`](Self::color) as a volume `depth` slices deep.
    pub fn volume(width: u32, height: u32, depth: u32, format: vk::Format) -> TextureDesc {
        TextureDesc {
            kind: TextureKind::Volume(depth.max(1)),
            ..TextureDesc::color(width, height, format)
        }
    }

    /// Levels in this texture's full mip chain. A volume's depth counts, as
    /// it halves along with the width and height.
    fn full_chain(&self) -> u32 {
        mip_levels_for(self.width.max(self.kind.depth_at(0)), self.height)
    }

    /// Give it a full mip chain, down to 1x1.
    ///
    /// Adds `TRANSFER_SRC`, because each level is generated by blitting from
    /// the one above it — the image is its own blit source. Only level 0 is
    /// uploaded; [`Gfx::upload_texture`](super::Gfx::upload_texture) fills the
    /// rest.
    pub fn with_mips(mut self) -> TextureDesc {
        self.mip_levels = self.full_chain();
        self.usage |= vk::ImageUsageFlags::TRANSFER_SRC | vk::ImageUsageFlags::TRANSFER_DST;
        self
    }

    pub fn usage(mut self, usage: vk::ImageUsageFlags) -> TextureDesc {
        self.usage = usage;
        self
    }

    pub fn aspect(mut self, aspect: vk::ImageAspectFlags) -> TextureDesc {
        self.aspect = aspect;
        self
    }
}

/// Number of mip levels in a full chain for `width` x `height`, counting the
/// full-size level: halving until 1x1.
pub fn mip_levels_for(width: u32, height: u32) -> u32 {
    32 - width.max(height).max(1).leading_zeros()
}

pub fn find_memory_type(
    props: &vk::PhysicalDeviceMemoryProperties,
    type_bits: u32,
    flags: vk::MemoryPropertyFlags,
) -> Result<u32, String> {
    for i in 0..props.memory_type_count {
        if type_bits & (1 << i) != 0
            && props.memory_types[i as usize]
                .property_flags
                .contains(flags)
        {
            return Ok(i);
        }
    }
    Err("no suitable memory type".into())
}

/// Create a host-visible, coherent, persistently-mapped buffer.
pub fn create_host_buffer(
    device: &ash::Device,
    mem_props: &vk::PhysicalDeviceMemoryProperties,
    size: u64,
    usage: vk::BufferUsageFlags,
) -> Result<Buffer, String> {
    unsafe {
        let buf = device
            .create_buffer(
                &vk::BufferCreateInfo::default()
                    .size(size)
                    .usage(usage)
                    .sharing_mode(vk::SharingMode::EXCLUSIVE),
                None,
            )
            .map_err(|e| format!("create buffer: {e}"))?;
        let reqs = device.get_buffer_memory_requirements(buf);
        let mem_type = find_memory_type(
            mem_props,
            reqs.memory_type_bits,
            vk::MemoryPropertyFlags::HOST_VISIBLE | vk::MemoryPropertyFlags::HOST_COHERENT,
        )?;
        let mem = super::ledger::allocate(
            device,
            &vk::MemoryAllocateInfo::default()
                .allocation_size(reqs.size)
                .memory_type_index(mem_type),
            "host-buffer",
        )
        .map_err(|e| format!("allocate memory: {e}"))?;
        device
            .bind_buffer_memory(buf, mem, 0)
            .map_err(|e| format!("bind buffer: {e}"))?;
        let mapped = device
            .map_memory(mem, 0, vk::WHOLE_SIZE, vk::MemoryMapFlags::empty())
            .map_err(|e| format!("map memory: {e}"))? as *mut u8;
        Ok(Buffer {
            buf,
            mem,
            size,
            mapped,
        })
    }
}

/// Create a device-local buffer, fillable only through a staging copy —
/// `TRANSFER_DST` is added to `usage` for you. See
/// [`super::Gfx::upload_buffer`] for the copy.
///
/// Device-local memory is the fast side of the bus for the GPU to read, which
/// is what a mesh drawn every frame and never rewritten wants.
pub fn create_device_buffer(
    device: &ash::Device,
    mem_props: &vk::PhysicalDeviceMemoryProperties,
    size: u64,
    usage: vk::BufferUsageFlags,
) -> Result<Buffer, String> {
    if size == 0 {
        return Err("zero-sized buffer".into());
    }
    unsafe {
        let buf = device
            .create_buffer(
                &vk::BufferCreateInfo::default()
                    .size(size)
                    .usage(usage | vk::BufferUsageFlags::TRANSFER_DST)
                    .sharing_mode(vk::SharingMode::EXCLUSIVE),
                None,
            )
            .map_err(|e| format!("create device buffer: {e}"))?;

        // Every failure past this point owns the buffer, and the allocation
        // once it exists — so the tail is written as one fallible closure with
        // the teardown after it, rather than a `?` per line that leaks.
        let mut mem = vk::DeviceMemory::null();
        let built = (|| {
            let reqs = device.get_buffer_memory_requirements(buf);
            let mem_type = find_memory_type(
                mem_props,
                reqs.memory_type_bits,
                vk::MemoryPropertyFlags::DEVICE_LOCAL,
            )?;
            mem = super::ledger::allocate(
                device,
                &vk::MemoryAllocateInfo::default()
                    .allocation_size(reqs.size)
                    .memory_type_index(mem_type),
                "buffer",
            )
            .map_err(|e| format!("allocate device memory: {e}"))?;
            device
                .bind_buffer_memory(buf, mem, 0)
                .map_err(|e| format!("bind device buffer: {e}"))
        })();

        match built {
            Ok(()) => Ok(Buffer {
                buf,
                mem,
                size,
                mapped: std::ptr::null_mut(),
            }),
            Err(e) => {
                device.destroy_buffer(buf, None);
                if mem != vk::DeviceMemory::null() {
                    super::ledger::free(device, mem);
                }
                Err(e)
            }
        }
    }
}

/// # Safety
/// The device must be idle, or the buffer otherwise known to be unreferenced
/// by any pending command buffer.
pub unsafe fn destroy_buffer(device: &ash::Device, b: &Buffer) {
    device.destroy_buffer(b.buf, None);
    super::ledger::free(device, b.mem);
}

/// Create a device-local sampled colour texture for uploads (layout
/// UNDEFINED), with one mip level.
pub fn create_texture(
    device: &ash::Device,
    mem_props: &vk::PhysicalDeviceMemoryProperties,
    width: u32,
    height: u32,
    format: vk::Format,
) -> Result<Texture, String> {
    create_texture_with(device, mem_props, TextureDesc::color(width, height, format))
}

/// Create a device-local texture to a [`TextureDesc`] — explicit usage, aspect
/// and mip count. Render targets and depth buffers come through here, as does
/// anything wanting a mip chain.
pub fn create_texture_with(
    device: &ash::Device,
    mem_props: &vk::PhysicalDeviceMemoryProperties,
    desc: TextureDesc,
) -> Result<Texture, String> {
    let TextureDesc {
        width,
        height,
        format,
        usage,
        aspect,
        mip_levels,
        kind,
    } = desc;
    let mip_levels = mip_levels.clamp(1, desc.full_chain());
    let (image_type, view_type) = match kind {
        TextureKind::Flat => (vk::ImageType::TYPE_2D, vk::ImageViewType::TYPE_2D),
        TextureKind::Array(_) => (vk::ImageType::TYPE_2D, vk::ImageViewType::TYPE_2D_ARRAY),
        TextureKind::Volume(_) => (vk::ImageType::TYPE_3D, vk::ImageViewType::TYPE_3D),
    };
    unsafe {
        let image = device
            .create_image(
                &vk::ImageCreateInfo::default()
                    .image_type(image_type)
                    .format(format)
                    .extent(vk::Extent3D {
                        width,
                        height,
                        depth: kind.depth_at(0),
                    })
                    .mip_levels(mip_levels)
                    .array_layers(kind.layers())
                    .samples(vk::SampleCountFlags::TYPE_1)
                    .tiling(vk::ImageTiling::OPTIMAL)
                    .usage(usage)
                    .sharing_mode(vk::SharingMode::EXCLUSIVE)
                    .initial_layout(vk::ImageLayout::UNDEFINED),
                None,
            )
            .map_err(|e| format!("create image: {e}"))?;
        let reqs = device.get_image_memory_requirements(image);
        let mem_type = find_memory_type(
            mem_props,
            reqs.memory_type_bits,
            vk::MemoryPropertyFlags::DEVICE_LOCAL,
        )?;
        let mem = super::ledger::allocate(
            device,
            &vk::MemoryAllocateInfo::default()
                .allocation_size(reqs.size)
                .memory_type_index(mem_type),
            "texture",
        )
        .map_err(|e| format!("allocate image memory: {e}"))?;
        device
            .bind_image_memory(image, mem, 0)
            .map_err(|e| format!("bind image: {e}"))?;
        let view = device
            .create_image_view(
                &vk::ImageViewCreateInfo::default()
                    .image(image)
                    .view_type(view_type)
                    .format(format)
                    .subresource_range(
                        vk::ImageSubresourceRange::default()
                            .aspect_mask(aspect)
                            .level_count(mip_levels)
                            .layer_count(kind.layers()),
                    ),
                None,
            )
            .map_err(|e| format!("image view: {e}"))?;
        Ok(Texture {
            image,
            mem,
            view,
            mip_levels,
            kind,
        })
    }
}

pub unsafe fn destroy_texture(device: &ash::Device, t: &Texture) {
    device.destroy_image_view(t.view, None);
    device.destroy_image(t.image, None);
    super::ledger::free(device, t.mem);
}

/// Bytes per pixel for the formats this crate creates textures in, or `None`
/// for anything else — used to sanity-check an upload's length, not to be
/// exhaustive.
pub fn bytes_per_pixel(format: vk::Format) -> Option<u32> {
    Some(match format {
        vk::Format::R8_UNORM | vk::Format::R8_SRGB => 1,
        vk::Format::R8G8_UNORM | vk::Format::R16_UNORM => 2,
        vk::Format::R16G16_UNORM => 4,
        vk::Format::R8G8B8A8_UNORM
        | vk::Format::R8G8B8A8_SRGB
        | vk::Format::B8G8R8A8_UNORM
        | vk::Format::B8G8R8A8_SRGB
        | vk::Format::A2B10G10R10_UNORM_PACK32
        | vk::Format::A2R10G10B10_UNORM_PACK32 => 4,
        vk::Format::R16G16B16A16_SFLOAT | vk::Format::R16G16B16A16_UNORM => 8,
        vk::Format::R32G32B32A32_SFLOAT => 16,
        _ => return None,
    })
}

/// Fill mip levels 1.. by successively halving the level above, and leave the
/// whole image in `SHADER_READ_ONLY_OPTIMAL`.
///
/// Every level must already be in `TRANSFER_DST_OPTIMAL` with level 0 holding
/// the full-size image — which is the state
/// [`Gfx::upload_texture`](super::Gfx::upload_texture) leaves behind after its
/// copy, and it calls this for you.
///
/// The blit filters linearly, so the format must support
/// `SAMPLED_IMAGE_FILTER_LINEAR`; check with
/// [`Gfx::supports_mip_blit`](super::Gfx::supports_mip_blit) before asking for
/// a chain. A `mip_levels` of 1 still performs the final transition, so the
/// unmipped path needs no special case.
///
/// Every layer of an array is halved on its own, and a volume is halved in
/// depth too, as `kind` says.
pub fn record_generate_mipmaps(
    device: &ash::Device,
    cmd: vk::CommandBuffer,
    image: vk::Image,
    kind: TextureKind,
    width: u32,
    height: u32,
    mip_levels: u32,
) {
    let level_range = |base: u32, count: u32| {
        vk::ImageSubresourceRange::default()
            .aspect_mask(vk::ImageAspectFlags::COLOR)
            .base_mip_level(base)
            .level_count(count)
            .base_array_layer(0)
            .layer_count(kind.layers())
    };
    unsafe {
        let (mut w, mut h) = (width.max(1) as i32, height.max(1) as i32);
        for level in 1..mip_levels {
            // The level we are about to read from stops being a copy
            // destination and becomes a blit source.
            let to_src = vk::ImageMemoryBarrier2::default()
                .src_stage_mask(vk::PipelineStageFlags2::TRANSFER)
                .src_access_mask(vk::AccessFlags2::TRANSFER_WRITE)
                .dst_stage_mask(vk::PipelineStageFlags2::TRANSFER)
                .dst_access_mask(vk::AccessFlags2::TRANSFER_READ)
                .old_layout(vk::ImageLayout::TRANSFER_DST_OPTIMAL)
                .new_layout(vk::ImageLayout::TRANSFER_SRC_OPTIMAL)
                .image(image)
                .subresource_range(level_range(level - 1, 1));
            device.cmd_pipeline_barrier2(
                cmd,
                &vk::DependencyInfo::default().image_memory_barriers(std::slice::from_ref(&to_src)),
            );

            let (nw, nh) = ((w / 2).max(1), (h / 2).max(1));
            let layers = |level: u32| {
                vk::ImageSubresourceLayers::default()
                    .aspect_mask(vk::ImageAspectFlags::COLOR)
                    .mip_level(level)
                    .base_array_layer(0)
                    .layer_count(kind.layers())
            };
            let (d, nd) = (kind.depth_at(level - 1), kind.depth_at(level));
            let blit = vk::ImageBlit2::default()
                .src_subresource(layers(level - 1))
                .src_offsets([
                    vk::Offset3D { x: 0, y: 0, z: 0 },
                    vk::Offset3D {
                        x: w,
                        y: h,
                        z: d as i32,
                    },
                ])
                .dst_subresource(layers(level))
                .dst_offsets([
                    vk::Offset3D { x: 0, y: 0, z: 0 },
                    vk::Offset3D {
                        x: nw,
                        y: nh,
                        z: nd as i32,
                    },
                ]);
            device.cmd_blit_image2(
                cmd,
                &vk::BlitImageInfo2::default()
                    .src_image(image)
                    .src_image_layout(vk::ImageLayout::TRANSFER_SRC_OPTIMAL)
                    .dst_image(image)
                    .dst_image_layout(vk::ImageLayout::TRANSFER_DST_OPTIMAL)
                    .filter(vk::Filter::LINEAR)
                    .regions(std::slice::from_ref(&blit)),
            );
            (w, h) = (nw, nh);
        }

        // Everything above the last level is a blit source; the last was only
        // ever written. Two barriers, not one per level.
        let mut finals = Vec::with_capacity(2);
        if mip_levels > 1 {
            finals.push(
                vk::ImageMemoryBarrier2::default()
                    .src_stage_mask(vk::PipelineStageFlags2::TRANSFER)
                    .src_access_mask(vk::AccessFlags2::TRANSFER_READ)
                    .dst_stage_mask(vk::PipelineStageFlags2::FRAGMENT_SHADER)
                    .dst_access_mask(vk::AccessFlags2::SHADER_SAMPLED_READ)
                    .old_layout(vk::ImageLayout::TRANSFER_SRC_OPTIMAL)
                    .new_layout(vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL)
                    .image(image)
                    .subresource_range(level_range(0, mip_levels - 1)),
            );
        }
        finals.push(
            vk::ImageMemoryBarrier2::default()
                .src_stage_mask(vk::PipelineStageFlags2::TRANSFER)
                .src_access_mask(vk::AccessFlags2::TRANSFER_WRITE)
                .dst_stage_mask(vk::PipelineStageFlags2::FRAGMENT_SHADER)
                .dst_access_mask(vk::AccessFlags2::SHADER_SAMPLED_READ)
                .old_layout(vk::ImageLayout::TRANSFER_DST_OPTIMAL)
                .new_layout(vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL)
                .image(image)
                .subresource_range(level_range(mip_levels - 1, 1)),
        );
        device.cmd_pipeline_barrier2(
            cmd,
            &vk::DependencyInfo::default().image_memory_barriers(&finals),
        );
    }
}

/// A band of one mip level's rows in a staging buffer, for
/// [`record_texture_upload`]: the whole level when `y` is 0 and `height` is
/// the level's.
#[derive(Clone, Copy, Debug)]
pub struct LevelCopy {
    pub offset: u64,
    pub level: u32,
    /// The band's first row. A compressed level's bands start on a block.
    pub y: u32,
    pub width: u32,
    pub height: u32,
}

/// Record copying `levels` from `staging` into a freshly made `tex`, and
/// leave the whole texture sampleable. With `generate`, the levels below
/// level 0 are blitted from it; otherwise `levels` must cover every level
/// (a compressed texture brings its own).
///
/// A large texture can instead be copied over several submissions:
/// [`record_upload_start`] in the first, [`record_upload_copies`] in each,
/// and [`record_upload_finish`] in the last.
pub fn record_texture_upload(
    device: &ash::Device,
    cmd: vk::CommandBuffer,
    tex: &Texture,
    staging: vk::Buffer,
    levels: &[LevelCopy],
    generate: bool,
) {
    let (w, h) = levels.first().map_or((1, 1), |l| (l.width, l.height));
    record_upload_start(device, cmd, tex);
    record_upload_copies(device, cmd, tex, staging, levels);
    record_upload_finish(device, cmd, tex, w, h, generate);
}

/// Every level of a freshly made `tex` to `TRANSFER_DST`, ready for copies.
pub fn record_upload_start(device: &ash::Device, cmd: vk::CommandBuffer, tex: &Texture) {
    let all = vk::ImageSubresourceRange::default()
        .aspect_mask(vk::ImageAspectFlags::COLOR)
        .level_count(tex.mip_levels)
        .layer_count(tex.kind.layers());
    let to_dst = vk::ImageMemoryBarrier2::default()
        .src_stage_mask(vk::PipelineStageFlags2::TOP_OF_PIPE)
        .dst_stage_mask(vk::PipelineStageFlags2::TRANSFER)
        .dst_access_mask(vk::AccessFlags2::TRANSFER_WRITE)
        .old_layout(vk::ImageLayout::UNDEFINED)
        .new_layout(vk::ImageLayout::TRANSFER_DST_OPTIMAL)
        .image(tex.image)
        .subresource_range(all);
    unsafe {
        device.cmd_pipeline_barrier2(
            cmd,
            &vk::DependencyInfo::default().image_memory_barriers(std::slice::from_ref(&to_dst)),
        );
    }
}

/// Copy bands of rows into `tex`, which is in `TRANSFER_DST`. Bands never
/// overlap, so copies in separate submissions need no barrier between them.
pub fn record_upload_copies(
    device: &ash::Device,
    cmd: vk::CommandBuffer,
    tex: &Texture,
    staging: vk::Buffer,
    levels: &[LevelCopy],
) {
    let regions: Vec<_> = levels
        .iter()
        .map(|l| {
            vk::BufferImageCopy::default()
                .buffer_offset(l.offset)
                .image_subresource(
                    vk::ImageSubresourceLayers::default()
                        .aspect_mask(vk::ImageAspectFlags::COLOR)
                        .mip_level(l.level)
                        .layer_count(1),
                )
                .image_offset(vk::Offset3D {
                    x: 0,
                    y: l.y as i32,
                    z: 0,
                })
                .image_extent(vk::Extent3D {
                    width: l.width,
                    height: l.height,
                    depth: 1,
                })
        })
        .collect();
    if regions.is_empty() {
        return;
    }
    unsafe {
        device.cmd_copy_buffer_to_image(
            cmd,
            staging,
            tex.image,
            vk::ImageLayout::TRANSFER_DST_OPTIMAL,
            &regions,
        );
    }
}

/// After the last copy: build the mip chain from level 0 (`width` by
/// `height`) when `generate`, and leave every level sampleable.
pub fn record_upload_finish(
    device: &ash::Device,
    cmd: vk::CommandBuffer,
    tex: &Texture,
    width: u32,
    height: u32,
    generate: bool,
) {
    if generate || tex.mip_levels == 1 {
        record_generate_mipmaps(
            device,
            cmd,
            tex.image,
            tex.kind,
            width,
            height,
            tex.mip_levels,
        );
        return;
    }
    let all = vk::ImageSubresourceRange::default()
        .aspect_mask(vk::ImageAspectFlags::COLOR)
        .level_count(tex.mip_levels)
        .layer_count(tex.kind.layers());
    let ready = vk::ImageMemoryBarrier2::default()
        .src_stage_mask(vk::PipelineStageFlags2::TRANSFER)
        .src_access_mask(vk::AccessFlags2::TRANSFER_WRITE)
        .dst_stage_mask(vk::PipelineStageFlags2::FRAGMENT_SHADER)
        .dst_access_mask(vk::AccessFlags2::SHADER_SAMPLED_READ)
        .old_layout(vk::ImageLayout::TRANSFER_DST_OPTIMAL)
        .new_layout(vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL)
        .image(tex.image)
        .subresource_range(all);
    unsafe {
        device.cmd_pipeline_barrier2(
            cmd,
            &vk::DependencyInfo::default().image_memory_barriers(std::slice::from_ref(&ready)),
        );
    }
}

/// A box of one mip level in a staging buffer, for [`record_box_copies`]:
/// rows `y..y + height` of columns `x..x + width`, in `depth` layers of an
/// array or slices of a volume from `z`. A flat texture has `z` 0 and
/// `depth` 1.
///
/// The bytes are tightly packed from `offset`: rows top to bottom within a
/// layer or slice, and those in order.
#[derive(Clone, Copy, Debug)]
pub struct BoxCopy {
    pub offset: u64,
    pub level: u32,
    pub x: u32,
    pub y: u32,
    pub z: u32,
    pub width: u32,
    pub height: u32,
    pub depth: u32,
}

impl BoxCopy {
    /// All of `level` of a texture made from `desc`.
    pub fn level(desc: &TextureDesc, level: u32) -> BoxCopy {
        BoxCopy {
            offset: 0,
            level,
            x: 0,
            y: 0,
            z: 0,
            width: (desc.width >> level).max(1),
            height: (desc.height >> level).max(1),
            depth: desc.kind.count_at(level),
        }
    }

    /// An error unless the box lies inside its level of a texture made from
    /// `desc`. Checked here because a copy outside the image is a validation
    /// error that names neither the texture nor the box.
    pub fn check(&self, desc: &TextureDesc) -> Result<(), String> {
        let whole = BoxCopy::level(desc, self.level);
        let fits = |at: u32, len: u32, max: u32| len > 0 && at.checked_add(len) <= Some(max);
        if self.level >= desc.mip_levels.max(1)
            || !fits(self.x, self.width, whole.width)
            || !fits(self.y, self.height, whole.height)
            || !fits(self.z, self.depth, whole.depth)
        {
            return Err(format!(
                "box {}x{}x{} at ({}, {}, {}) is outside level {} of the texture",
                self.width, self.height, self.depth, self.x, self.y, self.z, self.level
            ));
        }
        Ok(())
    }
}

/// Copy boxes from `staging` into `tex`, whose levels named are in
/// `TRANSFER_DST`. Boxes in one call must not overlap.
pub fn record_box_copies(
    device: &ash::Device,
    cmd: vk::CommandBuffer,
    tex: &Texture,
    staging: vk::Buffer,
    boxes: &[BoxCopy],
) {
    // An array's z is a layer, named by the subresource; a volume's is a
    // slice, named by the offset.
    let array = matches!(tex.kind, TextureKind::Array(_));
    let regions: Vec<_> = boxes
        .iter()
        .map(|b| {
            let (layer, layers, z, depth) = match array {
                true => (b.z, b.depth, 0, 1),
                false => (0, 1, b.z, b.depth),
            };
            vk::BufferImageCopy::default()
                .buffer_offset(b.offset)
                .image_subresource(
                    vk::ImageSubresourceLayers::default()
                        .aspect_mask(vk::ImageAspectFlags::COLOR)
                        .mip_level(b.level)
                        .base_array_layer(layer)
                        .layer_count(layers),
                )
                .image_offset(vk::Offset3D {
                    x: b.x as i32,
                    y: b.y as i32,
                    z: z as i32,
                })
                .image_extent(vk::Extent3D {
                    width: b.width,
                    height: b.height,
                    depth,
                })
        })
        .collect();
    if regions.is_empty() {
        return;
    }
    unsafe {
        device.cmd_copy_buffer_to_image(
            cmd,
            staging,
            tex.image,
            vk::ImageLayout::TRANSFER_DST_OPTIMAL,
            &regions,
        );
    }
}

/// A pending copy of pixel bytes into a region of a texture, executed at the
/// start of the next recorded frame.
pub struct PendingUpload {
    pub texture_image: vk::Image,
    pub bytes: Vec<u8>,
    pub x: u32,
    pub y: u32,
    pub width: u32,
    pub height: u32,
    /// Whether the image is in SHADER_READ_ONLY layout already (false for a
    /// freshly created texture in UNDEFINED layout).
    pub initialized: bool,
}

/// Record all pending uploads into `cmd` using `staging` (grown by caller if
/// needed). Returns bytes consumed. Barriers: -> TRANSFER_DST, copy,
/// -> SHADER_READ_ONLY.
pub fn record_uploads(
    device: &ash::Device,
    cmd: vk::CommandBuffer,
    staging: &Buffer,
    uploads: &[PendingUpload],
) {
    if uploads.is_empty() {
        return;
    }
    unsafe {
        let mut offset: u64 = 0;
        // Copy all pixel data into the staging buffer first.
        for up in uploads {
            std::ptr::copy_nonoverlapping(
                up.bytes.as_ptr(),
                staging.mapped.add(offset as usize),
                up.bytes.len(),
            );
            offset += up.bytes.len() as u64;
            offset = (offset + 3) & !3; // keep 4-byte alignment for copies
        }

        // One barrier per *distinct* image, not per upload.
        //
        // A frame typically uploads many glyphs into the same atlas. Emitting a
        // barrier each would have the second one claim
        // `oldLayout = SHADER_READ_ONLY_OPTIMAL` for an image the first barrier
        // already moved to TRANSFER_DST — the layouts must describe the image's
        // actual state, and only the first transition is real. `initialized` is
        // taken from each image's first upload, which is its state on entry to
        // this command buffer.
        let mut images: Vec<(vk::Image, bool)> = Vec::new();
        for up in uploads {
            if !images.iter().any(|(img, _)| *img == up.texture_image) {
                images.push((up.texture_image, up.initialized));
            }
        }

        // Transition every target image to TRANSFER_DST.
        let barriers: Vec<vk::ImageMemoryBarrier2> = images
            .iter()
            .map(|&(image, initialized)| {
                vk::ImageMemoryBarrier2::default()
                    .src_stage_mask(vk::PipelineStageFlags2::FRAGMENT_SHADER)
                    .src_access_mask(if initialized {
                        vk::AccessFlags2::SHADER_SAMPLED_READ
                    } else {
                        vk::AccessFlags2::empty()
                    })
                    .dst_stage_mask(vk::PipelineStageFlags2::TRANSFER)
                    .dst_access_mask(vk::AccessFlags2::TRANSFER_WRITE)
                    .old_layout(if initialized {
                        vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL
                    } else {
                        vk::ImageLayout::UNDEFINED
                    })
                    .new_layout(vk::ImageLayout::TRANSFER_DST_OPTIMAL)
                    .image(image)
                    .subresource_range(
                        vk::ImageSubresourceRange::default()
                            .aspect_mask(vk::ImageAspectFlags::COLOR)
                            .level_count(1)
                            .layer_count(1),
                    )
            })
            .collect();
        device.cmd_pipeline_barrier2(
            cmd,
            &vk::DependencyInfo::default().image_memory_barriers(&barriers),
        );

        // Copies in one batch may run in any order, so one that overlaps an
        // earlier copy of the same image (a glyph over the atlas's first
        // clearing) waits for it behind a barrier. Copies that don't overlap,
        // which is nearly all of them, need none.
        let mut written: Vec<(vk::Image, [u32; 4])> = Vec::new();
        let mut offset: u64 = 0;
        for up in uploads {
            let rect = [up.x, up.y, up.x + up.width, up.y + up.height];
            let overlaps = |&(image, r): &(vk::Image, [u32; 4])| {
                image == up.texture_image
                    && rect[0] < r[2]
                    && r[0] < rect[2]
                    && rect[1] < r[3]
                    && r[1] < rect[3]
            };
            if written.iter().any(overlaps) {
                let wait = vk::ImageMemoryBarrier2::default()
                    .src_stage_mask(vk::PipelineStageFlags2::TRANSFER)
                    .src_access_mask(vk::AccessFlags2::TRANSFER_WRITE)
                    .dst_stage_mask(vk::PipelineStageFlags2::TRANSFER)
                    .dst_access_mask(vk::AccessFlags2::TRANSFER_WRITE)
                    .old_layout(vk::ImageLayout::TRANSFER_DST_OPTIMAL)
                    .new_layout(vk::ImageLayout::TRANSFER_DST_OPTIMAL)
                    .image(up.texture_image)
                    .subresource_range(
                        vk::ImageSubresourceRange::default()
                            .aspect_mask(vk::ImageAspectFlags::COLOR)
                            .level_count(1)
                            .layer_count(1),
                    );
                device.cmd_pipeline_barrier2(
                    cmd,
                    &vk::DependencyInfo::default()
                        .image_memory_barriers(std::slice::from_ref(&wait)),
                );
                written.retain(|(image, _)| *image != up.texture_image);
            }
            written.push((up.texture_image, rect));
            let region = vk::BufferImageCopy::default()
                .buffer_offset(offset)
                .image_subresource(
                    vk::ImageSubresourceLayers::default()
                        .aspect_mask(vk::ImageAspectFlags::COLOR)
                        .layer_count(1),
                )
                .image_offset(vk::Offset3D {
                    x: up.x as i32,
                    y: up.y as i32,
                    z: 0,
                })
                .image_extent(vk::Extent3D {
                    width: up.width,
                    height: up.height,
                    depth: 1,
                });
            device.cmd_copy_buffer_to_image(
                cmd,
                staging.buf,
                up.texture_image,
                vk::ImageLayout::TRANSFER_DST_OPTIMAL,
                &[region],
            );
            offset += up.bytes.len() as u64;
            offset = (offset + 3) & !3;
        }

        // Transition back to SHADER_READ_ONLY for sampling — again one barrier
        // per distinct image, for the same reason.
        let barriers: Vec<vk::ImageMemoryBarrier2> = images
            .iter()
            .map(|&(image, _)| {
                vk::ImageMemoryBarrier2::default()
                    .src_stage_mask(vk::PipelineStageFlags2::TRANSFER)
                    .src_access_mask(vk::AccessFlags2::TRANSFER_WRITE)
                    .dst_stage_mask(vk::PipelineStageFlags2::FRAGMENT_SHADER)
                    .dst_access_mask(vk::AccessFlags2::SHADER_SAMPLED_READ)
                    .old_layout(vk::ImageLayout::TRANSFER_DST_OPTIMAL)
                    .new_layout(vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL)
                    .image(image)
                    .subresource_range(
                        vk::ImageSubresourceRange::default()
                            .aspect_mask(vk::ImageAspectFlags::COLOR)
                            .level_count(1)
                            .layer_count(1),
                    )
            })
            .collect();
        device.cmd_pipeline_barrier2(
            cmd,
            &vk::DependencyInfo::default().image_memory_barriers(&barriers),
        );
    }
}

pub fn uploads_byte_size(uploads: &[super::upload::PendingUpload]) -> u64 {
    let mut total: u64 = 0;
    for up in uploads {
        total += up.bytes.len() as u64;
        total = (total + 3) & !3;
    }
    total
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mip_chain_lengths() {
        // Counting the full-size level: 1x1 has only itself.
        assert_eq!(mip_levels_for(1, 1), 1);
        assert_eq!(mip_levels_for(2, 2), 2);
        // 256 -> 128 -> .. -> 1 is nine levels.
        assert_eq!(mip_levels_for(256, 256), 9);
        // The longer side decides.
        assert_eq!(mip_levels_for(1024, 1), 11);
        assert_eq!(mip_levels_for(1, 1024), 11);
        // Non-powers of two round down: 100 -> 50 -> 25 -> 12 -> 6 -> 3 -> 1.
        assert_eq!(mip_levels_for(100, 100), 7);
        // Degenerate sizes still yield a usable level count.
        assert_eq!(mip_levels_for(0, 0), 1);
    }

    #[test]
    fn a_volume_halves_in_depth_and_an_array_keeps_its_layers() {
        let fmt = vk::Format::R8G8B8A8_UNORM;
        // The depth is the longest side, so it sets the chain's length.
        let v = TextureDesc::volume(4, 4, 16, fmt).with_mips();
        assert_eq!(v.mip_levels, 5);
        let l2 = BoxCopy::level(&v, 2);
        assert_eq!((l2.width, l2.height, l2.depth), (1, 1, 4));
        let a = TextureDesc::array(8, 8, 6, fmt).with_mips();
        assert_eq!(a.mip_levels, 4);
        assert_eq!(BoxCopy::level(&a, 3).depth, 6);
    }

    #[test]
    fn a_box_outside_its_level_is_refused() {
        let d = TextureDesc::array(8, 4, 3, vk::Format::R8G8B8A8_UNORM).with_mips();
        let whole = BoxCopy::level(&d, 1);
        assert!(whole.check(&d).is_ok());
        assert!(BoxCopy { x: 1, ..whole }.check(&d).is_err());
        assert!(BoxCopy {
            z: 2,
            depth: 2,
            ..whole
        }
        .check(&d)
        .is_err());
        assert!(BoxCopy { depth: 0, ..whole }.check(&d).is_err());
        assert!(BoxCopy { level: 4, ..whole }.check(&d).is_err());
    }

    #[test]
    fn with_mips_adds_the_transfer_usage_the_blit_needs() {
        let d = TextureDesc::color(256, 256, vk::Format::R8G8B8A8_UNORM).with_mips();
        assert_eq!(d.mip_levels, 9);
        assert!(d.usage.contains(vk::ImageUsageFlags::TRANSFER_SRC));
        assert!(d.usage.contains(vk::ImageUsageFlags::TRANSFER_DST));
        assert!(d.usage.contains(vk::ImageUsageFlags::SAMPLED));
    }
}
