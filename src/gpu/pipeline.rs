//! Graphics pipeline construction.
//!
//! A `VkGraphicsPipelineCreateInfo` is a dozen sub-structs of which any given
//! pipeline cares about three. [`PipelineBuilder`] fills in the rest with the
//! settings this crate always wants — dynamic viewport and scissor, one
//! subpass-free dynamic-rendering attachment set, no tessellation — and lets
//! you state only what differs.
//!
//! ```ignore
//! let pipeline = PipelineBuilder::new(layout)
//!     .vert(VERT_SPV)
//!     .frag(FRAG_SPV)
//!     .color(swapchain_format)
//!     .blend(Blend::Premultiplied)
//!     .vertex(VertexLayout::new()
//!         .buffer(0, size_of::<Vertex>() as u32)
//!         .attr(0, vk::Format::R32G32_SFLOAT, 0)
//!         .attr(1, vk::Format::R8G8B8A8_UNORM, 8))
//!     .build(device)?;
//! ```
//!
//! The builder owns nothing afterwards: it compiles the SPIR-V into shader
//! modules, creates the pipeline, and destroys the modules before returning.
//! The pipeline and its layout are the caller's to destroy.

use ash::vk;

/// How a fragment combines with what is already in the colour attachment.
#[derive(Clone, Copy, Debug, Default)]
pub enum Blend {
    /// Overwrite. The right choice for opaque 3D geometry and for effects that
    /// fully cover their target.
    #[default]
    Disabled,
    /// Source-over with premultiplied alpha — what [`crate::render2d`] draws
    /// with, and what the swapchain's `PRE_MULTIPLIED` composite alpha expects.
    Premultiplied,
    /// Source-over with straight (non-premultiplied) alpha.
    Alpha,
    /// Additive, alpha preserved. For particles and glow.
    Additive,
    /// Anything the four above do not cover.
    Custom(vk::PipelineColorBlendAttachmentState),
}

impl Blend {
    fn state(self) -> vk::PipelineColorBlendAttachmentState {
        let base = vk::PipelineColorBlendAttachmentState::default()
            .color_write_mask(vk::ColorComponentFlags::RGBA)
            .color_blend_op(vk::BlendOp::ADD)
            .alpha_blend_op(vk::BlendOp::ADD);
        match self {
            Blend::Disabled => base.blend_enable(false),
            Blend::Premultiplied => base
                .blend_enable(true)
                .src_color_blend_factor(vk::BlendFactor::ONE)
                .dst_color_blend_factor(vk::BlendFactor::ONE_MINUS_SRC_ALPHA)
                .src_alpha_blend_factor(vk::BlendFactor::ONE)
                .dst_alpha_blend_factor(vk::BlendFactor::ONE_MINUS_SRC_ALPHA),
            Blend::Alpha => base
                .blend_enable(true)
                .src_color_blend_factor(vk::BlendFactor::SRC_ALPHA)
                .dst_color_blend_factor(vk::BlendFactor::ONE_MINUS_SRC_ALPHA)
                .src_alpha_blend_factor(vk::BlendFactor::ONE)
                .dst_alpha_blend_factor(vk::BlendFactor::ONE_MINUS_SRC_ALPHA),
            Blend::Additive => base
                .blend_enable(true)
                .src_color_blend_factor(vk::BlendFactor::ONE)
                .dst_color_blend_factor(vk::BlendFactor::ONE)
                .src_alpha_blend_factor(vk::BlendFactor::ZERO)
                .dst_alpha_blend_factor(vk::BlendFactor::ONE),
            Blend::Custom(s) => s,
        }
    }
}

/// Depth-buffer behaviour. Anything but [`Depth::None`] requires the pass to
/// have a depth attachment, so the builder demands a
/// [`depth_format`](PipelineBuilder::depth_format) to match.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Depth {
    /// No depth attachment is read or written. Every 2D pipeline.
    #[default]
    None,
    /// Test `LESS` and write. The opaque geometry pass.
    TestWrite,
    /// Test `LESS_OR_EQUAL` without writing. A second pass over depth an
    /// earlier one already laid down — transparent geometry, decals, a skybox
    /// drawn last.
    TestOnly,
    /// Write without testing. Depth prepass and shadow maps, where nothing is
    /// occluded because nothing has been drawn yet.
    WriteOnly,
    /// [`TestWrite`](Depth::TestWrite) for a reversed depth range: test
    /// `GREATER` and write. Pair with
    /// [`math::perspective_reverse`](crate::math::perspective_reverse) and a
    /// depth clear of 0.0.
    ReverseTestWrite,
    /// [`TestOnly`](Depth::TestOnly) for a reversed depth range:
    /// `GREATER_OR_EQUAL`, no write.
    ReverseTestOnly,
}

impl Depth {
    fn state(self) -> vk::PipelineDepthStencilStateCreateInfo<'static> {
        let s = vk::PipelineDepthStencilStateCreateInfo::default().max_depth_bounds(1.0);
        match self {
            Depth::None => s,
            Depth::TestWrite => s
                .depth_test_enable(true)
                .depth_write_enable(true)
                .depth_compare_op(vk::CompareOp::LESS),
            Depth::TestOnly => s
                .depth_test_enable(true)
                .depth_write_enable(false)
                .depth_compare_op(vk::CompareOp::LESS_OR_EQUAL),
            Depth::WriteOnly => s
                .depth_test_enable(false)
                .depth_write_enable(true)
                .depth_compare_op(vk::CompareOp::ALWAYS),
            Depth::ReverseTestWrite => s
                .depth_test_enable(true)
                .depth_write_enable(true)
                .depth_compare_op(vk::CompareOp::GREATER),
            Depth::ReverseTestOnly => s
                .depth_test_enable(true)
                .depth_write_enable(false)
                .depth_compare_op(vk::CompareOp::GREATER_OR_EQUAL),
        }
    }
}

/// Vertex buffer bindings and the attributes read out of them.
///
/// [`attr`](VertexLayout::attr) attaches to the most recently declared
/// buffer, so the common single-buffer case reads as one chain and a
/// per-instance second buffer is a `buffer` call away.
#[derive(Clone, Debug, Default)]
pub struct VertexLayout {
    bindings: Vec<vk::VertexInputBindingDescription>,
    attrs: Vec<vk::VertexInputAttributeDescription>,
}

impl VertexLayout {
    pub fn new() -> VertexLayout {
        VertexLayout::default()
    }

    /// Declare a per-vertex buffer bound at `binding`, `stride` bytes apart.
    pub fn buffer(mut self, binding: u32, stride: u32) -> VertexLayout {
        self.bindings.push(
            vk::VertexInputBindingDescription::default()
                .binding(binding)
                .stride(stride)
                .input_rate(vk::VertexInputRate::VERTEX),
        );
        self
    }

    /// Declare a per-instance buffer bound at `binding`, advancing once per
    /// instance rather than once per vertex.
    pub fn instance_buffer(mut self, binding: u32, stride: u32) -> VertexLayout {
        self.bindings.push(
            vk::VertexInputBindingDescription::default()
                .binding(binding)
                .stride(stride)
                .input_rate(vk::VertexInputRate::INSTANCE),
        );
        self
    }

    /// Read `location` from `offset` bytes into the most recently declared
    /// buffer.
    ///
    /// # Panics
    /// If no buffer has been declared yet.
    pub fn attr(mut self, location: u32, format: vk::Format, offset: u32) -> VertexLayout {
        let binding = self
            .bindings
            .last()
            .expect("VertexLayout::attr before any buffer() — declare the buffer first")
            .binding;
        self.attrs.push(
            vk::VertexInputAttributeDescription::default()
                .location(location)
                .binding(binding)
                .format(format)
                .offset(offset),
        );
        self
    }

    /// True when nothing has been declared — a fullscreen pass whose vertex
    /// shader synthesises its own positions from `gl_VertexIndex`.
    pub fn is_empty(&self) -> bool {
        self.bindings.is_empty()
    }
}

/// Builder for a graphics pipeline. Configure, then
/// [`build`](PipelineBuilder::build).
///
/// Viewport and scissor are always dynamic, so one pipeline survives a resize;
/// set them per pass with `cmd_set_viewport`/`cmd_set_scissor`.
pub struct PipelineBuilder<'a> {
    layout: vk::PipelineLayout,
    vert: Option<&'a [u8]>,
    frag: Option<&'a [u8]>,
    vertex: VertexLayout,
    color_formats: Vec<vk::Format>,
    depth_format: Option<vk::Format>,
    topology: vk::PrimitiveTopology,
    polygon_mode: vk::PolygonMode,
    cull: vk::CullModeFlags,
    front_face: vk::FrontFace,
    blend: Blend,
    depth: Depth,
    samples: vk::SampleCountFlags,
}

impl<'a> PipelineBuilder<'a> {
    /// Start from this crate's defaults: triangle list, filled, no culling,
    /// counter-clockwise front faces, no blending, no depth, one sample.
    pub fn new(layout: vk::PipelineLayout) -> PipelineBuilder<'a> {
        PipelineBuilder {
            layout,
            vert: None,
            frag: None,
            vertex: VertexLayout::new(),
            color_formats: Vec::new(),
            depth_format: None,
            topology: vk::PrimitiveTopology::TRIANGLE_LIST,
            polygon_mode: vk::PolygonMode::FILL,
            cull: vk::CullModeFlags::NONE,
            front_face: vk::FrontFace::COUNTER_CLOCKWISE,
            blend: Blend::Disabled,
            depth: Depth::None,
            samples: vk::SampleCountFlags::TYPE_1,
        }
    }

    /// Compiled vertex SPIR-V. Required.
    pub fn vert(mut self, spv: &'a [u8]) -> Self {
        self.vert = Some(spv);
        self
    }

    /// Compiled fragment SPIR-V. Omit it for a depth-only pass — a shadow map
    /// or a depth prepass writes no colour and needs no fragment stage.
    pub fn frag(mut self, spv: &'a [u8]) -> Self {
        self.frag = Some(spv);
        self
    }

    /// Add a colour attachment of `format`, in attachment order. A pipeline
    /// with no colour attachment is legal and means depth-only.
    pub fn color(mut self, format: vk::Format) -> Self {
        self.color_formats.push(format);
        self
    }

    /// Format of the pass's depth attachment. Required whenever [`depth`] is
    /// not [`Depth::None`].
    ///
    /// [`depth`]: PipelineBuilder::depth
    pub fn depth_format(mut self, format: vk::Format) -> Self {
        self.depth_format = Some(format);
        self
    }

    pub fn vertex(mut self, layout: VertexLayout) -> Self {
        self.vertex = layout;
        self
    }

    pub fn topology(mut self, topology: vk::PrimitiveTopology) -> Self {
        self.topology = topology;
        self
    }

    /// `LINE` — wireframe — needs the `fillModeNonSolid` device feature, which
    /// not every device has. Check
    /// [`Features::fill_mode_non_solid`](crate::Features::fill_mode_non_solid)
    /// before asking for it; building the pipeline anyway is a validation
    /// error, not a fallback to `FILL`.
    pub fn polygon_mode(mut self, mode: vk::PolygonMode) -> Self {
        self.polygon_mode = mode;
        self
    }

    pub fn cull(mut self, cull: vk::CullModeFlags) -> Self {
        self.cull = cull;
        self
    }

    pub fn front_face(mut self, front: vk::FrontFace) -> Self {
        self.front_face = front;
        self
    }

    pub fn blend(mut self, blend: Blend) -> Self {
        self.blend = blend;
        self
    }

    pub fn depth(mut self, depth: Depth) -> Self {
        self.depth = depth;
        self
    }

    /// Rasterisation sample count. Must match the sample count of every
    /// attachment the pass renders into.
    pub fn samples(mut self, samples: vk::SampleCountFlags) -> Self {
        self.samples = samples;
        self
    }

    /// Create the pipeline. Shader modules are destroyed before returning; the
    /// pipeline and the layout it was given are the caller's to destroy.
    pub fn build(self, device: &ash::Device) -> Result<vk::Pipeline, String> {
        if self.depth != Depth::None && self.depth_format.is_none() {
            return Err("pipeline requests depth but no depth_format was given".into());
        }
        unsafe { self.build_inner(device) }
    }

    unsafe fn build_inner(self, device: &ash::Device) -> Result<vk::Pipeline, String> {
        let vert_spv = self.vert.ok_or("pipeline has no vertex shader")?;

        // Modules are destroyed on every path out of here, including the error
        // ones — hence the collected `Vec` rather than early returns on each.
        let mut modules: Vec<(vk::ShaderStageFlags, vk::ShaderModule)> = Vec::new();
        let mut make = |stage, spv: &[u8]| -> Result<(), String> {
            let words = ash::util::read_spv(&mut std::io::Cursor::new(spv))
                .map_err(|e| format!("{stage:?} spv: {e}"))?;
            let module = device
                .create_shader_module(&vk::ShaderModuleCreateInfo::default().code(&words), None)
                .map_err(|e| format!("{stage:?} module: {e}"))?;
            modules.push((stage, module));
            Ok(())
        };
        let mut built = make(vk::ShaderStageFlags::VERTEX, vert_spv);
        if built.is_ok() {
            if let Some(frag) = self.frag {
                built = make(vk::ShaderStageFlags::FRAGMENT, frag);
            }
        }
        let result = built.and_then(|()| self.create(device, &modules));
        for (_, module) in modules {
            device.destroy_shader_module(module, None);
        }
        result
    }

    unsafe fn create(
        &self,
        device: &ash::Device,
        modules: &[(vk::ShaderStageFlags, vk::ShaderModule)],
    ) -> Result<vk::Pipeline, String> {
        let stages: Vec<vk::PipelineShaderStageCreateInfo<'_>> = modules
            .iter()
            .map(|&(stage, module)| {
                vk::PipelineShaderStageCreateInfo::default()
                    .stage(stage)
                    .module(module)
                    .name(c"main")
            })
            .collect();

        let vertex_input = vk::PipelineVertexInputStateCreateInfo::default()
            .vertex_binding_descriptions(&self.vertex.bindings)
            .vertex_attribute_descriptions(&self.vertex.attrs);
        let input_assembly =
            vk::PipelineInputAssemblyStateCreateInfo::default().topology(self.topology);
        let viewport_state = vk::PipelineViewportStateCreateInfo::default()
            .viewport_count(1)
            .scissor_count(1);
        let raster = vk::PipelineRasterizationStateCreateInfo::default()
            .polygon_mode(self.polygon_mode)
            .cull_mode(self.cull)
            .front_face(self.front_face)
            .line_width(1.0);
        let multisample =
            vk::PipelineMultisampleStateCreateInfo::default().rasterization_samples(self.samples);
        let depth_stencil = self.depth.state();

        // One blend state per colour attachment: Vulkan requires the counts to
        // match, and this crate has no use yet for differing per-attachment
        // blending.
        let blend_attachments = vec![self.blend.state(); self.color_formats.len()];
        let blend =
            vk::PipelineColorBlendStateCreateInfo::default().attachments(&blend_attachments);

        let dynamic_states = [vk::DynamicState::VIEWPORT, vk::DynamicState::SCISSOR];
        let dynamic = vk::PipelineDynamicStateCreateInfo::default().dynamic_states(&dynamic_states);

        let mut rendering_info = vk::PipelineRenderingCreateInfo::default()
            .color_attachment_formats(&self.color_formats);
        if let Some(fmt) = self.depth_format {
            rendering_info = rendering_info.depth_attachment_format(fmt);
        }

        let info = vk::GraphicsPipelineCreateInfo::default()
            .stages(&stages)
            .vertex_input_state(&vertex_input)
            .input_assembly_state(&input_assembly)
            .viewport_state(&viewport_state)
            .rasterization_state(&raster)
            .multisample_state(&multisample)
            .depth_stencil_state(&depth_stencil)
            .color_blend_state(&blend)
            .dynamic_state(&dynamic)
            .layout(self.layout)
            .push_next(&mut rendering_info);
        device
            .create_graphics_pipelines(vk::PipelineCache::null(), &[info], None)
            .map_err(|(_, e)| format!("create pipeline: {e}"))
            .map(|ps| ps[0])
    }
}

/// A pipeline layout from set layouts and one push-constant block.
///
/// Exists for the sharp edge in the middle: a push-constant range of size zero
/// is invalid, so a pipeline that takes none must declare no range at all
/// rather than an empty one. Pass `push_size == 0` and this does the right
/// thing.
/// A compute pipeline running `spv` (its entry point `main`) with `layout`.
pub fn compute_pipeline(
    device: &ash::Device,
    layout: vk::PipelineLayout,
    spv: &[u8],
) -> Result<vk::Pipeline, String> {
    let words = ash::util::read_spv(&mut std::io::Cursor::new(spv))
        .map_err(|e| format!("compute spv: {e}"))?;
    unsafe {
        let module = device
            .create_shader_module(&vk::ShaderModuleCreateInfo::default().code(&words), None)
            .map_err(|e| format!("compute module: {e}"))?;
        let stage = vk::PipelineShaderStageCreateInfo::default()
            .stage(vk::ShaderStageFlags::COMPUTE)
            .module(module)
            .name(c"main");
        let info = vk::ComputePipelineCreateInfo::default()
            .stage(stage)
            .layout(layout);
        let made = device.create_compute_pipelines(vk::PipelineCache::null(), &[info], None);
        device.destroy_shader_module(module, None);
        made.map(|p| p[0])
            .map_err(|(_, e)| format!("compute pipeline: {e}"))
    }
}

pub fn pipeline_layout(
    device: &ash::Device,
    set_layouts: &[vk::DescriptorSetLayout],
    push_stages: vk::ShaderStageFlags,
    push_size: usize,
) -> Result<vk::PipelineLayout, String> {
    let mut info = vk::PipelineLayoutCreateInfo::default().set_layouts(set_layouts);
    let range = vk::PushConstantRange::default()
        .stage_flags(push_stages)
        .offset(0)
        .size(push_size as u32);
    if push_size > 0 {
        info = info.push_constant_ranges(std::slice::from_ref(&range));
    }
    unsafe { device.create_pipeline_layout(&info, None) }
        .map_err(|e| format!("pipeline layout: {e}"))
}
