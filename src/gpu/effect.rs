//! Fullscreen shader effects.
//!
//! An [`Effect`] is a pipeline that draws one fullscreen triangle, sampling a
//! source [`Target`] at `set 0, binding 0` and reading a push-constant block you
//! define. That covers the usual post-processing shapes — blur, bloom, tonemap,
//! colour grade — so adding one is a fragment shader plus a `#[repr(C)]` struct,
//! not a new Vulkan pipeline by hand.
//!
//! The vertex stage is supplied by the crate (`shaders/fullscreen.vert`), which
//! emits 0..1 uv in `location 0`. A matching fragment shader looks like:
//!
//! ```glsl
//! layout(location = 0) in vec2 v_uv;
//! layout(set = 0, binding = 0) uniform sampler2D src;
//! layout(push_constant) uniform PC { vec2 dir; } pc;
//! layout(location = 0) out vec4 out_color;
//! ```
//!
//! Run one with [`super::frame::Frame::effect`].

use ash::vk;

use super::pipeline::PipelineBuilder;
use super::target::Target;

static FULLSCREEN_VERT: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/fullscreen.vert.spv"));

/// How many distinct source targets one effect can sample before its descriptor
/// pool is exhausted. Each recreated target consumes a fresh slot, so call
/// [`Effect::reset_sources`] when targets are rebuilt on resize.
const MAX_SOURCES: u32 = 32;

pub struct Effect {
    desc_layout: vk::DescriptorSetLayout,
    desc_pool: vk::DescriptorPool,
    sampler: vk::Sampler,
    pipeline_layout: vk::PipelineLayout,
    pipeline: vk::Pipeline,
    push_size: usize,
    /// Cache of (target id -> descriptor set). Keyed on the target's unique id,
    /// never its view handle, so a recreated target cannot collide with a stale
    /// entry.
    sources: Vec<(u64, vk::DescriptorSet)>,
}

impl Effect {
    /// Build an effect from compiled fragment SPIR-V. `P` is the push-constant
    /// block the shader declares; `format` must match the format of the targets
    /// this effect renders into.
    pub fn new<P: bytemuck::Pod>(
        device: &ash::Device,
        frag_spv: &[u8],
        format: vk::Format,
    ) -> Result<Effect, String> {
        unsafe { Self::new_inner(device, frag_spv, format, std::mem::size_of::<P>()) }
    }

    unsafe fn new_inner(
        device: &ash::Device,
        frag_spv: &[u8],
        format: vk::Format,
        push_size: usize,
    ) -> Result<Effect, String> {
        let bindings = [vk::DescriptorSetLayoutBinding::default()
            .binding(0)
            .descriptor_type(vk::DescriptorType::COMBINED_IMAGE_SAMPLER)
            .descriptor_count(1)
            .stage_flags(vk::ShaderStageFlags::FRAGMENT)];
        let desc_layout = device
            .create_descriptor_set_layout(
                &vk::DescriptorSetLayoutCreateInfo::default().bindings(&bindings),
                None,
            )
            .map_err(|e| format!("effect desc layout: {e}"))?;
        let pool_sizes = [vk::DescriptorPoolSize::default()
            .ty(vk::DescriptorType::COMBINED_IMAGE_SAMPLER)
            .descriptor_count(MAX_SOURCES)];
        let desc_pool = device
            .create_descriptor_pool(
                &vk::DescriptorPoolCreateInfo::default()
                    .max_sets(MAX_SOURCES)
                    .pool_sizes(&pool_sizes),
                None,
            )
            .map_err(|e| format!("effect desc pool: {e}"))?;
        let sampler = device
            .create_sampler(
                &vk::SamplerCreateInfo::default()
                    .mag_filter(vk::Filter::LINEAR)
                    .min_filter(vk::Filter::LINEAR)
                    .address_mode_u(vk::SamplerAddressMode::CLAMP_TO_EDGE)
                    .address_mode_v(vk::SamplerAddressMode::CLAMP_TO_EDGE)
                    .address_mode_w(vk::SamplerAddressMode::CLAMP_TO_EDGE),
                None,
            )
            .map_err(|e| format!("effect sampler: {e}"))?;

        // Effects taking no push constants declare no range at all — see
        // `pipeline_layout`.
        let pipeline_layout = super::pipeline::pipeline_layout(
            device,
            &[desc_layout],
            vk::ShaderStageFlags::FRAGMENT,
            push_size,
        )?;

        // No vertex input: `fullscreen.vert` synthesises its own triangle from
        // `gl_VertexIndex`. Blending is off because the effect fully covers its
        // target.
        let pipeline = PipelineBuilder::new(pipeline_layout)
            .vert(FULLSCREEN_VERT)
            .frag(frag_spv)
            .color(format)
            .build(device)?;

        Ok(Effect {
            desc_layout,
            desc_pool,
            sampler,
            pipeline_layout,
            pipeline,
            push_size,
            sources: Vec::new(),
        })
    }

    /// Descriptor set that samples `src`, allocating and caching on first use.
    pub(crate) fn source_set(
        &mut self,
        device: &ash::Device,
        src: &Target,
    ) -> Result<vk::DescriptorSet, String> {
        if let Some((_, set)) = self.sources.iter().find(|(id, _)| *id == src.id()) {
            return Ok(*set);
        }
        let set_layouts = [self.desc_layout];
        let set = unsafe {
            device.allocate_descriptor_sets(
                &vk::DescriptorSetAllocateInfo::default()
                    .descriptor_pool(self.desc_pool)
                    .set_layouts(&set_layouts),
            )
        }
        .map_err(|e| {
            format!(
                "effect source set ({} cached, max {MAX_SOURCES}): {e}",
                self.sources.len()
            )
        })?[0];
        let image_info = [vk::DescriptorImageInfo::default()
            .sampler(self.sampler)
            .image_view(src.view())
            .image_layout(vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL)];
        let write = vk::WriteDescriptorSet::default()
            .dst_set(set)
            .dst_binding(0)
            .descriptor_type(vk::DescriptorType::COMBINED_IMAGE_SAMPLER)
            .image_info(&image_info);
        unsafe { device.update_descriptor_sets(std::slice::from_ref(&write), &[]) };
        self.sources.push((src.id(), set));
        Ok(set)
    }

    /// Drop every cached descriptor set. Call after recreating the targets this
    /// effect samples (window resize), otherwise the pool fills up with sets
    /// pointing at destroyed images. The caller must have waited for the device
    /// to be idle.
    pub fn reset_sources(&mut self, device: &ash::Device) -> Result<(), String> {
        unsafe {
            device
                .reset_descriptor_pool(self.desc_pool, vk::DescriptorPoolResetFlags::empty())
                .map_err(|e| format!("reset effect pool: {e}"))?;
        }
        self.sources.clear();
        Ok(())
    }

    /// Record the fullscreen draw. Assumes a render pass is already active on a
    /// `extent`-sized attachment.
    pub(crate) unsafe fn record(
        &self,
        device: &ash::Device,
        cmd: vk::CommandBuffer,
        set: vk::DescriptorSet,
        extent: vk::Extent2D,
        push: &[u8],
    ) {
        debug_assert_eq!(
            push.len(),
            self.push_size,
            "push constant size differs from the type this effect was built with"
        );
        device.cmd_bind_pipeline(cmd, vk::PipelineBindPoint::GRAPHICS, self.pipeline);
        device.cmd_set_viewport(
            cmd,
            0,
            &[vk::Viewport {
                x: 0.0,
                y: 0.0,
                width: extent.width as f32,
                height: extent.height as f32,
                min_depth: 0.0,
                max_depth: 1.0,
            }],
        );
        device.cmd_set_scissor(
            cmd,
            0,
            &[vk::Rect2D {
                offset: vk::Offset2D { x: 0, y: 0 },
                extent,
            }],
        );
        device.cmd_bind_descriptor_sets(
            cmd,
            vk::PipelineBindPoint::GRAPHICS,
            self.pipeline_layout,
            0,
            &[set],
            &[],
        );
        if !push.is_empty() {
            device.cmd_push_constants(
                cmd,
                self.pipeline_layout,
                vk::ShaderStageFlags::FRAGMENT,
                0,
                push,
            );
        }
        device.cmd_draw(cmd, 3, 1, 0, 0);
    }

    pub fn destroy(&mut self, device: &ash::Device) {
        unsafe {
            device.destroy_pipeline(self.pipeline, None);
            device.destroy_pipeline_layout(self.pipeline_layout, None);
            device.destroy_sampler(self.sampler, None);
            device.destroy_descriptor_pool(self.desc_pool, None);
            device.destroy_descriptor_set_layout(self.desc_layout, None);
        }
        self.sources.clear();
    }
}
