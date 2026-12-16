//! Stage: a small toolset for apps and games, 2D and 3D.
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
//! let files = stage::Vfs::dir("assets");
//! let mut stage = stage::Stage::new(&config, files, true);
//! let mut window = stage::Window::open(&config, &stage)?;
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
//! run on another implementation of it. Draws are in the app's own pixels:
//! a fixed resolution the window letterboxes, or the whole window divided
//! by a UI scale (see [`Fit`]).
//!
//! # Platforms
//!
//! Stage splits into a portable core and a platform backend. The core holds
//! no platform types: input arrives as [`input::InputEvent`]s, files come
//! through a [`vfs::Vfs`], and drawing is described by [`Draw`]. A port to
//! another platform writes a new backend behind those, and app code doesn't
//! change.
//!
//! | Portable Module | What It Holds |
//! | --- | --- |
//! | [`input`] | Keys, pads and pointers; players and their bindings; input scripts |
//! | [`clock`] | Frame time, fixed ticks and a pausable game clock |
//! | [`vfs`] | Folders and packs, read by file name |
//! | [`save`] | Per-user folders, safe writes, settings |
//! | [`model`] | glTF models, skeletons, animation clips and morph targets |
//! | [`scene`] | Models placed in a 3D frame, its camera and light |
//! | [`camera`], [`camera2d`] | 3D orbit and fly cameras; a following 2D camera |
//! | [`geom`], [`math`] | 2D points and rects; 3D math in Vulkan's conventions |
//! | [`log`] | Leveled, categorised logging to stderr and a file |
//! | [`args`] | The flags every app can take: headless, script, mute, log |
//!
//! The Linux backend draws with Vulkan in a Wayland window. Its lower layers
//! are public for apps that need more than [`Draw`]:
//!
//! | Linux Module | What It Holds |
//! | --- | --- |
//! | [`window`] | The Wayland connection, window, keyboard, pointer and compositor pads |
//! | [`gamepad`] | Gamepads read from the kernel's event devices |
//! | [`gpu`] | Vulkan device, swapchain, targets, uploads, pipelines, frames |
//! | [`render2d`] | An immediate-mode quad batcher fed by a [`render2d::DrawList`] |
//! | [`render3d`] | Skinned, morphed, lit models drawn from a frame's [`scene`] |
//! | [`text`] | Shaped text through glyph atlases, into a draw list |
//! | [`vg`] | Vector paths over `render2d` |

mod app;
mod audio;
mod cursor;
mod images;
mod shape;

pub mod args;
pub mod camera;
pub mod camera2d;
pub mod clock;
pub mod geom;
pub mod input;
pub mod log;
pub mod math;
pub mod model;
pub mod save;
pub mod scene;
pub mod vfs;

#[cfg(target_os = "linux")]
mod display;
#[cfg(target_os = "linux")]
pub mod gamepad;
#[cfg(target_os = "linux")]
pub mod gpu;
#[cfg(target_os = "linux")]
mod image_upload;
#[cfg(target_os = "linux")]
pub mod render2d;
#[cfg(target_os = "linux")]
pub mod render3d;
#[cfg(target_os = "linux")]
pub mod text;
#[cfg(target_os = "linux")]
pub mod vg;
#[cfg(target_os = "linux")]
pub mod window;

pub use app::{
    Align, BlendMode, Config, Corners, Draw, Engine, Filter, Fit, Group, Icon, Label, Material,
    Mesh2d, MeshVertex, RoundRect, Ruby, Shade, Sprite, Stage, Status, SurfaceId, View2d,
    MATERIAL_PARAMS, MAX_UI_SCALE, MIN_UI_SCALE,
};
pub use audio::{
    Audio, Bus, Emitter, Listener, Mixer, Play, SoundHandle, SoundSource, SoundWriter,
    SPEED_OF_SOUND,
};
pub use clock::{Clock, FixedStep, GameClock};
pub use cursor::Cursor;
pub use images::{Alpha, AlphaMask, Bitmap, Image, ImageOptions, ImageStats, Images, PlaneFormat};
pub use input::{
    Axis, Button, InputMap, Key, MouseButton, Origin, PadChoice, Player, Pointer, PointerChoice,
    Side, Source, Stick,
};
pub use shape::{FontId, FontMetrics, TextLayout, TextLine};
pub use vfs::Vfs;

#[cfg(target_os = "linux")]
pub use display::{SurfaceDesc, SurfacePixels, Window};
#[cfg(target_os = "linux")]
pub use gpu::{
    Blend, BlendTerm, Depth, Effect, Features, Frame, Gfx, GpuState, Pass, PipelineBuilder,
    Readback, ReadbackHandle, Screen, Settled, Stencil, StencilFace, Target, VertexLayout,
};

/// Number of frames the renderer keeps in flight. Per-frame resources
/// (command buffers, vertex buffers, descriptor pools) are allocated this many
/// times and cycled, so a frame never writes to memory the GPU may still be
/// reading.
pub const FRAMES_IN_FLIGHT: usize = 2;
