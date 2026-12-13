//! Stage: a small Vulkan toolset for Linux apps and games.
//!
//! An app owns its loop and calls Stage as a toolset. It describes
//! itself with a [`Config`], keeps a [`Stage`] (images, sound, input and the
//! frame's [`Draw`]s), and opens a [`Window`]. Each frame it polls the
//! window, steps the app, draws, and presents. An app can step by each
//! frame's elapsed time from a [`Clock`], or run the fixed ticks a
//! [`FixedStep`] counts:
//!
//! ```no_run
//! # fn tick(_: &mut impl stage::Engine<u8>, _: f32) {}
//! # fn draw(_: &mut impl stage::Engine<u8>) {}
//! # fn main() -> Result<(), String> {
//! # let config: stage::Config<u8> = todo!();
//! # let assets = std::path::Path::new("assets");
//! let mut stage = stage::Stage::new(&config, assets, true);
//! let mut window = stage::Window::open(&config, assets)?;
//! let mut clock = stage::Clock::new();
//! while window.poll(&mut stage) {
//!     tick(&mut stage, clock.dt());
//!     stage.end_tick();
//!     stage.clear_draws();
//!     draw(&mut stage);
//!     window.present(&stage)?;
//! }
//! # Ok(())
//! # }
//! ```
//!
//! App code written against the [`Engine`] trait rather than [`Stage`] can
//! run on another implementation of it. Draws are in the app's own
//! resolution, which the window letterboxes.
//!
//! The lower layers are public for apps that need more than [`Draw`]:
//!
//! | Module | What It Holds |
//! | --- | --- |
//! | [`window`] | The Wayland connection, window, keyboard and pointer |
//! | [`gpu`] | Vulkan device, swapchain, targets, uploads, pipelines, frames |
//! | [`render2d`] | An immediate-mode quad batcher fed by a [`render2d::DrawList`] |
//! | [`text`] | Shaped text through glyph atlases, into a draw list |
//! | [`vg`] | Vector paths over `render2d` |
//! | [`geom`], [`math`] | 2D points and rects; 3D math in Vulkan's conventions |
//! | [`log`] | Leveled, categorised logging to stderr |

mod app;
mod audio;
mod display;
mod images;

#[cfg(target_os = "linux")]
pub mod gamepad;
pub mod geom;
pub mod gpu;
pub mod input;
pub mod log;
pub mod math;
pub mod render2d;
pub mod text;
pub mod vg;
pub mod window;

pub use app::{Clock, Config, Draw, Engine, FixedStep, Keys, Pointer, Stage, Status};
pub use audio::Audio;
pub use display::Window;
pub use gpu::{
    Blend, Depth, Effect, Features, Frame, Gfx, GpuState, Pass, PipelineBuilder, Screen, Settled,
    Target, VertexLayout,
};
pub use images::{Bitmap, Image, Images};
pub use render2d::Filter;
/// The keyboard's key names, for [`Config::key_for`].
pub use xkbcommon::xkb::keysyms;

/// Number of frames the renderer keeps in flight. Per-frame resources
/// (command buffers, vertex buffers, descriptor pools) are allocated this many
/// times and cycled, so a frame never writes to memory the GPU may still be
/// reading.
pub const FRAMES_IN_FLIGHT: usize = 2;
