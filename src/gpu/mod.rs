//! Vulkan device, swapchain and frame graph.
//!
//! Everything below the 2D renderer: the instance/device/queue
//! ([`context::Gfx`]), the swapchain, offscreen [`target::Target`]s, buffer and
//! texture [`upload`] (flat, array and volume textures), the per-frame
//! [`frame::Frame`] with its pass builder and readbacks,
//! [`slab`]s of same-sized targets, graphics and compute [`pipeline`]
//! construction, full-target [`effect::Effect`] passes, and moving a window
//! onto the GPU that composites it ([`follow`]).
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
pub mod swapchain;
pub mod target;
pub mod upload;

#[cfg(test)]
mod tests;

pub use context::{
    drivers_without_internal_gpu, Features, Gfx, Presented, ReadBuffer, Readback, Submission,
    Submitted, Window,
};
pub use effect::Effect;
pub use follow::{GpuState, Settled};
pub use frame::{Compute, Frame, Pass, ReadbackId, Screen, MAX_COLOR_TARGETS};
pub use pipeline::{
    compute_pipeline, pipeline_layout, Blend, BlendTerm, Depth, PipelineBuilder, Stencil,
    StencilFace, VertexLayout,
};
pub use present::{Fixed, MailboxWhileResizing, Present, PresentCx};
pub use slab::Slab;
pub use target::{Dmabuf, Target};
