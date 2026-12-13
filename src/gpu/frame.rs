//! Frame recording: the app declares its passes, the crate handles the Vulkan
//! bookkeeping.
//!
//! The crate owns the frame lifecycle (acquire, fences, submit, present) and —
//! the part worth having — **image layout transitions**. You say what you draw
//! into and what you sample from — or which targets a compute pass writes as
//! storage images — and barriers are derived from that. There is no
//! render graph: passes run in the order you write them, and nothing is
//! reordered or culled.
//!
//! ```ignore
//! gfx.frame(|f| {
//!     let offsets = f.upload(|d, cmd| renderer.record_pre(d, cmd, ...))?;
//!     f.pass(&scene).clear(BG).depth(&depth).record(|p| {
//!         renderer.record_pass(p.device, p.cmd, p.extent, p.frame_idx, ...);
//!         Ok(())
//!     })?;
//!     f.effect(&mut blur_h, &scene, &blur_a, &push)?;
//!     f.pass(Screen).clear(CLEAR).reads(&[&scene, &blur_a]).record(|p| { .. })
//! })
//! ```

use ash::vk;

use super::effect::Effect;
use super::target::Target;

/// Where a pass renders to. Use [`Screen`] for the swapchain image, or pass a
/// `&Target` for an offscreen one.
#[derive(Clone, Copy)]
pub enum Attachment<'t> {
    Screen,
    Target(&'t Target),
}

/// Marker for the swapchain image: `f.pass(Screen)`.
#[derive(Clone, Copy)]
pub struct Screen;

impl<'t> From<Screen> for Attachment<'t> {
    fn from(_: Screen) -> Attachment<'t> {
        Attachment::Screen
    }
}

impl<'t> From<&'t Target> for Attachment<'t> {
    fn from(t: &'t Target) -> Attachment<'t> {
        Attachment::Target(t)
    }
}

/// What happens to the attachment's existing contents when a pass begins.
#[derive(Clone, Copy)]
enum Load {
    Clear([f32; 4]),
    Keep,
    Discard,
}

/// Handed to a compute pass's record closure: bind a compute pipeline and
/// its sets, push, dispatch.
pub struct Compute<'a> {
    pub device: &'a ash::Device,
    pub cmd: vk::CommandBuffer,
    pub frame_idx: usize,
}

/// Handed to a pass's record closure. The fields are the four things a draw
/// call needs; pass them straight to [`crate::render2d::Renderer2d`].
pub struct Pass<'a> {
    pub device: &'a ash::Device,
    pub cmd: vk::CommandBuffer,
    /// Size of the attachment being rendered into — not necessarily the window.
    pub extent: vk::Extent2D,
    pub frame_idx: usize,
}

pub struct Frame<'g> {
    device: &'g ash::Device,
    cmd: vk::CommandBuffer,
    frame_idx: usize,
    screen_image: vk::Image,
    screen_view: vk::ImageView,
    screen_extent: vk::Extent2D,
    screen_layout: vk::ImageLayout,
}

impl<'g> Frame<'g> {
    pub(crate) fn new(
        device: &'g ash::Device,
        cmd: vk::CommandBuffer,
        frame_idx: usize,
        screen_image: vk::Image,
        screen_view: vk::ImageView,
        screen_extent: vk::Extent2D,
    ) -> Frame<'g> {
        Frame {
            device,
            cmd,
            frame_idx,
            screen_image,
            screen_view,
            screen_extent,
            // Swapchain contents are never carried over between frames.
            screen_layout: vk::ImageLayout::UNDEFINED,
        }
    }

    pub fn device(&self) -> &'g ash::Device {
        self.device
    }

    pub fn cmd(&self) -> vk::CommandBuffer {
        self.cmd
    }

    pub fn frame_idx(&self) -> usize {
        self.frame_idx
    }

    /// Swapchain size in physical pixels. Zero in an offscreen frame.
    pub fn extent(&self) -> vk::Extent2D {
        self.screen_extent
    }

    /// The swapchain image's view and size, or an error in a frame that has
    /// no screen — one from [`Gfx::frame_offscreen`](super::Gfx::frame_offscreen).
    /// Asked for there, a null view would get as far as `cmd_begin_rendering`
    /// and fail as a validation message that names nothing.
    fn screen(&self) -> Result<(vk::ImageView, vk::Extent2D), String> {
        match self.screen_view == vk::ImageView::null() {
            true => Err("an offscreen frame has no screen to draw into".into()),
            false => Ok((self.screen_view, self.screen_extent)),
        }
    }

    /// Record work outside any render pass — buffer and texture uploads, which
    /// Vulkan forbids inside one. Runs after this frame's fence wait, so
    /// per-frame buffers are safe to overwrite.
    pub fn upload<F, T>(&mut self, f: F) -> Result<T, String>
    where
        F: FnOnce(&ash::Device, vk::CommandBuffer) -> Result<T, String>,
    {
        f(self.device, self.cmd)
    }

    /// Begin describing a pass into `dst`. Nothing is recorded until
    /// [`PassBuilder::record`].
    pub fn pass<'f, 't>(&'f mut self, dst: impl Into<Attachment<'t>>) -> PassBuilder<'f, 'g, 't> {
        PassBuilder {
            frame: self,
            dst: dst.into(),
            load: Load::Clear([0.0; 4]),
            depth: None,
        }
    }

    /// Begin describing a compute pass. Nothing is recorded until
    /// [`ComputeBuilder::record`].
    pub fn compute<'f>(&'f mut self) -> ComputeBuilder<'f, 'g> {
        ComputeBuilder { frame: self }
    }

    /// Run a fullscreen shader over `src` into `dst`. `dst` is fully covered, so
    /// its previous contents are discarded.
    ///
    /// `dst` is usually another [`Target`], which is what chains effects
    /// together. It may also be [`Screen`], for the last one — the step that
    /// puts a post-processed image on the display. Nothing can sample the
    /// swapchain image afterwards, so a `Screen` destination ends the chain.
    pub fn effect<'t, P: bytemuck::Pod>(
        &mut self,
        effect: &mut Effect,
        src: &Target,
        dst: impl Into<Attachment<'t>>,
        push: &P,
    ) -> Result<(), String> {
        let dst = dst.into();
        let (view, extent) = match dst {
            Attachment::Screen => self.screen()?,
            Attachment::Target(t) => (t.view(), t.extent),
        };
        let set = effect.source_set(self.device, src)?;
        self.transition(
            Attachment::Target(src),
            vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL,
        );
        self.transition(dst, vk::ImageLayout::COLOR_ATTACHMENT_OPTIMAL);
        unsafe {
            self.begin_rendering(view, extent, Load::Discard, None);
            effect.record(self.device, self.cmd, set, extent, bytemuck::bytes_of(push));
            self.device.cmd_end_rendering(self.cmd);
        }
        Ok(())
    }

    /// Transition an attachment into `new`, recording the barrier. Always emits:
    /// even a same-layout transition carries the execution dependency that makes
    /// a write-after-write safe.
    fn transition(&mut self, at: Attachment<'_>, new: vk::ImageLayout) {
        let (image, old, aspect) = match at {
            Attachment::Screen => (
                self.screen_image,
                self.screen_layout,
                vk::ImageAspectFlags::COLOR,
            ),
            Attachment::Target(t) => (t.image(), t.layout(), t.aspect()),
        };
        // The swapchain image is the presentation engine's until the acquire
        // semaphore signals, which the submit waits on at colour output. Its
        // first change of layout must wait there too, or it can begin while
        // the image is still being shown.
        let after = match at {
            Attachment::Screen => vk::PipelineStageFlags2::COLOR_ATTACHMENT_OUTPUT,
            Attachment::Target(_) => vk::PipelineStageFlags2::NONE,
        };
        unsafe { image_barrier(self.device, self.cmd, image, old, new, aspect, after) };
        match at {
            Attachment::Screen => self.screen_layout = new,
            Attachment::Target(t) => t.set_layout(new),
        }
    }

    unsafe fn begin_rendering(
        &self,
        view: vk::ImageView,
        extent: vk::Extent2D,
        load: Load,
        depth: Option<(vk::ImageView, Option<f32>)>,
    ) {
        let (load_op, clear) = match load {
            Load::Clear(c) => (
                vk::AttachmentLoadOp::CLEAR,
                vk::ClearValue {
                    color: vk::ClearColorValue { float32: c },
                },
            ),
            Load::Keep => (vk::AttachmentLoadOp::LOAD, vk::ClearValue::default()),
            Load::Discard => (vk::AttachmentLoadOp::DONT_CARE, vk::ClearValue::default()),
        };
        let attachment = vk::RenderingAttachmentInfo::default()
            .image_view(view)
            .image_layout(vk::ImageLayout::COLOR_ATTACHMENT_OPTIMAL)
            .load_op(load_op)
            .store_op(vk::AttachmentStoreOp::STORE)
            .clear_value(clear);
        let mut info = vk::RenderingInfo::default()
            .render_area(vk::Rect2D {
                offset: vk::Offset2D { x: 0, y: 0 },
                extent,
            })
            .layer_count(1)
            .color_attachments(std::slice::from_ref(&attachment));
        // Held out here so it outlives the `info` that borrows it.
        let depth_attachment = depth.map(|(view, clear)| {
            vk::RenderingAttachmentInfo::default()
                .image_view(view)
                .image_layout(vk::ImageLayout::DEPTH_STENCIL_ATTACHMENT_OPTIMAL)
                .load_op(match clear {
                    Some(_) => vk::AttachmentLoadOp::CLEAR,
                    None => vk::AttachmentLoadOp::LOAD,
                })
                // Kept, not discarded: a depth prepass is worthless if the
                // geometry pass cannot read what it wrote, and a shadow map is
                // sampled after the pass that fills it.
                .store_op(vk::AttachmentStoreOp::STORE)
                .clear_value(vk::ClearValue {
                    depth_stencil: vk::ClearDepthStencilValue {
                        depth: clear.unwrap_or(1.0),
                        stencil: 0,
                    },
                })
        });
        if let Some(d) = depth_attachment.as_ref() {
            info = info.depth_attachment(d);
        }
        self.device.cmd_begin_rendering(self.cmd, &info);
    }

    /// Put the swapchain image into presentable layout. Called by the context
    /// once the app's closure has returned.
    pub(crate) fn finish(&mut self) {
        // An offscreen frame has nothing to present.
        if self.screen_image != vk::Image::null() {
            self.transition(Attachment::Screen, vk::ImageLayout::PRESENT_SRC_KHR);
        }
    }
}

/// Builder for one compute pass: say what it samples and what it writes,
/// then [`record`](ComputeBuilder::record).
pub struct ComputeBuilder<'f, 'g> {
    frame: &'f mut Frame<'g>,
}

impl ComputeBuilder<'_, '_> {
    /// Targets the pass samples: made readable first.
    pub fn reads(self, targets: &[&Target]) -> Self {
        for t in targets {
            self.frame.transition(
                Attachment::Target(t),
                vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL,
            );
        }
        self
    }

    /// Targets the pass writes (or reads) as storage images, made from
    /// [`Target::storage`]: put in `GENERAL`, after whatever touched them
    /// before. Bind them with that layout.
    pub fn writes(self, targets: &[&Target]) -> Self {
        for t in targets {
            self.frame
                .transition(Attachment::Target(t), vk::ImageLayout::GENERAL);
        }
        self
    }

    /// Record the pass. The closure dispatches; it never touches barriers.
    pub fn record<F>(self, f: F) -> Result<(), String>
    where
        F: FnOnce(&mut Compute<'_>) -> Result<(), String>,
    {
        let frame = self.frame;
        let mut c = Compute {
            device: frame.device,
            cmd: frame.cmd,
            frame_idx: frame.frame_idx,
        };
        f(&mut c)
    }
}

/// Builder for one pass. Configure, then [`record`](PassBuilder::record).
pub struct PassBuilder<'f, 'g, 't> {
    frame: &'f mut Frame<'g>,
    dst: Attachment<'t>,
    load: Load,
    /// The depth buffer and what happens to it on entry: `Some(v)` clears to
    /// `v`, `None` keeps what is there.
    depth: Option<(&'t Target, Option<f32>)>,
}

impl<'f, 'g, 't> PassBuilder<'f, 'g, 't> {
    /// Clear the attachment to `color` (premultiplied) before drawing. This is
    /// the default, with an all-zero colour.
    pub fn clear(mut self, color: [f32; 4]) -> Self {
        self.load = Load::Clear(color);
        self
    }

    /// Keep whatever the attachment already holds and draw over it.
    pub fn keep(mut self) -> Self {
        self.load = Load::Keep;
        self
    }

    /// Render with depth testing against `target`, clearing it to the far
    /// plane first. The pipeline must have been built with a matching
    /// [`Depth`](super::pipeline::Depth) and `depth_format`.
    pub fn depth(self, target: &'t Target) -> Self {
        self.depth_clear(target, 1.0)
    }

    /// [`depth`](Self::depth), clearing to `value` instead of the far plane —
    /// 0.0 for a reverse-Z projection.
    pub fn depth_clear(mut self, target: &'t Target, value: f32) -> Self {
        self.depth = Some((target, Some(value)));
        self
    }

    /// Render with depth testing against depth an earlier pass already laid
    /// down, leaving it intact. The pair to a depth prepass.
    pub fn depth_keep(mut self, target: &'t Target) -> Self {
        self.depth = Some((target, None));
        self
    }

    /// Declare targets this pass samples, so they are made readable first.
    /// Barriers are recorded immediately — Vulkan forbids them inside a pass, so
    /// this must be stated before `record`.
    pub fn reads(self, targets: &[&Target]) -> Self {
        for t in targets {
            self.frame.transition(
                Attachment::Target(t),
                vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL,
            );
        }
        self
    }

    /// Record the pass. The closure draws; it never touches barriers.
    pub fn record<F>(self, f: F) -> Result<(), String>
    where
        F: FnOnce(&mut Pass<'_>) -> Result<(), String>,
    {
        let PassBuilder {
            frame,
            dst,
            load,
            depth,
        } = self;
        let (view, extent) = match dst {
            Attachment::Screen => frame.screen()?,
            Attachment::Target(t) => (t.view(), t.extent),
        };
        // Checked before anything is recorded: mismatched extents are a
        // validation error deep inside cmd_begin_rendering, and the message
        // there says nothing about which two attachments disagreed.
        if let Some((d, _)) = depth {
            if !d.is_depth() {
                return Err("pass depth attachment is a colour target".into());
            }
            if d.extent != extent {
                return Err(format!(
                    "depth target is {}x{} but the pass renders {}x{}",
                    d.extent.width, d.extent.height, extent.width, extent.height
                ));
            }
        }
        frame.transition(dst, vk::ImageLayout::COLOR_ATTACHMENT_OPTIMAL);
        if let Some((d, _)) = depth {
            frame.transition(
                Attachment::Target(d),
                vk::ImageLayout::DEPTH_STENCIL_ATTACHMENT_OPTIMAL,
            );
        }
        let depth_view = depth.map(|(d, clear)| (d.view(), clear));
        unsafe { frame.begin_rendering(view, extent, load, depth_view) };
        let mut pass = Pass {
            device: frame.device,
            cmd: frame.cmd,
            extent,
            frame_idx: frame.frame_idx,
        };
        // End the pass even if the closure failed, so the command buffer stays
        // well-formed and the error is what surfaces.
        let result = f(&mut pass);
        unsafe { frame.device.cmd_end_rendering(frame.cmd) };
        result
    }
}

/// Stage/access masks implied by a layout. Conservative but correct: these are
/// the only layouts this crate puts images into.
/// `dst` selects which side of the barrier is being described: the source side
/// only needs its writes flushed, the destination side needs its reads covered.
fn layout_scope(layout: vk::ImageLayout, dst: bool) -> (vk::PipelineStageFlags2, vk::AccessFlags2) {
    match layout {
        vk::ImageLayout::UNDEFINED => (
            vk::PipelineStageFlags2::TOP_OF_PIPE,
            vk::AccessFlags2::empty(),
        ),
        vk::ImageLayout::COLOR_ATTACHMENT_OPTIMAL => (
            vk::PipelineStageFlags2::COLOR_ATTACHMENT_OUTPUT,
            vk::AccessFlags2::COLOR_ATTACHMENT_WRITE,
        ),
        // Sampled by a draw or a dispatch: both stages, to be safe.
        vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL => (
            vk::PipelineStageFlags2::FRAGMENT_SHADER | vk::PipelineStageFlags2::COMPUTE_SHADER,
            if dst {
                vk::AccessFlags2::SHADER_SAMPLED_READ
            } else {
                vk::AccessFlags2::empty()
            },
        ),
        // Both fragment-test stages: depth is written by LATE for a fragment
        // that ran the shader, and by EARLY for one that did not.
        vk::ImageLayout::DEPTH_STENCIL_ATTACHMENT_OPTIMAL => (
            vk::PipelineStageFlags2::EARLY_FRAGMENT_TESTS
                | vk::PipelineStageFlags2::LATE_FRAGMENT_TESTS,
            if dst {
                vk::AccessFlags2::DEPTH_STENCIL_ATTACHMENT_WRITE
                    | vk::AccessFlags2::DEPTH_STENCIL_ATTACHMENT_READ
            } else {
                vk::AccessFlags2::DEPTH_STENCIL_ATTACHMENT_WRITE
            },
        ),
        // The only use the crate puts an image in GENERAL for: a compute
        // pass's storage image.
        vk::ImageLayout::GENERAL => (
            vk::PipelineStageFlags2::COMPUTE_SHADER,
            if dst {
                vk::AccessFlags2::SHADER_STORAGE_READ | vk::AccessFlags2::SHADER_STORAGE_WRITE
            } else {
                vk::AccessFlags2::SHADER_STORAGE_WRITE
            },
        ),
        vk::ImageLayout::PRESENT_SRC_KHR => (
            vk::PipelineStageFlags2::BOTTOM_OF_PIPE,
            vk::AccessFlags2::empty(),
        ),
        _ => (
            vk::PipelineStageFlags2::ALL_COMMANDS,
            vk::AccessFlags2::MEMORY_WRITE,
        ),
    }
}

unsafe fn image_barrier(
    device: &ash::Device,
    cmd: vk::CommandBuffer,
    image: vk::Image,
    old: vk::ImageLayout,
    new: vk::ImageLayout,
    aspect: vk::ImageAspectFlags,
    after: vk::PipelineStageFlags2,
) {
    let (src_stage, src_access) = layout_scope(old, false);
    let src_stage = src_stage | after;
    let (dst_stage, dst_access) = layout_scope(new, true);
    let barrier = vk::ImageMemoryBarrier2::default()
        .src_stage_mask(src_stage)
        .src_access_mask(src_access)
        .dst_stage_mask(dst_stage)
        .dst_access_mask(dst_access)
        .old_layout(old)
        .new_layout(new)
        .image(image)
        .subresource_range(
            vk::ImageSubresourceRange::default()
                .aspect_mask(aspect)
                .level_count(1)
                .layer_count(1),
        );
    device.cmd_pipeline_barrier2(
        cmd,
        &vk::DependencyInfo::default().image_memory_barriers(std::slice::from_ref(&barrier)),
    );
}

#[cfg(test)]
mod tests {
    //! A compute pass on a headless device: its storage image written, then
    //! sampled by nothing but read back — the barriers are what is tested
    //! (run under the validation layer to see them hold).

    use super::*;
    use crate::gpu::{compute_pipeline, pipeline_layout, Gfx};

    static PATTERN: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/test_pattern.comp.spv"));

    #[test]
    fn a_compute_pass_writes_a_storage_target() {
        let gfx = Gfx::headless("stage-test").expect("a Vulkan device");
        let d = &gfx.device;
        let extent = vk::Extent2D {
            width: 16,
            height: 16,
        };
        let t =
            Target::storage(d, &gfx.mem_props, extent, vk::Format::R16G16B16A16_SFLOAT).unwrap();
        let binding = vk::DescriptorSetLayoutBinding::default()
            .binding(0)
            .descriptor_type(vk::DescriptorType::STORAGE_IMAGE)
            .descriptor_count(1)
            .stage_flags(vk::ShaderStageFlags::COMPUTE);
        let set_layout = unsafe {
            d.create_descriptor_set_layout(
                &vk::DescriptorSetLayoutCreateInfo::default()
                    .bindings(std::slice::from_ref(&binding)),
                None,
            )
        }
        .unwrap();
        let layout = pipeline_layout(d, &[set_layout], vk::ShaderStageFlags::COMPUTE, 0).unwrap();
        let pipeline = compute_pipeline(d, layout, PATTERN).unwrap();
        let sizes = [vk::DescriptorPoolSize::default()
            .ty(vk::DescriptorType::STORAGE_IMAGE)
            .descriptor_count(1)];
        let pool = unsafe {
            d.create_descriptor_pool(
                &vk::DescriptorPoolCreateInfo::default()
                    .max_sets(1)
                    .pool_sizes(&sizes),
                None,
            )
        }
        .unwrap();
        let set = unsafe {
            d.allocate_descriptor_sets(
                &vk::DescriptorSetAllocateInfo::default()
                    .descriptor_pool(pool)
                    .set_layouts(&[set_layout]),
            )
        }
        .unwrap()[0];
        let info = [vk::DescriptorImageInfo::default()
            .image_view(t.view())
            .image_layout(vk::ImageLayout::GENERAL)];
        let write = vk::WriteDescriptorSet::default()
            .dst_set(set)
            .dst_binding(0)
            .descriptor_type(vk::DescriptorType::STORAGE_IMAGE)
            .image_info(&info);
        unsafe { d.update_descriptor_sets(&[write], &[]) };
        gfx.frame_offscreen(|f| {
            f.compute().writes(&[&t]).record(|c| {
                unsafe {
                    c.device
                        .cmd_bind_pipeline(c.cmd, vk::PipelineBindPoint::COMPUTE, pipeline);
                    c.device.cmd_bind_descriptor_sets(
                        c.cmd,
                        vk::PipelineBindPoint::COMPUTE,
                        layout,
                        0,
                        &[set],
                        &[],
                    );
                    c.device.cmd_dispatch(c.cmd, 2, 2, 1);
                }
                Ok(())
            })
        })
        .unwrap();
        let px = gfx.read_target(&t).unwrap();
        let half = |i: usize| half_to_f32(u16::from_le_bytes([px[i], px[i + 1]]));
        // Texel (3, 5): x/16, y/16, a half, opaque.
        let at = (5 * 16 + 3) * 8;
        assert_eq!(
            [half(at), half(at + 2), half(at + 4), half(at + 6)],
            [3.0 / 16.0, 5.0 / 16.0, 0.5, 1.0]
        );
        unsafe {
            d.destroy_pipeline(pipeline, None);
            d.destroy_pipeline_layout(layout, None);
            d.destroy_descriptor_pool(pool, None);
            d.destroy_descriptor_set_layout(set_layout, None);
        }
        t.destroy(d);
    }

    /// A half float's value (exact for the values this test writes).
    fn half_to_f32(h: u16) -> f32 {
        let e = ((h >> 10) & 0x1f) as i32;
        let m = (h & 0x3ff) as f32;
        let v = if e == 0 {
            m / 1024.0 * 2f32.powi(-14)
        } else {
            (1.0 + m / 1024.0) * 2f32.powi(e - 15)
        };
        if h & 0x8000 != 0 {
            -v
        } else {
            v
        }
    }
}
