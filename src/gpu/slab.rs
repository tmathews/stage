//! Many same-sized targets out of a few large allocations.
//!
//! Every [`Target::new`] is its own `vkAllocateMemory`, and with a lot of
//! memory already allocated that call costs tens of microseconds — a drawing
//! app making a few hundred tile textures in one frame (committing a wide
//! stroke) loses most of the frame to it. A slab allocates blocks of
//! `per_block` targets' worth at once and binds each new target's image into
//! a free slot, so making one is an image and a view, nothing more.
//!
//! All of a slab's targets share one extent and format. Hand them back with
//! [`Slab::free`] (any target may go there: one the slab did not make is just
//! destroyed), and like any destroy, only once no frame in flight still uses
//! it. A block whose every slot is free is given back to the driver, keeping
//! one block spare so a target freed and made again does not allocate.

use std::collections::HashMap;

use ash::vk;

use super::target::Target;
use super::upload::{self, Texture};

pub struct Slab {
    extent: vk::Extent2D,
    format: vk::Format,
    usage: vk::ImageUsageFlags,
    /// Bytes per slot: one image's size, rounded up to its alignment.
    stride: u64,
    type_index: u32,
    per_block: u32,
    /// `None` once given back.
    blocks: Vec<Option<vk::DeviceMemory>>,
    /// Slots in use per block.
    used_in: Vec<u32>,
    free: Vec<(u32, u32)>,
    used: HashMap<vk::Image, (u32, u32)>,
}

impl Slab {
    /// A slab of colour targets like [`Target::new`] makes, `per_block` to an
    /// allocation.
    pub fn new(
        device: &ash::Device,
        mem_props: &vk::PhysicalDeviceMemoryProperties,
        extent: vk::Extent2D,
        format: vk::Format,
        per_block: u32,
    ) -> Result<Slab, String> {
        let usage = Target::COLOR_USAGE;
        // Every image made alike has the same requirements: ask one.
        let probe = unsafe { device.create_image(&image_info(extent, format, usage), None) }
            .map_err(|e| format!("create image: {e}"))?;
        let reqs = unsafe { device.get_image_memory_requirements(probe) };
        unsafe { device.destroy_image(probe, None) };
        let type_index = upload::find_memory_type(
            mem_props,
            reqs.memory_type_bits,
            vk::MemoryPropertyFlags::DEVICE_LOCAL,
        )?;
        let stride = reqs.size.div_ceil(reqs.alignment.max(1)) * reqs.alignment.max(1);
        Ok(Slab {
            extent,
            format,
            usage,
            stride,
            type_index,
            per_block: per_block.max(1),
            blocks: Vec::new(),
            used_in: Vec::new(),
            free: Vec::new(),
            used: HashMap::new(),
        })
    }

    /// A target, in a free slot — allocating a block only when there is none.
    /// Its contents are undefined, as [`Target::new`]'s are.
    pub fn target(&mut self, device: &ash::Device) -> Result<Target, String> {
        if self.free.is_empty() {
            self.grow(device)?;
        }
        let (block, slot) = self.free.pop().expect("grown");
        let mem = self.blocks[block as usize].expect("a free slot is in a live block");
        let made = unsafe { self.make(device, mem, u64::from(slot) * self.stride) };
        match made {
            Ok(t) => {
                self.used.insert(t.image(), (block, slot));
                self.used_in[block as usize] += 1;
                Ok(t)
            }
            Err(e) => {
                self.free.push((block, slot));
                Err(e)
            }
        }
    }

    unsafe fn make(
        &self,
        device: &ash::Device,
        mem: vk::DeviceMemory,
        offset: u64,
    ) -> Result<Target, String> {
        let image = device
            .create_image(&image_info(self.extent, self.format, self.usage), None)
            .map_err(|e| format!("create image: {e}"))?;
        let undo = |device: &ash::Device| device.destroy_image(image, None);
        if let Err(e) = device.bind_image_memory(image, mem, offset) {
            undo(device);
            return Err(format!("bind image: {e}"));
        }
        let view = match device.create_image_view(
            &vk::ImageViewCreateInfo::default()
                .image(image)
                .view_type(vk::ImageViewType::TYPE_2D)
                .format(self.format)
                .subresource_range(
                    vk::ImageSubresourceRange::default()
                        .aspect_mask(vk::ImageAspectFlags::COLOR)
                        .level_count(1)
                        .layer_count(1),
                ),
            None,
        ) {
            Ok(v) => v,
            Err(e) => {
                undo(device);
                return Err(format!("image view: {e}"));
            }
        };
        // No memory of its own: a plain destroy frees the image and view and
        // leaves the block alone.
        let texture = Texture {
            image,
            mem: vk::DeviceMemory::null(),
            view,
            mip_levels: 1,
            kind: super::upload::TextureKind::Flat,
        };
        Ok(Target::from_texture(
            texture,
            self.extent,
            self.format,
            vk::ImageAspectFlags::COLOR,
        ))
    }

    fn grow(&mut self, device: &ash::Device) -> Result<(), String> {
        let mem = unsafe {
            super::ledger::allocate(
                device,
                &vk::MemoryAllocateInfo::default()
                    .allocation_size(self.stride * u64::from(self.per_block))
                    .memory_type_index(self.type_index),
                "slab",
            )
        }
        .map_err(|e| format!("allocate slab block: {e}"))?;
        // Reuse a given-back block's index, so slots stay (block, slot).
        let block = match self.blocks.iter().position(Option::is_none) {
            Some(i) => {
                self.blocks[i] = Some(mem);
                i as u32
            }
            None => {
                self.blocks.push(Some(mem));
                self.used_in.push(0);
                (self.blocks.len() - 1) as u32
            }
        };
        self.free
            .extend((0..self.per_block).rev().map(|s| (block, s)));
        Ok(())
    }

    /// Destroy `t`, and give its slot back. A target this slab did not make
    /// is destroyed outright. Only once no frame in flight uses it.
    pub fn free(&mut self, device: &ash::Device, t: Target) {
        let Some((block, slot)) = self.used.remove(&t.image()) else {
            t.destroy(device);
            return;
        };
        t.destroy(device);
        self.free.push((block, slot));
        let b = block as usize;
        self.used_in[b] -= 1;
        // An empty block goes back to the driver, unless it is the only spare.
        let spare_blocks = self
            .blocks
            .iter()
            .zip(&self.used_in)
            .filter(|(m, &n)| m.is_some() && n == 0)
            .count();
        if self.used_in[b] == 0 && spare_blocks > 1 {
            self.free.retain(|&(fb, _)| fb != block);
            if let Some(mem) = self.blocks[b].take() {
                unsafe { super::ledger::free(device, mem) };
            }
        }
    }

    /// Device memory the slab holds, in use or spare.
    pub fn bytes(&self) -> u64 {
        self.blocks.iter().flatten().count() as u64 * self.stride * u64::from(self.per_block)
    }

    /// One target's share of a block.
    pub fn target_bytes(&self) -> u64 {
        self.stride
    }

    /// Give every block back. Targets still out are the caller's to have
    /// destroyed first; their memory goes now.
    pub fn destroy(&mut self, device: &ash::Device) {
        for mem in self.blocks.drain(..).flatten() {
            unsafe { super::ledger::free(device, mem) };
        }
        self.used_in.clear();
        self.free.clear();
        self.used.clear();
    }
}

fn image_info(
    extent: vk::Extent2D,
    format: vk::Format,
    usage: vk::ImageUsageFlags,
) -> vk::ImageCreateInfo<'static> {
    vk::ImageCreateInfo::default()
        .image_type(vk::ImageType::TYPE_2D)
        .format(format)
        .extent(vk::Extent3D {
            width: extent.width.max(1),
            height: extent.height.max(1),
            depth: 1,
        })
        .mip_levels(1)
        .array_layers(1)
        .samples(vk::SampleCountFlags::TYPE_1)
        .tiling(vk::ImageTiling::OPTIMAL)
        .usage(usage)
        .sharing_mode(vk::SharingMode::EXCLUSIVE)
        .initial_layout(vk::ImageLayout::UNDEFINED)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn slots_do_not_overlap_and_come_back() {
        let g = match crate::Gfx::headless("slab-test") {
            Ok(g) => g,
            Err(e) => {
                eprintln!("skipped, no Vulkan device: {e}");
                return;
            }
        };
        let extent = vk::Extent2D {
            width: 33,
            height: 17,
        };
        let format = vk::Format::R8G8B8A8_UNORM;
        let mut slab = Slab::new(&g.device, &g.mem_props, extent, format, 4).unwrap();
        // Ten targets over three blocks, each filled with its own value.
        let ts: Vec<Target> = (0..10).map(|_| slab.target(&g.device).unwrap()).collect();
        assert_eq!(slab.bytes(), 3 * 4 * slab.target_bytes());
        let fills: Vec<Vec<u8>> = (0..10u8)
            .map(|i| vec![i * 20 + 1; (33 * 17 * 4) as usize])
            .collect();
        let refs: Vec<&Target> = ts.iter().collect();
        g.write_targets(
            &refs,
            &fills.iter().map(|f| f.as_slice()).collect::<Vec<_>>(),
        )
        .unwrap();
        let back = g.read_targets(&refs).unwrap();
        assert_eq!(back, fills, "no target's memory overlaps another's");

        // Free all but one: two blocks go back (one empty block stays spare).
        let mut ts = ts;
        let keep = ts.remove(9);
        for t in ts {
            slab.free(&g.device, t);
        }
        assert_eq!(slab.bytes(), 2 * 4 * slab.target_bytes());
        // Made again from the free slots, without allocating.
        let again: Vec<Target> = (0..7).map(|_| slab.target(&g.device).unwrap()).collect();
        assert_eq!(slab.bytes(), 2 * 4 * slab.target_bytes());
        // A target the slab did not make is just destroyed.
        slab.free(&g.device, g.create_target(extent, format).unwrap());
        for t in again.into_iter().chain([keep]) {
            slab.free(&g.device, t);
        }
        slab.destroy(&g.device);
    }
}
