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
//!
//! A pass draws into up to [`MAX_COLOR_TARGETS`] colour targets at once
//! ([`PassBuilder::also`]), and its depth target brings a stencil buffer when
//! its format carries one.
//!
//! A frame can also copy pixels back to the host without waiting for them:
//! [`Frame::read_back`] records the copy and
//! [`Gfx::poll_readback`](super::Gfx::poll_readback) hands the pixels over
//! once the GPU has run the frame.

use ash::vk;

use super::effect::Effect;
use super::target::Target;
use super::upload::{self, Buffer};

/// The most colour targets one pass draws into.
pub const MAX_COLOR_TARGETS: usize = 4;

/// A readback recorded with [`Frame::read_back`]: what
/// [`Gfx::poll_readback`](super::Gfx::poll_readback) is asked with for its
/// pixels.
///
/// It owns the request. Dropping it gives the readback up, and its buffer
/// is let go once the GPU has finished with it, so a readback nobody
/// collects cannot pile up.
#[derive(Debug)]
pub struct ReadbackHandle {
    pub(crate) id: u64,
    /// Shared with the context, which sees the request is given up when
    /// it holds the last of it.
    _held: std::sync::Arc<()>,
}

static NEXT_READBACK_ID: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);

/// A readback a frame recorded: the host buffer its copy lands in.
pub(crate) struct RecordedRead {
    pub id: u64,
    /// The context's share of the handle; see [`RecordedRead::given_up`].
    held: std::sync::Arc<()>,
    pub buf: Buffer,
    pub len: usize,
}

impl RecordedRead {
    /// Whether the handle was dropped, so no one can ask for the pixels.
    pub fn given_up(&self) -> bool {
        std::sync::Arc::strong_count(&self.held) == 1
    }
}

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

/// A pass's depth target on entry: `Some(v)` clears to `v`, `None` keeps
/// what is there. `stencil` is `None` for a target without one.
#[derive(Clone, Copy)]
struct DepthAttach {
    view: vk::ImageView,
    depth: Option<f32>,
    stencil: Option<Option<u32>>,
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

impl Pass<'_> {
    /// The value draws compare the stencil buffer with and write to it, for
    /// both faces. Set it after binding a pipeline built with a
    /// [`Stencil`](super::pipeline::Stencil), and before its first draw:
    /// binding a pipeline without one forgets the value.
    pub fn stencil_reference(&self, reference: u32) {
        unsafe {
            self.device.cmd_set_stencil_reference(
                self.cmd,
                vk::StencilFaceFlags::FRONT_AND_BACK,
                reference,
            )
        };
    }
}

pub struct Frame<'g> {
    device: &'g ash::Device,
    mem_props: &'g vk::PhysicalDeviceMemoryProperties,
    cmd: vk::CommandBuffer,
    frame_idx: usize,
    screen_image: vk::Image,
    screen_view: vk::ImageView,
    screen_extent: vk::Extent2D,
    screen_layout: vk::ImageLayout,
    /// Readbacks recorded so far, for the context to track once it submits.
    readbacks: Vec<RecordedRead>,
    /// Buffers of finished readbacks, to use again; see [`take_spare`].
    spare: &'g SpareReads,
}

/// Host buffers that finished readbacks leave behind. A readback asked for
/// every frame, as a streamed view asks, would otherwise allocate and free
/// one each time.
pub(crate) type SpareReads = std::cell::RefCell<Vec<Buffer>>;

/// The most spare buffers kept. The oldest goes first, so buffers of a
/// size no longer asked for drain away.
pub(crate) const SPARE_READS: usize = 8;

/// A spare buffer of exactly `len` bytes, if one is kept.
fn take_spare(spare: &SpareReads, len: usize) -> Option<Buffer> {
    let mut spare = spare.borrow_mut();
    let at = spare.iter().position(|b| b.size == len as u64)?;
    Some(spare.remove(at))
}

impl<'g> Frame<'g> {
    /// `screen` is the swapchain image, its view and size, all null and
    /// empty for a frame drawn offscreen.
    pub(crate) fn new(
        device: &'g ash::Device,
        mem_props: &'g vk::PhysicalDeviceMemoryProperties,
        cmd: vk::CommandBuffer,
        frame_idx: usize,
        screen: (vk::Image, vk::ImageView, vk::Extent2D),
        spare: &'g SpareReads,
    ) -> Frame<'g> {
        let (screen_image, screen_view, screen_extent) = screen;
        Frame {
            device,
            mem_props,
            readbacks: Vec::new(),
            spare,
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
            extra: Vec::new(),
            depth: None,
            stencil: None,
        }
    }

    /// Copy `region` of `src` back to the host, as of this point in the
    /// frame, without waiting for it. The pixels come from
    /// [`Gfx::poll_readback`](super::Gfx::poll_readback) once the GPU has
    /// run the frame, usually a frame or two later, so a screenshot or a
    /// picked pixel never stalls the frame that asked.
    ///
    /// `src` is a colour target, or a depth target for its depth. Call this
    /// between passes: Vulkan forbids a copy inside one.
    pub fn read_back(
        &mut self,
        src: &Target,
        region: vk::Rect2D,
    ) -> Result<ReadbackHandle, String> {
        let (x, y) = (region.offset.x, region.offset.y);
        let (w, h) = (region.extent.width, region.extent.height);
        let inside = x >= 0
            && y >= 0
            && w > 0
            && h > 0
            && (x as u32).checked_add(w) <= Some(src.extent.width)
            && (y as u32).checked_add(h) <= Some(src.extent.height);
        if !inside {
            return Err(format!(
                "readback of {w}x{h} at ({x}, {y}) is outside a {}x{} target",
                src.extent.width, src.extent.height
            ));
        }
        let (aspect, bpp) = match src.is_depth() {
            true => (vk::ImageAspectFlags::DEPTH, depth_bytes(src.format)),
            false => (
                vk::ImageAspectFlags::COLOR,
                upload::bytes_per_pixel(src.format).unwrap_or(4),
            ),
        };
        let len = w as usize * h as usize * bpp as usize;
        let buf = match take_spare(self.spare, len) {
            Some(buf) => buf,
            None => upload::create_host_buffer(
                self.device,
                self.mem_props,
                len as u64,
                vk::BufferUsageFlags::TRANSFER_DST,
            )?,
        };
        self.transition(
            Attachment::Target(src),
            vk::ImageLayout::TRANSFER_SRC_OPTIMAL,
        );
        let copy = vk::BufferImageCopy::default()
            .image_subresource(
                vk::ImageSubresourceLayers::default()
                    .aspect_mask(aspect)
                    .layer_count(1),
            )
            .image_offset(vk::Offset3D { x, y, z: 0 })
            .image_extent(vk::Extent3D {
                width: w,
                height: h,
                depth: 1,
            });
        unsafe {
            self.device.cmd_copy_image_to_buffer(
                self.cmd,
                src.image(),
                vk::ImageLayout::TRANSFER_SRC_OPTIMAL,
                buf.buf,
                &[copy],
            );
        }
        let id = NEXT_READBACK_ID.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let held = std::sync::Arc::new(());
        self.readbacks.push(RecordedRead {
            id,
            held: held.clone(),
            buf,
            len,
        });
        Ok(ReadbackHandle { id, _held: held })
    }

    /// The readbacks this frame recorded, handed to the context to track.
    pub(crate) fn take_readbacks(&mut self) -> Vec<RecordedRead> {
        std::mem::take(&mut self.readbacks)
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
            Attachment::Target(t) => (t.attachment_view(), t.extent),
        };
        let set = effect.source_set(self.device, src)?;
        self.transition(
            Attachment::Target(src),
            vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL,
        );
        self.transition(dst, vk::ImageLayout::COLOR_ATTACHMENT_OPTIMAL);
        unsafe {
            self.begin_rendering(&[(view, Load::Discard)], extent, None);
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
        colors: &[(vk::ImageView, Load)],
        extent: vk::Extent2D,
        depth: Option<DepthAttach>,
    ) {
        let attachments: Vec<_> = colors
            .iter()
            .map(|&(view, load)| {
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
                vk::RenderingAttachmentInfo::default()
                    .image_view(view)
                    .image_layout(vk::ImageLayout::COLOR_ATTACHMENT_OPTIMAL)
                    .load_op(load_op)
                    .store_op(vk::AttachmentStoreOp::STORE)
                    .clear_value(clear)
            })
            .collect();
        let mut info = vk::RenderingInfo::default()
            .render_area(vk::Rect2D {
                offset: vk::Offset2D { x: 0, y: 0 },
                extent,
            })
            .layer_count(1)
            .color_attachments(&attachments);
        // Depth and stencil are one image attached twice, each with its own
        // load. Kept, not discarded: a depth prepass is worthless if the
        // geometry pass cannot read what it wrote, a shadow map is sampled
        // after the pass that fills it, and a mask is drawn before what it
        // masks.
        let part = |view, clear: Option<vk::ClearDepthStencilValue>| {
            vk::RenderingAttachmentInfo::default()
                .image_view(view)
                .image_layout(vk::ImageLayout::DEPTH_STENCIL_ATTACHMENT_OPTIMAL)
                .load_op(match clear {
                    Some(_) => vk::AttachmentLoadOp::CLEAR,
                    None => vk::AttachmentLoadOp::LOAD,
                })
                .store_op(vk::AttachmentStoreOp::STORE)
                .clear_value(vk::ClearValue {
                    depth_stencil: clear.unwrap_or_default(),
                })
        };
        // Held out here so they outlive the `info` that borrows them.
        let depth_attachment = depth.map(|d| {
            let clear = |depth| vk::ClearDepthStencilValue { depth, stencil: 0 };
            part(d.view, d.depth.map(clear))
        });
        let stencil_attachment = depth.and_then(|d| {
            let clear = |stencil| vk::ClearDepthStencilValue {
                depth: 0.0,
                stencil,
            };
            d.stencil.map(|s| part(d.view, s.map(clear)))
        });
        if let Some(d) = depth_attachment.as_ref() {
            info = info.depth_attachment(d);
        }
        if let Some(s) = stencil_attachment.as_ref() {
            info = info.stencil_attachment(s);
        }
        self.device.cmd_begin_rendering(self.cmd, &info);
    }

    /// Copy a finished colour target onto the screen, scaled to fit it: the
    /// whole of a frame that only shows what another frame drew. It needs no
    /// pipeline or buffers, so it can't disturb those a frame in flight is
    /// still reading. The swapchain must allow copies into its images
    /// ([`Swapchain::copy_into`](super::swapchain::Swapchain)).
    pub fn show(&mut self, t: &Target) -> Result<(), String> {
        let _ = self.screen()?;
        self.transition(Attachment::Target(t), vk::ImageLayout::TRANSFER_SRC_OPTIMAL);
        self.transition(Attachment::Screen, vk::ImageLayout::TRANSFER_DST_OPTIMAL);
        let layers = vk::ImageSubresourceLayers::default()
            .aspect_mask(vk::ImageAspectFlags::COLOR)
            .layer_count(1);
        let corner = |e: vk::Extent2D| vk::Offset3D {
            x: e.width as i32,
            y: e.height as i32,
            z: 1,
        };
        let region = vk::ImageBlit::default()
            .src_subresource(layers)
            .src_offsets([vk::Offset3D::default(), corner(t.extent)])
            .dst_subresource(layers)
            .dst_offsets([vk::Offset3D::default(), corner(self.screen_extent)]);
        unsafe {
            self.device.cmd_blit_image(
                self.cmd,
                t.image(),
                vk::ImageLayout::TRANSFER_SRC_OPTIMAL,
                self.screen_image,
                vk::ImageLayout::TRANSFER_DST_OPTIMAL,
                &[region],
                vk::Filter::LINEAR,
            );
        }
        Ok(())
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
    /// Colour targets after the first, each with its own load or `None` to
    /// follow the pass's.
    extra: Vec<(&'t Target, Option<Load>)>,
    /// The depth buffer and what happens to it on entry: `Some(v)` clears to
    /// `v`, `None` keeps what is there.
    depth: Option<(&'t Target, Option<f32>)>,
    /// What happens to the depth target's stencil on entry, when the app
    /// said: `Some(v)` clears to `v`, `None` keeps it. Unsaid, it follows the
    /// depth.
    stencil: Option<Option<u32>>,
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

    /// Draw into `target` as well, as the next colour target: the shader's
    /// output at the next location. It is cleared or kept as the pass's
    /// first target is. Every target is the same size, and a pass takes
    /// [`MAX_COLOR_TARGETS`] in all.
    ///
    /// Pipelines drawn in the pass name each target's format in the same
    /// order. A shader writing more outputs than the pass has targets is
    /// fine: the extra writes are dropped.
    pub fn also(mut self, target: &'t Target) -> Self {
        self.extra.push((target, None));
        self
    }

    /// [`also`](Self::also), clearing this target to its own `color`.
    pub fn also_clear(mut self, target: &'t Target, color: [f32; 4]) -> Self {
        self.extra.push((target, Some(Load::Clear(color))));
        self
    }

    /// Clear the depth target's stencil to `value` on entry, whatever
    /// happens to its depth. Unsaid, stencil is cleared to 0 when the depth
    /// is cleared and kept when the depth is kept.
    pub fn stencil_clear(mut self, value: u32) -> Self {
        self.stencil = Some(Some(value));
        self
    }

    /// Keep the depth target's stencil on entry, whatever happens to its
    /// depth: a mask drawn by an earlier pass survives a depth clear.
    pub fn stencil_keep(mut self) -> Self {
        self.stencil = Some(None);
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
            extra,
            depth,
            stencil,
        } = self;
        let (view, extent) = match dst {
            Attachment::Screen => frame.screen()?,
            Attachment::Target(t) => (t.attachment_view(), t.extent),
        };
        // Checked before anything is recorded: mismatched extents are a
        // validation error deep inside cmd_begin_rendering, and the message
        // there says nothing about which two attachments disagreed.
        if extra.len() >= MAX_COLOR_TARGETS {
            return Err(format!(
                "a pass takes {MAX_COLOR_TARGETS} colour targets, not {}",
                extra.len() + 1
            ));
        }
        for (i, (t, _)) in extra.iter().enumerate() {
            if t.is_depth() {
                return Err(format!("colour target {} is a depth target", i + 1));
            }
            if t.extent != extent {
                return Err(format!(
                    "colour target {} is {}x{} but the pass renders {}x{}",
                    i + 1,
                    t.extent.width,
                    t.extent.height,
                    extent.width,
                    extent.height
                ));
            }
            let first = matches!(dst, Attachment::Target(d) if d.id() == t.id());
            if first || extra[..i].iter().any(|(o, _)| o.id() == t.id()) {
                return Err(format!("colour target {} is in the pass twice", i + 1));
            }
        }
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
        if stencil.is_some() && !depth.is_some_and(|(d, _)| d.has_stencil()) {
            return Err("the pass sets stencil but its depth target has none".into());
        }
        frame.transition(dst, vk::ImageLayout::COLOR_ATTACHMENT_OPTIMAL);
        for (t, _) in &extra {
            frame.transition(
                Attachment::Target(t),
                vk::ImageLayout::COLOR_ATTACHMENT_OPTIMAL,
            );
        }
        if let Some((d, _)) = depth {
            frame.transition(
                Attachment::Target(d),
                vk::ImageLayout::DEPTH_STENCIL_ATTACHMENT_OPTIMAL,
            );
        }
        let mut colors = vec![(view, load)];
        colors.extend(
            extra
                .iter()
                .map(|(t, own)| (t.attachment_view(), own.unwrap_or(load))),
        );
        let depth_attach = depth.map(|(d, clear)| DepthAttach {
            view: d.attachment_view(),
            depth: clear,
            // Unsaid, stencil follows the depth: cleared to 0 with it.
            stencil: d.has_stencil().then(|| stencil.unwrap_or(clear.map(|_| 0))),
        });
        unsafe { frame.begin_rendering(&colors, extent, depth_attach) };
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
        // Copied to the host by a readback.
        vk::ImageLayout::TRANSFER_SRC_OPTIMAL => (
            vk::PipelineStageFlags2::COPY,
            if dst {
                vk::AccessFlags2::TRANSFER_READ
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

/// Bytes a pixel of a depth format's depth takes when copied to a buffer.
fn depth_bytes(format: vk::Format) -> u32 {
    match format {
        vk::Format::D16_UNORM | vk::Format::D16_UNORM_S8_UINT => 2,
        _ => 4,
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
