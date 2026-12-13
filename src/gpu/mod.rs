//! Vulkan device, swapchain and frame graph.
//!
//! Everything below the 2D renderer: the instance/device/queue
//! ([`context::Gfx`]), the swapchain, offscreen [`target::Target`]s, buffer and
//! texture [`upload`], the per-frame [`frame::Frame`] with its pass builder,
//! [`slab`]s of same-sized targets, graphics and compute [`pipeline`]
//! construction, full-target [`effect::Effect`] passes, keeping a window's
//! swapchain up to date and moving it onto the GPU that composites it
//! ([`follow`]), and the platform's window [`surface`].
//!
//! [`crate::render2d`] draws through this; nothing here knows about widgets,
//! paths or text.

pub mod context;
pub mod effect;
pub mod follow;
pub mod frame;
pub mod ledger;
pub mod pipeline;
pub mod present;
pub mod slab;
pub mod surface;
pub mod swapchain;
pub mod target;
pub mod upload;

pub use context::{
    drivers_without_internal_gpu, Features, Gfx, Presented, Submission, Submitted, Window,
};
pub use effect::Effect;
pub use follow::{GpuState, Settled, SurfaceState};
pub use frame::{Compute, Frame, Pass, Screen};
pub use pipeline::{
    compute_pipeline, pipeline_layout, Blend, Depth, PipelineBuilder, VertexLayout,
};
pub use present::{Fixed, MailboxWhileResizing, Present, PresentCx};
pub use slab::Slab;
#[cfg(target_os = "linux")]
pub use target::Dmabuf;
pub use target::Target;
