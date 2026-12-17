//! The app's window: a Wayland window drawn with Vulkan, or an offscreen
//! one for headless runs. The app's loop polls it for input, then presents
//! the frame the app drew.
//!
//! A headless window steps time by a 60th of a second a frame, so a
//! scripted run plays the same however fast the machine is. See
//! [`crate::args`] for the flags that ask for one.

use std::hash::Hash;
use std::os::fd::AsRawFd;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use ash::vk;
use wayland_client::{Connection, EventQueue, Proxy};

use crate::app::{Config, Draw, Fit, Stage, SurfaceId};
use crate::clock;
use crate::geom::{Point, Rect};
use crate::gpu::upload::{self, Texture};
use std::collections::VecDeque;

use crate::gpu::{ReadbackHandle, Target};
use crate::image_upload::{Made, Uploader};
use crate::images::{Image, Images};
use crate::input::{
    InputEvent, Key, MouseButton, Origin, PadEvent, PointerChange, PointerState, Script, Step,
    MAX_PADS,
};
use crate::render2d::{DrawList, Filter, Renderer2d, Rgba, TexSets, TexSlot};
use crate::render3d::Renderer3d;
use crate::shape::{Spacing, TextLayout, TextLine};
use crate::text::{IconId, TextSystem, Weight};
use crate::window::wayland::{self, Platform, TouchChange};
use crate::{Gfx, Screen};

/// Maps the app's pixels into the window: scaled to fit and centred. A
/// window fit is the same mapping, its size being the window's divided by
/// the UI scale.
#[derive(Clone, Copy)]
struct View {
    scale: f32,
    x: f32,
    y: f32,
}

impl View {
    fn new(game: (f32, f32), window_w: f32, window_h: f32) -> View {
        let scale = (window_w / game.0).min(window_h / game.1);
        View {
            scale,
            x: (window_w - game.0 * scale) / 2.0,
            y: (window_h - game.1 * scale) / 2.0,
        }
    }

    fn to_window(&self, x: f32, y: f32) -> Point {
        Point::new(self.x + x * self.scale, self.y + y * self.scale)
    }

    fn to_game(&self, x: f32, y: f32) -> (f32, f32) {
        ((x - self.x) / self.scale, (y - self.y) / self.scale)
    }
}

/// Fit the app's space to the window's logical size and the UI scale, tell
/// the app its size and pixel scale, and map it into the window. `display`
/// is screen pixels per logical pixel.
fn refit<A: Copy + Eq + Hash>(
    fit: Fit,
    game_size: &mut (f32, f32),
    window: Point,
    display: f32,
    stage: &mut Stage<A>,
) -> View {
    use crate::Engine;
    if fit == Fit::Window {
        let s = stage.ui_scale();
        *game_size = (window.x / s, window.y / s);
    }
    let view = View::new(*game_size, window.x, window.y);
    stage.size = *game_size;
    stage.pixel_scale = view.scale * display;
    view
}

/// The text system's id for an app's icon: the upper half of the ids, so
/// it never meets one an app chose for the text system itself.
fn app_icon(icon: crate::Icon) -> IconId {
    IconId::new(0x8000_0000 | icon.0)
}

/// Whether the window's compositor gives it gamepads itself.
fn platform_has_pads(backend: &Backend) -> bool {
    matches!(backend, Backend::Wayland { platform, .. } if platform.has_compositor_pads())
}

fn rgb(color: u32) -> Rgba {
    let [_, r, g, b] = color.to_be_bytes();
    Rgba::new(r as f32 / 255.0, g as f32 / 255.0, b as f32 / 255.0, 1.0)
}

/// Images on the GPU, by image id, with the descriptor sets the renderer
/// samples them through. An image still loading, or freed, has a null set
/// and no texture.
#[derive(Default)]
struct Textures {
    list: Vec<Option<Texture>>,
    sets: Vec<vk::DescriptorSet>,
    /// Streams images onto this GPU; made on first use.
    uploader: Option<Uploader>,
    /// Upload times of images uploaded for `load` this frame, until the
    /// images hear they're ready.
    loaded_now: std::collections::HashMap<usize, f64>,
    /// Textures let go while the GPU may still use them, with the frame
    /// count they were let go at.
    retired: Vec<(u64, Texture, vk::DescriptorSet)>,
    /// App materials handed to the renderer so far.
    materials: usize,
}

/// An offscreen target the renderer can sample.
struct Layer {
    key: LayerKey,
    target: Target,
    set: vk::DescriptorSet,
}

impl Layer {
    fn new(
        gfx: &Gfx,
        renderer: &Renderer2d,
        key: LayerKey,
        extent: vk::Extent2D,
    ) -> Result<Layer, String> {
        let target = gfx.create_target(extent, gfx.format())?;
        let set = renderer.register_texture(&gfx.device, &target.texture)?;
        Ok(Layer { key, target, set })
    }

    fn destroy(self, gfx_device: &ash::Device, renderer: &Renderer2d) {
        renderer.free_texture_set(gfx_device, self.set);
        self.target.destroy(gfx_device);
    }
}

/// The key of a further surface's own target, among layers.
const PICTURE: LayerKey = (usize::MAX - 2, 0);

/// One place a frame is drawn: the window, or a further surface drawn
/// offscreen. Each fits the app's pixels to its own size, and keeps the
/// targets that are sized to it.
struct Surface {
    fit: Fit,
    /// Its space, in app pixels.
    game_size: (f32, f32),
    view: View,
    /// Its size in logical pixels.
    size: Point,
    /// Physical pixels per logical one.
    scale: f32,
    clear: [f32; 4],
    /// Made on its first frame with 3D draws.
    depth: Option<Target>,
    /// Offscreen layers for groups, by the frame's layer index.
    layers: Vec<Layer>,
    /// The scene and its ping-pong partner, while post effects run.
    post: Vec<Layer>,
    /// What a further surface draws into, which other surfaces can show.
    /// The window has one only while its frames go to a target of its own
    /// and not straight to the screen.
    picture: Option<Layer>,
    /// Its pixels, read back for the app when asked.
    read: Option<Readback>,
    /// A further surface that is a window of its own: its picture is
    /// copied there each frame.
    shown: Option<Shown>,
    /// A further surface the app removed. It keeps its place so the ids
    /// after it stay theirs, and holds nothing on the GPU.
    gone: bool,
}

/// A further surface's own window. Its frame only copies the picture the
/// main frame drew, so it needs none of the renderers' per-frame buffers,
/// which the main frame may still be using.
struct Shown {
    /// The platform's number for the window.
    index: usize,
    /// Where it presents; `None` once closed, and across a move between
    /// GPUs.
    gpu: Option<crate::gpu::Window>,
    /// Frames it has shown.
    frames: u64,
    /// The window's Wayland surface, to present to again after such a move.
    ptr: *mut std::ffi::c_void,
}

/// A surface's pixels on their way back to the app. Each frame asks for a
/// copy of the surface, and the copy is collected on a later frame once the
/// GPU has made it, so nothing waits.
#[derive(Default)]
struct Readback {
    /// Copies asked for and not yet collected, oldest first.
    waiting: VecDeque<Copied>,
    /// The newest pixels collected, with their frame and size.
    latest: Option<(Copied, Vec<u8>)>,
}

/// One frame's copy of a surface. Dropped uncollected, it is given up.
struct Copied {
    handle: ReadbackHandle,
    /// The frame it shows.
    frame: u64,
    /// The surface's size in pixels on that frame.
    size: (u32, u32),
    /// Blue comes first in what the GPU hands back.
    bgra: bool,
}

impl Readback {
    /// Take in every copy the GPU has finished, keeping the newest.
    fn collect(&mut self, gfx: &Gfx) {
        while let Some(next) = self.waiting.pop_front() {
            match gfx.poll_readback(&next.handle) {
                crate::gpu::Readback::Pending => {
                    self.waiting.push_front(next);
                    break;
                }
                crate::gpu::Readback::Done(mut bytes) => {
                    if next.bgra {
                        for px in bytes.chunks_exact_mut(4) {
                            px.swap(0, 2);
                        }
                    }
                    self.latest = Some((next, bytes));
                }
                crate::gpu::Readback::Failed(e) => crate::log_w!("Render", "readback: {e}"),
            }
        }
    }
}

impl Surface {
    fn new(fit: Fit, game_size: (f32, f32), clear: [f32; 4], size: Point, scale: f32) -> Surface {
        Surface {
            fit,
            game_size,
            view: View::new(game_size, size.x, size.y),
            size,
            scale,
            clear,
            depth: None,
            layers: Vec::new(),
            post: Vec::new(),
            picture: None,
            read: None,
            shown: None,
            gone: false,
        }
    }

    /// Take a new size in logical pixels and scale, as a window is given
    /// them: its picture is made again to match. The caller has waited for
    /// the GPU to be idle.
    fn resize(
        &mut self,
        size: Point,
        scale: f32,
        gfx: &Gfx,
        renderer: &Renderer2d,
    ) -> Result<(), String> {
        (self.size, self.scale) = (size, scale);
        if self.fit == Fit::Window {
            self.game_size = (size.x, size.y);
        }
        self.view = View::new(self.game_size, size.x, size.y);
        if let Some(old) = self.picture.take() {
            old.destroy(&gfx.device, renderer);
        }
        self.make_picture(gfx, renderer)
    }

    /// Its size in physical pixels.
    fn extent(&self) -> vk::Extent2D {
        vk::Extent2D {
            width: ((self.size.x * self.scale).round() as u32).max(1),
            height: ((self.size.y * self.scale).round() as u32).max(1),
        }
    }

    /// Free what it holds on the GPU. The caller has waited for the GPU to
    /// be idle, and frees the renderer (whose pools hold the sets) after.
    fn release(&mut self, gfx: &Gfx) {
        if let Some(d) = self.depth.take() {
            d.destroy(&gfx.device);
        }
        let layers = self.layers.drain(..).chain(self.post.drain(..));
        for layer in layers.chain(self.picture.take()) {
            layer.target.destroy(&gfx.device);
        }
        if let Some(w) = self.shown.as_mut().and_then(|s| s.gpu.take()) {
            gfx.close_window(w);
        }
    }

    /// Make a further surface's target, after a release or at its start.
    fn make_picture(&mut self, gfx: &Gfx, renderer: &Renderer2d) -> Result<(), String> {
        self.picture = Some(Layer::new(gfx, renderer, PICTURE, self.extent())?);
        Ok(())
    }
}

/// Keep `layers` matching `want`, each at its resolution of `extent`.
fn fit_layers(
    layers: &mut Vec<Layer>,
    want: &[LayerKey],
    extent: vk::Extent2D,
    gfx: &Gfx,
    renderer: &Renderer2d,
) -> Result<(), String> {
    let sized = |key: LayerKey| {
        let res = f32::from_bits(key.1);
        vk::Extent2D {
            width: ((extent.width as f32 * res).ceil() as u32).max(1),
            height: ((extent.height as f32 * res).ceil() as u32).max(1),
        }
    };
    while layers.len() > want.len() {
        layers.pop().unwrap().destroy(&gfx.device, renderer);
    }
    for (i, &key) in want.iter().enumerate() {
        let e = sized(key);
        let ok = layers
            .get(i)
            .is_some_and(|l| l.key == key && l.target.extent == e);
        if ok {
            continue;
        }
        let layer = Layer::new(gfx, renderer, key, e)?;
        if i < layers.len() {
            std::mem::replace(&mut layers[i], layer).destroy(&gfx.device, renderer);
        } else {
            layers.push(layer);
        }
    }
    Ok(())
}

/// Frames after which nothing submitted before can still be running: a
/// texture's last frame, and before it an upload copy, are both done.
const RETIRE_FRAMES: u64 = crate::FRAMES_IN_FLIGHT as u64 + 1;

impl Textures {
    fn grow(&mut self, n: usize) {
        if self.list.len() < n {
            self.list.resize_with(n, || None);
            self.sets.resize(n, vk::DescriptorSet::null());
        }
    }

    fn install(
        &mut self,
        made: Made,
        filter: Filter,
        device: &ash::Device,
        renderer: &Renderer2d,
    ) -> Result<(), String> {
        let filter = made.opts.filter.unwrap_or(filter);
        let set = renderer.register_texture_with(device, &made.texture, filter)?;
        self.sets[made.image.0] = set;
        self.list[made.image.0] = Some(made.texture);
        Ok(())
    }

    /// Stop drawing an image, and destroy its texture once no frame in
    /// flight can sample it.
    fn retire(&mut self, image: Image, frames: u64) {
        let Some(texture) = self.list.get_mut(image.0).and_then(Option::take) else {
            return;
        };
        let set = std::mem::replace(&mut self.sets[image.0], vk::DescriptorSet::null());
        self.retired.push((frames, texture, set));
        self.loaded_now.remove(&image.0);
    }

    /// Each frame, before the app draws: start uploading newly decoded
    /// images, submit the copies of those staged within this frame's
    /// budget, and let go of freed ones. Nothing here waits on the GPU.
    fn sync(
        &mut self,
        images: &mut Images,
        filter: Filter,
        gfx: &Gfx,
        renderer: &Renderer2d,
        frames: u64,
    ) -> Result<(), String> {
        for image in images.take_freed() {
            self.retire(image, frames);
        }
        for image in images.take_replaced() {
            self.retire(image, frames);
        }
        // Images loaded with `load` before this poll draw this frame too.
        self.upload_now(images, filter, gfx, renderer)?;
        let mut uploader = match self.uploader.take() {
            Some(u) => u,
            None => Uploader::new(gfx)?,
        };
        for up in images.take_decoded() {
            match self.loaded_now.remove(&up.image.0) {
                Some(ms) => {
                    images.uploaded(up.image, true, ms);
                }
                None => uploader.send(up),
            }
        }
        for (image, e) in uploader.poll(gfx) {
            crate::log_w!("Images", "{e}");
            images.uploaded(image, false, 0.0);
        }
        let made = uploader.submit(gfx);
        self.uploader = Some(uploader);
        for m in made? {
            if images.uploaded(m.image, true, m.ms) {
                self.install(m, filter, &gfx.device, renderer)?;
            } else {
                // Freed while it uploaded; its copy may still be running.
                self.retired
                    .push((frames, m.texture, vk::DescriptorSet::null()));
            }
        }
        self.sweep(frames, &gfx.device, renderer);
        Ok(())
    }

    /// Before drawing: upload the images the app loaded this frame with
    /// `load`, which it expects to draw at once.
    fn upload_now(
        &mut self,
        images: &Images,
        filter: Filter,
        gfx: &Gfx,
        renderer: &Renderer2d,
    ) -> Result<(), String> {
        self.grow(images.len());
        if self.uploader.is_none() {
            self.uploader = Some(Uploader::new(gfx)?);
        }
        let uploader = self.uploader.as_mut().expect("made above");
        let mut staged = Vec::new();
        for (image, bitmap, opts) in images.decoded_now() {
            if self.list[image.0].is_some() {
                continue;
            }
            match uploader.stage_now(image, bitmap, opts) {
                Ok(s) => staged.push(s),
                // The next poll hands it to the uploader, which reports it.
                Err(e) => crate::log_w!("Images", "{e}"),
            }
        }
        if staged.is_empty() {
            return Ok(());
        }
        for m in uploader.submit_only(gfx, staged)? {
            self.loaded_now.insert(m.image.0, m.ms);
            self.install(m, filter, &gfx.device, renderer)?;
        }
        Ok(())
    }

    /// Destroy retired textures no frame can still be using.
    fn sweep(&mut self, frames: u64, device: &ash::Device, renderer: &Renderer2d) {
        self.retired.retain(|(at, texture, set)| {
            if frames < at + RETIRE_FRAMES {
                return true;
            }
            if *set != vk::DescriptorSet::null() {
                renderer.free_texture_set(device, *set);
            }
            unsafe { upload::destroy_texture(device, texture) };
            false
        });
    }

    /// Free every texture and layer. The caller has waited for the GPU to
    /// be idle, and frees the renderer (whose pools hold the sets) after.
    fn release(&mut self, gfx: &Gfx) {
        let device = &gfx.device;
        if let Some(mut u) = self.uploader.take() {
            u.destroy(gfx);
        }
        for texture in self.list.drain(..).flatten() {
            unsafe { upload::destroy_texture(device, &texture) };
        }
        for (_, texture, _) in self.retired.drain(..) {
            unsafe { upload::destroy_texture(device, &texture) };
        }
        self.sets.clear();
        self.loaded_now.clear();
        self.materials = 0;
    }
}

/// Everything on the GPU, for [`Gfx::settle`] to move to another device.
struct GpuState<'a> {
    renderer: &'a mut Renderer2d,
    r3d: &'a mut Option<Renderer3d>,
    main: &'a mut Surface,
    extra: &'a mut Vec<Surface>,
    ts: &'a mut TextSystem,
    atlas_set: &'a mut vk::DescriptorSet,
    icon_set: &'a mut vk::DescriptorSet,
    textures: &'a mut Textures,
}

impl crate::GpuState for GpuState<'_> {
    fn release(&mut self, gfx: &Gfx) {
        if let Some(mut r) = self.r3d.take() {
            r.destroy(&gfx.device);
        }
        self.main.release(gfx);
        for s in self.extra.iter_mut() {
            s.release(gfx);
        }
        self.textures.release(gfx);
        self.ts.destroy_atlases(&gfx.device);
        // Last: its pool holds the descriptor sets.
        self.renderer.destroy(&gfx.device);
    }

    fn rebuild(&mut self, gfx: &Gfx) -> Result<(), String> {
        *self.renderer = Renderer2d::new(&gfx.device, gfx.mem_props, gfx.swapchain.format)?;
        self.ts.rebuild_atlases(&gfx.device, &gfx.mem_props)?;
        *self.atlas_set = self
            .renderer
            .register_texture(&gfx.device, &self.ts.texture)?;
        *self.icon_set = self
            .renderer
            .register_texture(&gfx.device, &self.ts.icon_texture)?;
        for s in self.extra.iter_mut().filter(|s| !s.gone) {
            s.make_picture(gfx, self.renderer)?;
            let extent = s.extent();
            if let Some(shown) = s.shown.as_mut() {
                shown.gpu = Some(gfx.open_window(shown.ptr, (extent.width, extent.height))?);
            }
        }
        // The window has the images load again from their files.
        Ok(())
    }
}

struct Frame {
    filter: Filter,
    clear: [f32; 4],
    face: Weight,
    view: View,
    window: Point,
    /// Physical pixels per logical one.
    scale: f32,
    /// Texture slots of this surface's layer targets start here.
    layer_base: u32,
    /// Texture slots of the further surfaces' pictures start here, after
    /// the images.
    picture_base: u32,
    /// How many further surfaces there are, and which this is, if one:
    /// a surface can't show itself.
    pictures: usize,
    me: Option<usize>,
    /// Whether the status line is drawn here: on the window.
    status: bool,
}

/// Where a pass draws.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Dst {
    /// The frame: the screen, or the scene target when post effects run.
    Root,
    Layer(usize),
}

/// One render pass of a frame: a list drawn into a target, after the
/// layers it samples are drawn.
struct Seg {
    dst: Dst,
    clear: bool,
    list: DrawList,
    reads: Vec<usize>,
    /// The further surfaces whose pictures it samples.
    pictures: Vec<usize>,
}

/// An offscreen layer's key: its nesting depth and resolution. Siblings at
/// one depth reuse a layer, since each is composited before the next draws.
type LayerKey = (usize, u32);

fn tint(color: u32, alpha: f32) -> Rgba {
    let [_, r, g, b] = color.to_be_bytes();
    Rgba::new(
        r as f32 / 255.0,
        g as f32 / 255.0,
        b as f32 / 255.0,
        alpha.clamp(0.0, 1.0),
    )
}

/// Builds a frame's passes from its draws.
struct Composer<'a, A> {
    stage: &'a Stage<A>,
    frame: &'a Frame,
    /// Each image's descriptor set: null until it can draw.
    sets: &'a [vk::DescriptorSet],
    segs: Vec<Seg>,
    /// Open groups: the group, its layer, and its bounds in window px.
    stack: Vec<(crate::Group, usize, Option<Rect>)>,
    /// The layers this frame needs, by key.
    layers: Vec<LayerKey>,
    camera: Option<crate::View2d>,
    /// The clip in window px, kept so each new pass starts with it.
    clip: Option<Rect>,
}

impl<'a, A> Composer<'a, A> {
    fn new(
        stage: &'a Stage<A>,
        frame: &'a Frame,
        sets: &'a [vk::DescriptorSet],
    ) -> Composer<'a, A> {
        Composer {
            stage,
            frame,
            sets,
            segs: vec![Seg {
                dst: Dst::Root,
                clear: true,
                list: DrawList::new(frame.scale),
                reads: Vec::new(),
                pictures: Vec::new(),
            }],
            stack: Vec::new(),
            layers: Vec::new(),
            camera: None,
            clip: None,
        }
    }

    fn cur(&mut self) -> &mut DrawList {
        &mut self.segs.last_mut().expect("a pass").list
    }

    /// App point to window point, through the camera if one is set.
    fn at(&self, x: f32, y: f32) -> Point {
        let (x, y) = self.camera.map_or((x, y), |c| c.apply(x, y));
        self.frame.view.to_window(x, y)
    }

    /// App length to window length.
    fn len(&self, l: f32) -> f32 {
        l * self.camera.map_or(1.0, |c| c.zoom) * self.frame.view.scale
    }

    fn slot(image: crate::Image) -> TexSlot {
        TexSlot::Tex(image.0 as u32)
    }

    fn style(&mut self, blend: crate::BlendMode, shade: Option<&crate::Shade>) {
        match shade {
            Some(sh) => {
                let tex2 = sh.texture.map(Self::slot);
                self.cur()
                    .set_style(blend, sh.material.0, Some(sh.params), tex2)
            }
            None => self.cur().set_style(blend, 0, None, None),
        }
    }

    fn begin(&mut self, g: crate::Group) {
        let res = g.resolution.clamp(0.05, 1.0);
        let key = (self.stack.len(), res.to_bits());
        let layer = match self.layers.iter().position(|k| *k == key) {
            Some(i) => i,
            None => {
                self.layers.push(key);
                self.layers.len() - 1
            }
        };
        let bounds = g.bounds.map(|[x, y, w, h]| {
            let at = self.at(x, y);
            Rect::from_xywh(at.x, at.y, self.len(w), self.len(h))
        });
        self.stack.push((g, layer, bounds));
        let mut list = DrawList::new(self.frame.scale * res);
        list.set_clip(self.clip);
        self.segs.push(Seg {
            dst: Dst::Layer(layer),
            clear: true,
            list,
            reads: Vec::new(),
            pictures: Vec::new(),
        });
    }

    fn end(&mut self) {
        let Some((g, layer, bounds)) = self.stack.pop() else {
            return;
        };
        let (dst, scale) = match self.stack.last() {
            Some((pg, pl, _)) => (
                Dst::Layer(*pl),
                self.frame.scale * pg.resolution.clamp(0.05, 1.0),
            ),
            None => (Dst::Root, self.frame.scale),
        };
        let mut list = DrawList::new(scale);
        list.set_clip(self.clip);
        self.segs.push(Seg {
            dst,
            clear: false,
            list,
            reads: vec![layer],
            pictures: Vec::new(),
        });
        let w = self.frame.window;
        let slot = TexSlot::Tex(self.frame.layer_base + layer as u32);
        self.style(g.blend, g.shade.as_ref());
        let r = bounds.unwrap_or(Rect::from_xywh(0.0, 0.0, w.x, w.y));
        let corners = [
            Point::new(r.min.x, r.min.y),
            Point::new(r.max.x, r.min.y),
            Point::new(r.max.x, r.max.y),
            Point::new(r.min.x, r.max.y),
        ];
        let uv = corners.map(|p| [p.x / w.x, p.y / w.y]);
        self.cur()
            .image_quad(corners, slot, uv, Rgba::new(1.0, 1.0, 1.0, g.alpha));
        self.cur().reset_style();
    }

    /// An image's size, if it can draw this frame.
    fn drawable(&self, image: Image) -> Option<(u32, u32)> {
        let set = self.sets.get(image.0)?;
        if *set == vk::DescriptorSet::null() {
            return None;
        }
        self.stage.images.dims(image)
    }

    /// A source rectangle's UVs, a hair inside so sampling at a sprite
    /// sheet frame's edge never picks up the neighbouring frame.
    fn uvs(&self, (iw, ih): (u32, u32), src: [f32; 4]) -> [f32; 4] {
        let inset = match self.frame.filter {
            Filter::Nearest => 0.01,
            Filter::Linear => 0.5,
        };
        let (iw, ih) = (iw as f32, ih as f32);
        [
            (src[0] + inset) / iw,
            (src[1] + inset) / ih,
            (src[0] + src[2] - inset) / iw,
            (src[1] + src[3] - inset) / ih,
        ]
    }

    fn draw(&mut self, ts: &mut TextSystem, draw: &Draw) {
        match draw {
            Draw::Image {
                image,
                src,
                x,
                y,
                flip,
                alpha,
            } => {
                let mut sprite = crate::Sprite::new(*image, *src, *x, *y);
                sprite.flip_x = *flip;
                sprite.alpha = *alpha;
                self.sprite(&sprite);
            }
            Draw::Sprite(sprite) => self.sprite(sprite),
            Draw::Mesh(mesh) => self.mesh(mesh),
            Draw::Outline { x, y, w, h, color } => {
                let at = self.at(*x, *y);
                let rect = Rect::from_xywh(at.x, at.y, self.len(*w), self.len(*h));
                self.cur().rect_stroke(rect, rgb(*color), 0.0, 1.0);
            }
            Draw::Rect {
                x,
                y,
                w,
                h,
                color,
                alpha,
                radius,
            } => {
                let at = self.at(*x, *y);
                let rect = Rect::from_xywh(at.x, at.y, self.len(*w), self.len(*h));
                let r = self.len(*radius);
                self.cur().rect(rect, tint(*color, *alpha), r);
            }
            Draw::Line {
                from,
                to,
                width,
                color,
                alpha,
            } => {
                let (a, b) = (self.at(from[0], from[1]), self.at(to[0], to[1]));
                let w = self.len(*width);
                self.cur().line(a, b, w, tint(*color, *alpha));
            }
            Draw::Shadow {
                x,
                y,
                w,
                h,
                blur,
                color,
                alpha,
            } => {
                let at = self.at(*x, *y);
                let rect = Rect::from_xywh(at.x, at.y, self.len(*w), self.len(*h));
                let b = self.len(*blur);
                self.cur().shadow(
                    rect,
                    tint(*color, *alpha),
                    0.0,
                    b,
                    Point::new(0.0, 0.0),
                    0.0,
                    false,
                );
            }
            Draw::Text {
                text,
                x,
                y,
                size,
                color,
            } => {
                let size = self.len(*size);
                let width = ts.measure_sized(text, self.frame.face, size).x;
                let centre = self.at(*x, *y);
                let baseline = Point::new(centre.x - width / 2.0, centre.y + size * 0.35);
                let face = self.frame.face;
                ts.draw_baseline_sized(self.cur(), baseline, text, rgb(*color), face, size);
            }
            Draw::Label(label) => self.label(ts, label),
            Draw::NinePatch {
                image,
                src,
                border,
                x,
                y,
                w,
                h,
                alpha,
            } => {
                let Some(img) = self.drawable(*image) else {
                    return;
                };
                let [l, t, r, b] = *border;
                // Source columns and rows, and where they land.
                let sx = [src[0], src[0] + l, src[0] + src[2] - r, src[0] + src[2]];
                let sy = [src[1], src[1] + t, src[1] + src[3] - b, src[1] + src[3]];
                let (l, r) = (l.min(w / 2.0), r.min(w / 2.0));
                let (t, b) = (t.min(h / 2.0), b.min(h / 2.0));
                let dx = [*x, x + l, x + w - r, x + w];
                let dy = [*y, y + t, y + h - b, y + h];
                let white = Rgba::new(1.0, 1.0, 1.0, *alpha);
                for row in 0..3 {
                    for col in 0..3 {
                        let cell = [
                            sx[col],
                            sy[row],
                            sx[col + 1] - sx[col],
                            sy[row + 1] - sy[row],
                        ];
                        if cell[2] <= 0.0 || cell[3] <= 0.0 {
                            continue;
                        }
                        let [u0, v0, u1, v1] = self.uvs(img, cell);
                        let corners = [
                            self.at(dx[col], dy[row]),
                            self.at(dx[col + 1], dy[row]),
                            self.at(dx[col + 1], dy[row + 1]),
                            self.at(dx[col], dy[row + 1]),
                        ];
                        let uv = [[u0, v0], [u1, v0], [u1, v1], [u0, v1]];
                        self.cur()
                            .image_quad(corners, Self::slot(*image), uv, white);
                    }
                }
            }
            Draw::Gradient {
                x,
                y,
                w,
                h,
                from,
                to,
                from_alpha,
                to_alpha,
                angle,
                radius,
            } => {
                let at = self.at(*x, *y);
                let rect = Rect::from_xywh(at.x, at.y, self.len(*w), self.len(*h));
                let dir = Point::new(angle.cos(), angle.sin());
                let (a, b) = (tint(*from, *from_alpha), tint(*to, *to_alpha));
                let r = self.len(*radius);
                self.cur().rect_gradient(rect, a, b, dir, r);
            }
            Draw::Icon {
                icon,
                x,
                y,
                w,
                h,
                color,
                alpha,
            } => {
                let at = self.at(*x, *y);
                let rect = Rect::from_xywh(at.x, at.y, self.len(*w), self.len(*h));
                ts.draw_icon(self.cur(), rect, app_icon(*icon), tint(*color, *alpha));
            }
            Draw::RoundRect(b) => {
                let at = self.at(b.x, b.y);
                let rect = Rect::from_xywh(at.x, at.y, self.len(b.w), self.len(b.h));
                let r = self.len(b.radius);
                let rounded = b.corners.0;
                if b.alpha > 0.0 {
                    let (top, bottom) = (tint(b.top, b.alpha), tint(b.bottom, b.alpha));
                    // Under an opaque outline the fill stops halfway into
                    // it, so the fill's soft edge is covered and doesn't
                    // show outside the outline at round corners.
                    let outlined = b.outline_width > 0.0 && b.outline_alpha >= 1.0;
                    let (fill, fr) = if outlined {
                        let i = self.len(b.outline_width) * 0.5;
                        let f = Rect::from_xywh(
                            rect.min.x + i,
                            rect.min.y + i,
                            (rect.width() - 2.0 * i).max(0.0),
                            (rect.height() - 2.0 * i).max(0.0),
                        );
                        (f, (r - i).max(0.0))
                    } else {
                        (rect, r)
                    };
                    self.cur().rect_corners(fill, top, bottom, fr, rounded);
                }
                if b.outline_width > 0.0 && b.outline_alpha > 0.0 {
                    let color = tint(b.outline, b.outline_alpha);
                    let w = self.len(b.outline_width);
                    self.cur().rect_stroke_corners(rect, color, r, w, rounded);
                }
            }
            Draw::Clip(clip) => {
                self.clip = clip.map(|[x, y, w, h]| {
                    let at = self.at(x, y);
                    Rect::from_xywh(at.x, at.y, self.len(w), self.len(h))
                });
                let clip = self.clip;
                self.cur().set_clip(clip);
            }
            Draw::View(view) => self.camera = *view,
            Draw::Begin(g) => self.begin(*g),
            Draw::End => self.end(),
            // The frame hands each surface only its own draws.
            Draw::Surface(_) => {}
            Draw::Picture {
                surface,
                x,
                y,
                w,
                h,
                alpha,
            } => {
                let Some(of) = (surface.0 as usize).checked_sub(1) else {
                    return;
                };
                if of >= self.frame.pictures || Some(of) == self.frame.me {
                    return;
                }
                // A surface the app removed has no picture to show.
                if !matches!(self.stage.surface_sizes.get(of), Some(Some(_))) {
                    return;
                }
                let at = self.at(*x, *y);
                let (w, h) = (self.len(*w), self.len(*h));
                let corners = [
                    Point::new(at.x, at.y),
                    Point::new(at.x + w, at.y),
                    Point::new(at.x + w, at.y + h),
                    Point::new(at.x, at.y + h),
                ];
                let uv = [[0.0, 0.0], [1.0, 0.0], [1.0, 1.0], [0.0, 1.0]];
                let slot = TexSlot::Tex(self.frame.picture_base + of as u32);
                let tint = Rgba::new(1.0, 1.0, 1.0, alpha.clamp(0.0, 1.0));
                let seg = self.segs.last_mut().expect("a pass");
                if !seg.pictures.contains(&of) {
                    seg.pictures.push(of);
                }
                seg.list.image_quad(corners, slot, uv, tint);
            }
        }
    }

    /// The draws move to another surface: what was open here ends, so
    /// coming back starts plain.
    fn leave(&mut self) {
        while !self.stack.is_empty() {
            self.end();
        }
        self.camera = None;
        self.clip = None;
        self.cur().set_clip(None);
    }

    fn sprite(&mut self, s: &crate::Sprite) {
        let Some(img) = self.drawable(s.image) else {
            return;
        };
        let [mut u0, mut v0, mut u1, mut v1] = self.uvs(img, s.src);
        if s.flip_x {
            std::mem::swap(&mut u0, &mut u1);
        }
        if s.flip_y {
            std::mem::swap(&mut v0, &mut v1);
        }
        let (sin, cos) = s.rotation.sin_cos();
        let local = [
            (0.0, 0.0),
            (s.src[2], 0.0),
            (s.src[2], s.src[3]),
            (0.0, s.src[3]),
        ];
        let corners = local.map(|(lx, ly)| {
            let px = (lx - s.origin[0]) * s.scale[0];
            let py = (ly - s.origin[1]) * s.scale[1];
            self.at(s.x + px * cos - py * sin, s.y + px * sin + py * cos)
        });
        let uv = [[u0, v0], [u1, v0], [u1, v1], [u0, v1]];
        let styled = s.blend != crate::BlendMode::Normal || s.shade.is_some();
        if styled {
            self.style(s.blend, s.shade.as_ref());
        }
        self.cur()
            .image_quad(corners, Self::slot(s.image), uv, tint(s.tint, s.alpha));
        if styled {
            self.cur().reset_style();
        }
    }

    fn mesh(&mut self, m: &crate::Mesh2d) {
        if m.image.is_some_and(|i| self.drawable(i).is_none()) {
            return;
        }
        let styled = m.blend != crate::BlendMode::Normal || m.shade.is_some();
        if styled {
            self.style(m.blend, m.shade.as_ref());
        }
        let slot = m.image.map(Self::slot);
        for tri in m.indices.chunks_exact(3) {
            let at = |k: usize| m.vertices.get(tri[k] as usize);
            let (Some(a), Some(b), Some(c)) = (at(0), at(1), at(2)) else {
                continue;
            };
            let v = [a, b, c];
            let corners = [0, 1, 2].map(|i| self.at(v[i].pos[0], v[i].pos[1]));
            let uv = [v[0].uv, v[1].uv, v[2].uv];
            let tints = [0, 1, 2].map(|i| {
                let [r, g, b, a] = v[i].color;
                Rgba::new(r, g, b, a)
            });
            match slot {
                Some(slot) => self.cur().image_tri(corners, slot, uv, tints),
                None => {
                    let [a, b, c] = corners;
                    self.cur().tri(a, b, c, tints);
                }
            }
        }
        if styled {
            self.cur().reset_style();
        }
    }

    /// A label, drawn from the layout [`Engine::measure`](crate::Engine::measure)
    /// gives, so it lands where the app measured it.
    fn label(&mut self, ts: &mut TextSystem, l: &crate::Label) {
        let layout = ts.shaper().borrow_mut().label(l, self.frame.face);
        let face = l.font.map_or(self.frame.face, |f| f.weight());
        let spacing = Spacing {
            tracking: l.tracking,
            stretch: l.stretch.max(0.01),
        };
        // App units to window ones.
        let k = self.len(1.0);
        let px = layout.size * k;
        let color = tint(l.color, l.alpha);
        // Characters shown so far, for the reveal.
        let mut shown = 0usize;
        let reveal = l.reveal.map(|r| r.max(0.0));
        for line in &layout.lines {
            let text = &l.text[line.start..line.end];
            let baseline = self.at(line.x, line.baseline);
            let chars = text.chars().count();
            match reveal {
                Some(r) if (shown + chars) as f32 > r => {
                    let whole = (r as usize).saturating_sub(shown).min(chars);
                    let cut = text
                        .char_indices()
                        .nth(whole)
                        .map_or(text.len(), |(b, _)| b);
                    let list = self.cur();
                    ts.draw_spaced_baseline(list, baseline, &text[..cut], color, face, px, spacing);
                    let frac = r - (shown + whole) as f32;
                    if let Some(ch) = text[cut..].chars().next().filter(|_| frac > 0.0) {
                        let cx = (layout.caret(line.start + cut)[0] - line.x) * k;
                        let mut c = color;
                        c.0[3] = (c.0[3] as f32 * frac.min(1.0)) as u8;
                        let next = &text[cut..cut + ch.len_utf8()];
                        let at = Point::new(baseline.x + cx, baseline.y);
                        ts.draw_spaced_baseline(self.cur(), at, next, c, face, px, spacing);
                    }
                    // Readings show with the text they read.
                    self.ruby(ts, l, &layout, line, line.start + cut, face, color);
                    break;
                }
                _ => {
                    ts.draw_spaced_baseline(self.cur(), baseline, text, color, face, px, spacing);
                    shown += chars;
                    self.ruby(ts, l, &layout, line, line.end, face, color);
                }
            }
        }
    }

    /// The readings over `line` up to byte `upto` of the label's text,
    /// centred over what they read.
    #[allow(clippy::too_many_arguments)]
    fn ruby(
        &mut self,
        ts: &mut TextSystem,
        l: &crate::Label,
        layout: &TextLayout,
        line: &TextLine,
        upto: usize,
        face: Weight,
        color: Rgba,
    ) {
        let small = layout.size * 0.5;
        for r in &l.ruby {
            if r.start < line.start || r.end > upto || r.start >= r.end {
                continue;
            }
            if !l.text.is_char_boundary(r.start) || !l.text.is_char_boundary(r.end) {
                continue;
            }
            let Some(&[x, _, w, _]) = layout.rects(r.start, r.end).first() else {
                continue;
            };
            let rw = ts.measure_sized(&r.text, face, small).x;
            let y = line.baseline - layout.metrics.ascent - small * 0.15;
            let at = self.at(x + w / 2.0 - rw / 2.0, y);
            let px = self.len(small);
            ts.draw_spaced_baseline(self.cur(), at, &r.text, color, face, px, Spacing::PLAIN);
        }
    }

    /// Close any group left open, cover the letterbox, and add the status
    /// line.
    fn finish(mut self, ts: &mut TextSystem) -> (Vec<Seg>, Vec<LayerKey>) {
        while !self.stack.is_empty() {
            self.end();
        }
        self.camera = None;
        self.clip = None;
        let frame = self.frame;
        let view = &frame.view;
        let list = self.cur();
        list.reset_style();
        list.set_clip(None);
        // Cover what spills into the letterbox: art wider than the screen,
        // or drawn near its edge.
        let [r, g, b, a] = frame.clear;
        let clear = Rgba::new(r, g, b, a);
        let window = frame.window;
        list.solid(Rect::from_xywh(0.0, 0.0, view.x, window.y), clear);
        list.solid(
            Rect::from_xywh(window.x - view.x, 0.0, view.x, window.y),
            clear,
        );
        list.solid(Rect::from_xywh(0.0, 0.0, window.x, view.y), clear);
        list.solid(
            Rect::from_xywh(0.0, window.y - view.y, window.x, view.y),
            clear,
        );

        if let Some(status) = self.stage.status.as_ref().filter(|_| frame.status) {
            let size = 14.0;
            let width = ts.measure_sized(&status.text, Weight::Bold, size).x;
            let list = self.cur();
            list.solid(
                Rect::from_xywh(8.0, 8.0, width + 16.0, size + 12.0),
                Rgba::new(0.0, 0.0, 0.0, 0.75),
            );
            let color = if status.error {
                Rgba::new(1.0, 0.45, 0.4, 1.0)
            } else {
                Rgba::new(0.75, 1.0, 0.8, 1.0)
            };
            ts.draw_baseline_sized(
                list,
                Point::new(16.0, 14.0 + size * 0.8),
                &status.text,
                color,
                Weight::Bold,
                size,
            );
        }
        (self.segs, self.layers)
    }
}

/// The draws of a frame that are for one surface, in order: each frame
/// starts on the window, and a [`Draw::Surface`] moves what follows. `None`
/// marks the draws moving away, where whatever was open ends.
fn routed(draws: &[Draw], id: SurfaceId) -> Vec<Option<&Draw>> {
    let mut on = SurfaceId::MAIN;
    let mut out = Vec::new();
    for draw in draws {
        match draw {
            Draw::Surface(to) => {
                if on == id && *to != id {
                    out.push(None);
                }
                on = *to;
            }
            draw if on == id => out.push(Some(draw)),
            _ => {}
        }
    }
    out
}

/// One surface's part of a frame: its passes, and which of the frame's
/// scenes are on it.
struct Plan {
    segs: Vec<Seg>,
    post_lists: Vec<DrawList>,
    scenes: std::ops::Range<usize>,
    clear: [f32; 4],
}

/// What a surface's passes draw into and sample.
struct Out<'a> {
    layers: &'a [Layer],
    post: &'a [Layer],
    picture: Option<&'a Layer>,
    depth: Option<&'a Target>,
    read: Option<&'a mut Readback>,
}

/// A picture of the window copied on the frame it shows, to save once the
/// GPU hands it back.
struct WindowShot {
    path: PathBuf,
    handle: ReadbackHandle,
    size: (u32, u32),
    format: vk::Format,
}

/// A further surface for a window to draw each frame, offscreen: a second
/// screen, a view sent elsewhere, or a picture shown inside the window.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct SurfaceDesc {
    /// Its size in pixels.
    pub pixels: (u32, u32),
    /// How the app's pixels cover it.
    pub fit: Fit,
    /// The app's resolution on it, for [`Fit::Letterbox`]: scaled to fit.
    /// [`Fit::Window`] ignores it, and an app pixel is one of its pixels.
    pub size: (f32, f32),
    /// Behind what's drawn, and over the letterbox.
    pub clear: [f32; 4],
}

/// A surface's pixels as they were on a frame a little before this one:
/// rows from the top, four bytes a pixel, red first.
pub struct SurfacePixels<'a> {
    pub width: u32,
    pub height: u32,
    /// The frame they show, counted as [`Window::frames`] counts.
    pub frame: u64,
    pub rgba: &'a [u8],
}

/// Where frames go.
enum Backend {
    Wayland {
        // Declared first so it drops before the connection it reads from.
        queue: EventQueue<Platform>,
        _conn: Connection,
        platform: Box<Platform>,
    },
    /// Offscreen, for tests and automation: no display needed.
    Headless { target: Target },
}

/// The app's window. Open it, then each frame: [`Window::poll`], tick
/// and draw the frame, and [`Window::present`].
pub struct Window {
    backend: Backend,
    gfx: Gfx,
    renderer: Renderer2d,
    /// Made on the first frame with 3D draws, with its depth target.
    r3d: Option<Renderer3d>,
    /// The window's own surface, and those added to it, by id less one.
    main: Surface,
    extra: Vec<Surface>,
    ts: TextSystem,
    atlas_set: vk::DescriptorSet,
    /// The atlas of icons and colour glyphs, such as emoji.
    icon_set: vk::DescriptorSet,
    textures: Textures,
    /// App icons given to the text system so far.
    icons: usize,
    face: Weight,
    app_id: &'static str,
    filter: Filter,
    quit: &'static [Key],
    script: Option<Script>,
    /// The frame the script started on: its frame 0.
    script_start: u64,
    /// A picture asked for this frame, saved once it's drawn.
    shots: std::collections::VecDeque<(PathBuf, SurfaceId)>,
    /// Pictures of the window on their way back from the GPU, oldest first.
    window_shots: VecDeque<WindowShot>,
    /// Whether every frame of the window goes to a target of its own.
    own_frame: bool,
    /// The last frame drawn into the window's own target.
    own_frame_used: u64,
    frames: u64,
    /// Gamepads, for a real window; a headless run's come from its script.
    pads: Option<crate::gamepad::Pads>,
    /// System fonts for scripts the built-in faces lack (CJK, emoji), read
    /// on a thread of their own because they're large.
    fonts: Option<crate::text::FallbackLoad>,
    pad_events: Vec<crate::input::PadEvent>,
    /// Each slot's motion sensors as last asked of the pad.
    motion_on: [bool; MAX_PADS],
    /// Keep polling while the window is hidden, rather than waiting for it
    /// to show again: for a game that must keep time with a network.
    pub run_hidden: bool,
}

impl Window {
    /// Open the window and its renderer.
    pub fn open<A>(config: &Config<A>, stage: &Stage<A>) -> Result<Window, String> {
        Window::wayland(config, stage)
    }

    /// Open the window the flags ask for: offscreen with `--headless`, and
    /// playing the script `--script` names.
    pub fn with_options<A>(
        config: &Config<A>,
        stage: &Stage<A>,
        opts: &crate::args::Options,
    ) -> Result<Window, String> {
        let mut window = match opts.headless {
            Some(size) => Window::headless(config, stage, size.unwrap_or(config.window))?,
            None => Window::open(config, stage)?,
        };
        if opts.pads == crate::args::PadSource::Devices {
            window.read_device_pads();
        }
        if let Some(path) = &opts.script {
            let text =
                std::fs::read_to_string(path).map_err(|e| format!("{}: {e}", path.display()))?;
            window.play(Script::parse(&text)?);
        }
        Ok(window)
    }

    /// Read gamepads from the devices even where the compositor offers them,
    /// as other desktops do. Call it before the first poll.
    pub fn read_device_pads(&mut self) {
        let Backend::Wayland { platform, .. } = &mut self.backend else {
            return;
        };
        if platform.has_compositor_pads() {
            platform.release_compositor_pads();
            crate::log_i!("Input", "gamepads from the devices, as asked");
        }
        if self.pads.is_none() {
            self.pads = Some(crate::gamepad::Pads::open());
        }
    }

    /// Play a script's input and screenshots from the next frame on. A
    /// headless window ends the run when the script does.
    pub fn play(&mut self, script: Script) {
        self.script = Some(script);
        self.script_start = self.frames;
    }

    /// An offscreen window of `size` pixels, with time made virtual: each
    /// frame presented moves it on by a 60th of a second.
    pub fn headless<A>(
        config: &Config<A>,
        stage: &Stage<A>,
        size: (u32, u32),
    ) -> Result<Window, String> {
        clock::start_virtual();
        let gfx = Gfx::headless(config.app_id).map_err(|e| format!("Vulkan init failed: {e}"))?;
        let extent = vk::Extent2D {
            width: size.0.max(1),
            height: size.1.max(1),
        };
        let target = gfx.create_target(extent, gfx.format())?;
        let mut window =
            Window::finish(Backend::Headless { target }, gfx, config, stage, 1.0, size)?;
        // A scripted run's pictures must not depend on how fast fonts load.
        window.take_fonts(true);
        Ok(window)
    }

    /// Fold in fallback fonts that have loaded, or with `wait`, all of
    /// them.
    fn take_fonts(&mut self, wait: bool) {
        let Some(load) = &self.fonts else {
            return;
        };
        let mut open = 2;
        loop {
            let font = if wait {
                load.rx.recv().ok()
            } else {
                load.rx.try_recv().ok()
            };
            match font {
                Some(f) => self.ts.add_fallback(f),
                None => break,
            }
        }
        if wait
            || matches!(
                load.rx.try_recv(),
                Err(std::sync::mpsc::TryRecvError::Disconnected)
            )
        {
            open -= 1;
        }
        loop {
            let emoji = if wait {
                load.emoji_rx.recv().ok()
            } else {
                load.emoji_rx.try_recv().ok()
            };
            match emoji {
                Some(bytes) => self.ts.add_emoji(bytes),
                None => break,
            }
        }
        if wait
            || matches!(
                load.emoji_rx.try_recv(),
                Err(std::sync::mpsc::TryRecvError::Disconnected)
            )
        {
            open -= 1;
        }
        if open == 0 {
            self.fonts = None;
        }
    }

    fn wayland<A>(config: &Config<A>, stage: &Stage<A>) -> Result<Window, String> {
        let wayland::Init {
            conn,
            queue,
            platform,
        } = wayland::init(config.title, config.app_id, config.window)
            .map_err(|e| format!("Wayland init failed: {e}"))?;
        let surface_ptr = platform.surface.id().as_ptr() as *mut std::ffi::c_void;
        let gfx = Gfx::new_on(
            config.app_id,
            &conn,
            surface_ptr,
            platform.physical_extent(),
            platform.main_device(),
        )
        .map_err(|e| format!("Vulkan init failed: {e}"))?;
        let scale = platform.scale() as f32;
        let backend = Backend::Wayland {
            queue,
            _conn: conn,
            platform: Box::new(platform),
        };
        let compositor_pads = platform_has_pads(&backend);
        let mut window = Window::finish(backend, gfx, config, stage, scale, config.window)?;
        // The compositor's pads, when it offers them, are the devices
        // themselves; reading the devices too would find its virtual copies.
        if compositor_pads {
            crate::log_i!("Input", "gamepads from the compositor");
        } else {
            window.pads = Some(crate::gamepad::Pads::open());
        }
        Ok(window)
    }

    fn finish<A>(
        backend: Backend,
        gfx: Gfx,
        config: &Config<A>,
        stage: &Stage<A>,
        scale: f32,
        (w, h): (u32, u32),
    ) -> Result<Window, String> {
        let renderer = Renderer2d::new(&gfx.device, gfx.mem_props, gfx.format())?;
        let shaper = stage.shaper.clone();
        let ts = TextSystem::with_shaper(&gfx.device, &gfx.mem_props, scale, shaper)?;
        let atlas_set = renderer.register_texture(&gfx.device, &ts.texture)?;
        let icon_set = renderer.register_texture(&gfx.device, &ts.icon_texture)?;
        let face = stage.face;
        let game_size = match config.fit {
            Fit::Letterbox => (config.width, config.height),
            Fit::Window => (w as f32, h as f32),
        };
        let size = Point::new(w as f32, h as f32);
        Ok(Window {
            backend,
            gfx,
            renderer,
            r3d: None,
            main: Surface::new(config.fit, game_size, config.clear, size, scale),
            extra: Vec::new(),
            ts,
            atlas_set,
            icon_set,
            textures: Textures::default(),
            icons: 0,
            face,
            app_id: config.app_id,
            filter: config.filter,
            quit: config.quit,
            script: None,
            script_start: 0,
            shots: Default::default(),
            window_shots: VecDeque::new(),
            own_frame: false,
            own_frame_used: 0,
            frames: 0,
            pads: None,
            fonts: Some(crate::text::spawn_fallback_loader()),
            pad_events: Vec::new(),
            motion_on: [false; MAX_PADS],
            run_hidden: false,
        })
    }

    /// Change how the app's pixels cover the window, at once: `size` is
    /// the app's resolution for [`Fit::Letterbox`], and [`Fit::Window`]
    /// ignores it. A game and its editor share a window this way, the game
    /// letterboxed and the editor over the whole window.
    pub fn set_fit<A: Copy + Eq + Hash>(
        &mut self,
        fit: Fit,
        size: (f32, f32),
        stage: &mut Stage<A>,
    ) {
        if fit == self.main.fit && (fit == Fit::Window || size == self.main.game_size) {
            return;
        }
        self.main.fit = fit;
        if fit == Fit::Letterbox {
            self.main.game_size = size;
        }
        let display = self.platform().map_or(1.0, |p| p.scale() as f32);
        self.main.view = refit(
            self.main.fit,
            &mut self.main.game_size,
            self.main.size,
            display,
            stage,
        );
    }

    /// Frames presented so far.
    pub fn frames(&self) -> u64 {
        self.frames
    }

    /// Add a surface drawn offscreen each frame, beside the window. Draws
    /// reach it after [`Engine::surface`](crate::Engine::surface) names it,
    /// and the window can show it with [`Draw::Picture`].
    pub fn add_surface<A>(
        &mut self,
        desc: SurfaceDesc,
        stage: &mut Stage<A>,
    ) -> Result<SurfaceId, String> {
        let (w, h) = (desc.pixels.0.max(1) as f32, desc.pixels.1.max(1) as f32);
        let game_size = match desc.fit {
            Fit::Letterbox => (desc.size.0.max(1.0), desc.size.1.max(1.0)),
            Fit::Window => (w, h),
        };
        // Its pixels are its own, whatever the display's scale.
        let mut surface = Surface::new(desc.fit, game_size, desc.clear, Point::new(w, h), 1.0);
        surface.make_picture(&self.gfx, &self.renderer)?;
        self.extra.push(surface);
        stage.surface_sizes.push(Some(game_size));
        Ok(SurfaceId(self.extra.len() as u32))
    }

    /// Add a surface that is a window of its own, such as a second screen:
    /// `desc`'s size is the window's in logical pixels, which the desktop
    /// may then change. It shares the main window's keyboard, pointer and
    /// pads; a pointer says which surface it is on. Offscreen, where there
    /// are no windows, it is a surface like any other.
    pub fn add_window<A>(
        &mut self,
        title: &str,
        desc: SurfaceDesc,
        stage: &mut Stage<A>,
    ) -> Result<SurfaceId, String> {
        let Backend::Wayland { platform, .. } = &mut self.backend else {
            return self.add_surface(desc, stage);
        };
        let index = platform.open_extra(title, desc.pixels);
        // The compositor answers with the size it gives the window.
        while !self
            .platform()
            .and_then(|p| p.extra(index))
            .is_some_and(|e| e.configured)
        {
            if !self.pump(Duration::from_millis(100)) {
                return Err("the display went away".into());
            }
        }
        let Backend::Wayland { platform, .. } = &mut self.backend else {
            unreachable!("a window's backend doesn't change");
        };
        let extra = platform.extra_mut(index).expect("just opened");
        extra.take_changed();
        let (w, h) = extra.logical_size;
        let scale = extra.scale() as f32;
        let ptr = extra.surface.id().as_ptr() as *mut std::ffi::c_void;
        let size = Point::new(w as f32, h as f32);
        let game_size = match desc.fit {
            Fit::Letterbox => (desc.size.0.max(1.0), desc.size.1.max(1.0)),
            Fit::Window => (size.x, size.y),
        };
        let mut surface = Surface::new(desc.fit, game_size, desc.clear, size, scale);
        surface.make_picture(&self.gfx, &self.renderer)?;
        let extent = surface.extent();
        let gpu = self.gfx.open_window(ptr, (extent.width, extent.height))?;
        if !gpu.swapchain.copy_into {
            crate::log_w!("Render", "this display can't show a further window");
        }
        surface.shown = Some(Shown {
            index,
            gpu: Some(gpu),
            frames: 0,
            ptr,
        });
        self.extra.push(surface);
        stage.surface_sizes.push(Some(game_size));
        Ok(SurfaceId(self.extra.len() as u32))
    }

    /// Draw the window's frame into a target of its own and copy that to
    /// the screen, when `on`, in place of drawing straight to the screen.
    /// Off by default, since the copy costs a little every frame.
    ///
    /// A picture of the window is always taken from such a target, so
    /// with this off the one frame that takes a picture is drawn this way.
    /// A display that cannot take copies keeps drawing straight to the
    /// screen whatever is asked.
    pub fn set_own_frame(&mut self, on: bool) {
        self.own_frame = on;
    }

    /// Keep the window's own target as this frame needs it: made at the
    /// window's size when `want`, and let go once no frame or picture in
    /// flight can still be using it.
    fn fit_own_frame(&mut self, want: bool, extent: vk::Extent2D) -> Result<(), String> {
        let stale = |l: &Layer| l.target.extent != extent;
        if want {
            if let Some(old) = self.main.picture.take_if(|l| stale(l)) {
                unsafe { self.gfx.device.device_wait_idle() }.map_err(|e| e.to_string())?;
                old.destroy(&self.gfx.device, &self.renderer);
            }
            if self.main.picture.is_none() {
                let made = Layer::new(&self.gfx, &self.renderer, PICTURE, extent)?;
                self.main.picture = Some(made);
            }
            self.own_frame_used = self.frames;
            return Ok(());
        }
        let idle =
            self.window_shots.is_empty() && self.frames >= self.own_frame_used + RETIRE_FRAMES;
        if let Some(old) = self.main.picture.take_if(|_| idle) {
            old.destroy(&self.gfx.device, &self.renderer);
        }
        Ok(())
    }

    /// Save the pictures of the window the GPU has handed back, in order.
    fn save_window_shots(&mut self) -> Result<(), String> {
        while let Some(shot) = self.window_shots.pop_front() {
            match self.gfx.poll_readback(&shot.handle) {
                crate::gpu::Readback::Pending => {
                    self.window_shots.push_front(shot);
                    break;
                }
                crate::gpu::Readback::Done(bytes) => {
                    save_pixels(&shot.path, shot.format, shot.size, &bytes)?;
                }
                crate::gpu::Readback::Failed(e) => {
                    crate::log_w!("Render", "{}: {e}", shot.path.display());
                }
            }
        }
        Ok(())
    }

    /// Remove a further surface for good, with its targets and any window
    /// of its own. Draws sent to it afterwards do nothing, and its id is
    /// not given to another. The window itself cannot be removed.
    ///
    /// It waits for the GPU, as a resize does, so it is for a change of
    /// scene and not for every frame.
    pub fn remove_surface<A>(&mut self, surface: SurfaceId, stage: &mut Stage<A>) {
        let Some(i) = (surface.0 as usize).checked_sub(1) else {
            return;
        };
        let Some(s) = self.extra.get_mut(i).filter(|s| !s.gone) else {
            return;
        };
        unsafe { self.gfx.device.device_wait_idle().ok() };
        // A window the user already closed was taken off the screen then.
        let open = s.shown.as_ref().filter(|shown| shown.gpu.is_some());
        let index = open.map(|shown| shown.index);
        for layer in s.layers.drain(..).chain(s.post.drain(..)) {
            layer.destroy(&self.gfx.device, &self.renderer);
        }
        if let Some(picture) = s.picture.take() {
            picture.destroy(&self.gfx.device, &self.renderer);
        }
        s.release(&self.gfx);
        s.read = None;
        s.shown = None;
        s.gone = true;
        if let (Some(index), Backend::Wayland { platform, .. }) = (index, &mut self.backend) {
            if let Some(extra) = platform.extra_mut(index) {
                extra.destroy();
            }
        }
        if let Some(size) = stage.surface_sizes.get_mut(i) {
            *size = None;
        }
        if let Some(post) = stage.surface_post.get_mut(i) {
            post.clear();
        }
    }

    /// Whether a surface is still there to be seen: false once the user
    /// closes a further window, or the app removes the surface. A closed
    /// window's surface can still be drawn to, shown as a picture and
    /// read back.
    pub fn surface_open(&self, surface: SurfaceId) -> bool {
        match (surface.0 as usize).checked_sub(1) {
            None => true,
            Some(i) => self.extra.get(i).is_some_and(|s| match &s.shown {
                _ if s.gone => false,
                Some(shown) => shown.gpu.is_some(),
                None => true,
            }),
        }
    }

    /// Keep each further window's surface matching the window: its size
    /// and scale as the desktop changes them, and gone once it is closed.
    fn follow_windows<A>(&mut self, stage: &mut Stage<A>) -> Result<(), String> {
        let Backend::Wayland { platform, .. } = &mut self.backend else {
            return Ok(());
        };
        for (i, surface) in self.extra.iter_mut().enumerate() {
            let index = surface.shown.as_ref().map(|s| s.index);
            let Some(extra) = index.and_then(|i| platform.extra_mut(i)) else {
                continue;
            };
            // Its place to present, set aside while the surface changes.
            let gpu = surface.shown.as_mut().and_then(|s| s.gpu.take());
            let Some(mut gpu) = gpu else {
                continue;
            };
            if extra.closed {
                self.gfx.close_window(gpu);
                extra.destroy();
                continue;
            }
            let changed = extra.take_changed();
            let mut fit = Ok(());
            if changed || gpu.stale {
                let (w, h) = extra.logical_size;
                let size = Point::new(w as f32, h as f32);
                unsafe { self.gfx.device.device_wait_idle().ok() };
                if changed {
                    let scale = extra.scale() as f32;
                    fit = surface.resize(size, scale, &self.gfx, &self.renderer);
                    if let Some(s) = stage.surface_sizes.get_mut(i) {
                        *s = Some(surface.game_size);
                    }
                }
                let e = surface.extent();
                let sized = self
                    .gfx
                    .recreate_swapchain_in(&mut gpu, (e.width, e.height));
                fit = fit.and(sized);
            }
            if let Some(shown) = surface.shown.as_mut() {
                shown.gpu = Some(gpu);
            }
            fit?;
        }
        Ok(())
    }

    /// Start or stop reading a further surface's pixels back, for sending
    /// them elsewhere. Off until asked, since each frame then copies them.
    pub fn read_surface(&mut self, surface: SurfaceId, on: bool) {
        let Some(s) = self.further(surface) else {
            return;
        };
        if on && s.read.is_none() {
            s.read = Some(Readback::default());
        } else if !on {
            if let Some(read) = s.read.take() {
                // What is still on its way is given up with its handles.
                drop(read);
            }
        }
    }

    /// The newest pixels read back from a surface, once
    /// [`read_surface`](Self::read_surface) is on and a frame or two have
    /// been presented. They trail the frame being drawn, because waiting
    /// for the GPU to finish this one would stall it.
    pub fn pixels(&self, surface: SurfaceId) -> Option<SurfacePixels<'_>> {
        let i = (surface.0 as usize).checked_sub(1)?;
        let s = self.extra.get(i)?;
        let (copied, rgba) = s.read.as_ref()?.latest.as_ref()?;
        Some(SurfacePixels {
            width: copied.size.0,
            height: copied.size.1,
            frame: copied.frame,
            rgba,
        })
    }

    fn further(&mut self, surface: SurfaceId) -> Option<&mut Surface> {
        let i = (surface.0 as usize).checked_sub(1)?;
        self.extra.get_mut(i)
    }

    /// Read the window's events into `stage`: keys, the pointer, pads,
    /// resizes, and any script's steps. False when the app should end: the
    /// window closed, the app called quit, a quit key went down, the script
    /// ended a headless run, or the display went away.
    ///
    /// While the window is hidden it waits for it to show again, unless
    /// [`run_hidden`](Self::run_hidden) is set.
    pub fn poll<A: Copy + Eq + Hash>(&mut self, stage: &mut Stage<A>) -> bool {
        if matches!(self.backend, Backend::Wayland { .. }) && !self.poll_wayland(stage) {
            return false;
        }
        let display = self.platform().map_or(1.0, |p| p.scale() as f32);
        self.main.view = refit(
            self.main.fit,
            &mut self.main.game_size,
            self.main.size,
            display,
            stage,
        );

        let headless = matches!(self.backend, Backend::Headless { .. });
        // Offscreen, the app's own last copy is the clipboard.
        if headless {
            stage.copy_request = None;
            if std::mem::take(&mut stage.paste_request) {
                let text = stage.clipboard.clone();
                stage.devices.apply(&InputEvent::Paste(text));
            }
        }
        if let Some(script) = &mut self.script {
            for (_, step) in script.due(self.frames - self.script_start) {
                match step {
                    Step::Input(ev) => {
                        stage.devices.apply(ev);
                        // Scripted readings repeat exactly: a steady turn
                        // would look like a pad at rest with an error.
                        if let InputEvent::Pad(PadEvent::Connected { slot, .. }) = ev {
                            if let Some(pad) = stage.devices.pads.get_mut(*slot) {
                                pad.correct_gyro = false;
                            }
                        }
                    }
                    Step::Shot(path, of) => self.shots.push_back((path.clone(), *of)),
                    Step::Quit => stage.quit = true,
                }
            }
            // A headless run has no one to close it.
            if headless && script.finished() && self.shots.is_empty() {
                stage.quit = true;
            }
        }

        if let Some(pads) = &mut self.pads {
            pads.poll(&mut self.pad_events);
        }
        if let Backend::Wayland { platform, .. } = &mut self.backend {
            platform.take_pad_events(&mut self.pad_events);
            if let Some(on) = stage.fullscreen_request.take() {
                if on {
                    platform.set_fullscreen(None);
                } else {
                    platform.unset_fullscreen();
                }
            }
            platform.lock_pointer(stage.pointer_lock);
            platform.keep_awake(stage.keep_awake);
            if let Some(text) = stage.copy_request.take() {
                platform.copy(text);
            }
            if std::mem::take(&mut stage.paste_request) {
                platform.paste();
            }
            platform.set_cursor_hidden(!stage.cursor_shown || platform.pointer_locked());
            platform.set_cursor(stage.cursor);
            stage.fullscreen = platform.fullscreen;
        }
        // What moves by an amount arrives in the window's pixels.
        let scale = self.main.view.scale;
        for mut ev in self.pad_events.drain(..) {
            // A pad new to its slot starts with its sensors off.
            if let PadEvent::Connected { slot, .. } | PadEvent::Disconnected { slot } = ev {
                if let Some(m) = self.motion_on.get_mut(slot) {
                    *m = false;
                }
            }
            if let PadEvent::Cursor { dx, dy, .. } = &mut ev {
                (*dx, *dy) = (*dx / scale, *dy / scale);
            }
            stage.devices.apply(&InputEvent::Pad(ev));
        }
        if let Backend::Wayland { platform, .. } = &mut self.backend {
            for (n, mut change) in platform.take_mice() {
                if let PointerChange::Motion { dx, dy } = &mut change {
                    (*dx, *dy) = (*dx / scale, *dy / scale);
                }
                let origin = Origin::Mouse(n);
                stage.devices.apply(&InputEvent::Pointer { origin, change });
            }
        }
        for (slot, strong, weak, seconds) in stage.rumbles.drain(..) {
            if let Some(pads) = &mut self.pads {
                pads.rumble(slot, strong, weak, seconds);
            }
            if let Backend::Wayland { platform, .. } = &mut self.backend {
                platform.pad_rumble(slot, strong, weak, seconds);
            }
        }
        // Motion as the app wants it, for each pad that has it.
        for slot in 0..MAX_PADS {
            let want = stage.motion[slot] && stage.devices.pads[slot].motion;
            if want == self.motion_on[slot] {
                continue;
            }
            self.motion_on[slot] = want;
            if let Some(pads) = &mut self.pads {
                pads.set_motion(slot, want);
            }
            if let Backend::Wayland { platform, .. } = &mut self.backend {
                platform.pad_motion(slot, want);
            }
        }
        // Pad cursors likewise; the platform asks only when it changes.
        if let Backend::Wayland { platform, .. } = &mut self.backend {
            for (slot, on) in stage.pad_cursors.iter().enumerate() {
                platform.pad_cursors(slot, *on);
            }
        }

        self.take_fonts(false);
        stage.images.collect(false);
        let synced = self.textures.sync(
            &mut stage.images,
            self.filter,
            &self.gfx,
            &self.renderer,
            self.frames,
        );
        if let Err(e) = synced {
            crate::log_e!("Render", "image upload failed: {e}");
        }
        if stage
            .status
            .as_ref()
            .and_then(|s| s.until)
            .is_some_and(|t| clock::now() >= t)
        {
            stage.status = None;
        }
        !stage.quit
    }

    fn poll_wayland<A: Copy + Eq + Hash>(&mut self, stage: &mut Stage<A>) -> bool {
        if !self.pump(Duration::ZERO) {
            return false;
        }
        if !self.run_hidden && self.platform().is_some_and(|p| p.suspended) {
            stage.devices.release_keys();
            if let Some(audio) = &mut stage.audio {
                audio.pause();
            }
            let hidden = Instant::now();
            while self.platform().is_some_and(|p| p.suspended) {
                if !self.pump(Duration::from_millis(250)) {
                    return false;
                }
            }
            clock::add_hidden(hidden.elapsed());
            if let Some(audio) = &mut stage.audio {
                audio.resume();
            }
        }
        if let Err(e) = self.follow_windows(stage) {
            crate::log_e!("Render", "a further window failed: {e}");
            return false;
        }
        let Backend::Wayland { platform, .. } = &mut self.backend else {
            return true;
        };

        let mut state = GpuState {
            renderer: &mut self.renderer,
            r3d: &mut self.r3d,
            main: &mut self.main,
            extra: &mut self.extra,
            ts: &mut self.ts,
            atlas_set: &mut self.atlas_set,
            icon_set: &mut self.icon_set,
            textures: &mut self.textures,
        };
        match self.gfx.settle(self.app_id, platform, &mut state) {
            Ok(settled) => {
                if settled.scale_changed {
                    self.ts.set_scale(platform.scale() as f32);
                }
                // The textures went with the old GPU.
                if settled.moved {
                    stage.images.reload();
                }
            }
            Err(e) => {
                crate::log_e!("Render", "GPU context update failed: {e}");
                return false;
            }
        }

        let (lw, lh) = platform.logical_size;
        self.main.size = Point::new(lw.max(1) as f32, lh.max(1) as f32);
        // Before the pointer maps into the app's pixels.
        let display = platform.scale() as f32;
        self.main.view = refit(
            self.main.fit,
            &mut self.main.game_size,
            self.main.size,
            display,
            stage,
        );

        for ev in platform.take_key_events() {
            let key = Key::from_evdev(ev.code);
            if key.is_some_and(|k| self.quit.contains(&k)) {
                stage.quit = true;
            }
            if let Some(key) = key {
                stage.devices.apply(&InputEvent::Key { key, down: true });
            }
            if !ev.utf8.is_empty() && !ev.ctrl {
                stage.devices.apply(&InputEvent::Text(ev.utf8));
            }
        }
        for ev in platform.key_releases.drain(..) {
            if let Some(key) = Key::from_evdev(ev.code) {
                stage.devices.apply(&InputEvent::Key { key, down: false });
            }
        }
        // A pointer or finger is in the pixels of the window it is on: the
        // main one, or a further surface's own.
        let (main, extra) = (&self.main, &self.extra);
        let window_view = |window: Option<usize>| {
            let of = |s: &Surface| s.shown.as_ref().map(|shown| shown.index);
            match window.and_then(|w| extra.iter().position(|s| of(s) == Some(w))) {
                Some(i) => (extra[i].view, SurfaceId(i as u32 + 1)),
                None => (main.view, SurfaceId::MAIN),
            }
        };
        let pointer = platform.pointer_state;
        let (pointer_view, on) = window_view(platform.pointer_window());
        let (x, y) = pointer_view.to_game(pointer.x as f32, pointer.y as f32);
        let mouse = *stage.devices.pointers.mouse();
        if (x, y, on) != (mouse.x, mouse.y, mouse.surface) {
            stage.devices.pointers.put_on(Origin::MOUSE, on);
            let moved = PointerChange::Move { x, y };
            stage.devices.apply(&InputEvent::mouse(moved));
        }
        // After the move, which alone would say it is over the window.
        if pointer.over != stage.devices.pointers.mouse().over {
            let over = PointerChange::Over(pointer.over);
            stage.devices.apply(&InputEvent::mouse(over));
        }
        if let Some(text) = platform.take_pasted() {
            stage.devices.apply(&InputEvent::Paste(text));
        }
        // Held still, the pointer doesn't move; its motion comes this way.
        if platform.pointer_locked() && (pointer.rel_dx, pointer.rel_dy) != (0.0, 0.0) {
            let s = pointer_view.scale;
            stage
                .devices
                .apply(&InputEvent::mouse(PointerChange::Motion {
                    dx: pointer.rel_dx as f32 / s,
                    dy: pointer.rel_dy as f32 / s,
                }));
        }
        for change in mouse_changes(&pointer, |b| mouse.down(b)) {
            stage.devices.apply(&InputEvent::mouse(change));
        }
        if pointer.scroll_finger && (pointer.scroll_dx, pointer.scroll_dy) != (0.0, 0.0) {
            let s = pointer_view.scale;
            stage
                .devices
                .apply(&InputEvent::mouse(PointerChange::Swipe {
                    dx: pointer.scroll_dx as f32 / s,
                    dy: pointer.scroll_dy as f32 / s,
                }));
        }
        if pointer.pinch > 0.0 {
            stage
                .devices
                .apply(&InputEvent::mouse(PointerChange::Pinch {
                    scale: pointer.pinch as f32,
                }));
        }
        for (finger, window, change) in platform.take_touches() {
            let (view, on) = window_view(window);
            if matches!(change, TouchChange::Down { .. }) {
                stage.devices.pointers.put_on(Origin::Touch(finger), on);
            }
            for change in touch_changes(change, |x, y| view.to_game(x, y)) {
                stage.devices.apply(&InputEvent::touch(finger, change));
            }
        }
        platform.end_input_frame();
        true
    }

    fn platform(&self) -> Option<&Platform> {
        match &self.backend {
            Backend::Wayland { platform, .. } => Some(&**platform),
            Backend::Headless { .. } => None,
        }
    }

    /// Dispatch the display's events, waiting up to `wait` for some: the
    /// frame's present paces the loop. False when the window closed or the
    /// display went away.
    fn pump(&mut self, wait: Duration) -> bool {
        let Backend::Wayland {
            queue, platform, ..
        } = &mut self.backend
        else {
            return true;
        };
        if let Err(e) = queue.flush() {
            if wayland::connection_lost(&e) {
                return false;
            }
        }
        if queue.dispatch_pending(&mut **platform).is_err() {
            return false;
        }
        if let Some(guard) = queue.prepare_read() {
            let mut fds = [libc::pollfd {
                fd: guard.connection_fd().as_raw_fd(),
                events: libc::POLLIN,
                revents: 0,
            }];
            let ret = unsafe { libc::poll(fds.as_mut_ptr(), 1, wait.as_millis() as i32) };
            const READY: libc::c_short = libc::POLLIN | libc::POLLHUP | libc::POLLERR;
            if ret > 0 && fds[0].revents & READY != 0 {
                if let Err(e) = guard.read() {
                    if wayland::connection_lost(&e) {
                        return false;
                    }
                }
            } else {
                drop(guard);
            }
            if queue.dispatch_pending(&mut **platform).is_err() {
                return false;
            }
        }
        platform.running
    }

    /// Draw `stage`'s draws, fit to the window, and its status line, then show
    /// the frame. It waits for the display, which paces the app's loop.
    pub fn present<A>(&mut self, stage: &Stage<A>) -> Result<(), String> {
        let scale = self.platform().map_or(1.0, |p| p.scale() as f32);
        let textures = &mut self.textures;
        textures
            .upload_now(&stage.images, self.filter, &self.gfx, &self.renderer)
            .map_err(|e| format!("image upload failed: {e}"))?;
        for (i, &(svg, mono)) in stage.icons.iter().enumerate().skip(self.icons) {
            self.ts
                .register_icon(app_icon(crate::Icon(i as u32)), svg, mono);
        }
        self.icons = stage.icons.len();
        for spv in &stage.shaders[textures.materials..] {
            self.renderer.register_material(spv.clone());
        }
        textures.materials = stage.shaders.len();

        self.ts.begin_frame();
        self.main.scale = scale;
        let main_extent = match &self.backend {
            Backend::Wayland { .. } => self.gfx.extent(),
            Backend::Headless { target } => target.extent,
        };
        // 3D: models uploaded before the frame.
        let scenes3d = stage.scenes3d();
        let scene_on = stage.scene_surfaces();
        if !scenes3d.is_empty() && self.r3d.is_none() {
            self.r3d = Some(Renderer3d::new(&self.gfx)?);
        }
        // Every frame, so a freed model goes even when nothing is drawn.
        if let Some(r) = &mut self.r3d {
            r.sync_models(&self.gfx, &stage.models, self.frames, RETIRE_FRAMES);
        }

        // Texture slots: the images, each further surface's picture, then
        // each surface's layers in the order the surfaces draw.
        self.save_window_shots()?;
        // The window's frame goes to a target of its own when the app asks
        // for that, and on a frame whose picture is to be saved.
        let shot_due = matches!(self.shots.front(), Some((_, SurfaceId::MAIN)));
        let own_frame = matches!(self.backend, Backend::Wayland { .. })
            && self.gfx.swapchain.copy_into
            && (self.own_frame || shot_due);
        self.fit_own_frame(own_frame, main_extent)?;

        let images = stage.images.len() as u32;
        let pictures = self.extra.len();
        let mut layer_base = images + pictures as u32;
        let mut plans = Vec::with_capacity(pictures + 1);
        // Each scene's box in screen pixels, and its shape; a surface's
        // scenes sit together.
        let mut viewports = Vec::with_capacity(scenes3d.len());
        let mut prepared = Vec::with_capacity(scenes3d.len());
        // Further surfaces draw first, so the window can show this frame's.
        for me in (0..pictures).map(Some).chain([None]) {
            let id = SurfaceId(me.map_or(0, |i| i as u32 + 1));
            let surface = match me {
                Some(i) => &mut self.extra[i],
                None => &mut self.main,
            };
            // A removed surface keeps its place among the plans and
            // draws nothing.
            if surface.gone {
                plans.push(Plan {
                    segs: Vec::new(),
                    post_lists: Vec::new(),
                    scenes: prepared.len()..prepared.len(),
                    clear: surface.clear,
                });
                continue;
            }
            let extent = match me {
                Some(_) => surface.extent(),
                None => main_extent,
            };
            let frame = Frame {
                filter: self.filter,
                clear: surface.clear,
                face: self.face,
                view: surface.view,
                window: surface.size,
                scale: surface.scale,
                layer_base,
                picture_base: images,
                pictures,
                me,
                status: me.is_none(),
            };
            self.ts.set_draw_scale(Some(surface.scale));
            let mut composer = Composer::new(stage, &frame, &self.textures.sets);
            for draw in routed(&stage.draws, id) {
                match draw {
                    Some(draw) => composer.draw(&mut self.ts, draw),
                    None => composer.leave(),
                }
            }
            let (segs, layer_keys) = composer.finish(&mut self.ts);
            fit_layers(
                &mut surface.layers,
                &layer_keys,
                extent,
                &self.gfx,
                &self.renderer,
            )?;
            // Each surface has its own post effects.
            let post: &[crate::Shade] = match me {
                None => &stage.post,
                Some(i) => stage.surface_post.get(i).map_or(&[], |p| p),
            };
            let post_keys: &[LayerKey] = if post.is_empty() {
                &[]
            } else {
                &[
                    (usize::MAX, 1f32.to_bits()),
                    (usize::MAX - 1, 1f32.to_bits()),
                ]
            };
            fit_layers(
                &mut surface.post,
                post_keys,
                extent,
                &self.gfx,
                &self.renderer,
            )?;

            // Each post effect draws the last result over the whole frame.
            let mut post_lists = Vec::new();
            for (i, shade) in post.iter().enumerate() {
                let mut list = DrawList::new(frame.scale);
                let w = surface.size;
                let slot = TexSlot::Tex(layer_base + surface.layers.len() as u32 + (i % 2) as u32);
                let tex2 = shade.texture.map(|im| TexSlot::Tex(im.0 as u32));
                list.set_style(
                    crate::BlendMode::Normal,
                    shade.material.0,
                    Some(shade.params),
                    tex2,
                );
                let corners = [
                    Point::new(0.0, 0.0),
                    Point::new(w.x, 0.0),
                    Point::new(w.x, w.y),
                    Point::new(0.0, w.y),
                ];
                let uv = [[0.0, 0.0], [1.0, 0.0], [1.0, 1.0], [0.0, 1.0]];
                list.image_quad(corners, slot, uv, Rgba::new(1.0, 1.0, 1.0, 1.0));
                post_lists.push(list);
            }

            // Its scenes: each one's box is its own, or the surface's whole
            // space, kept inside the frame.
            let first = prepared.len();
            for (i, &(scene, draws)) in scenes3d.iter().enumerate() {
                if scene_on.get(i) != Some(&id) {
                    continue;
                }
                let (gw, gh) = surface.game_size;
                let [vx, vy, vw, vh] = scene.viewport.unwrap_or([0.0, 0.0, gw, gh]);
                let (view, scale) = (surface.view, surface.scale);
                let at = view.to_window(vx, vy);
                let (x0, y0) = (
                    (at.x * scale).round().max(0.0),
                    (at.y * scale).round().max(0.0),
                );
                let x1 = ((at.x + vw * view.scale) * scale)
                    .round()
                    .min(extent.width as f32);
                let y1 = ((at.y + vh * view.scale) * scale)
                    .round()
                    .min(extent.height as f32);
                viewports.push(vk::Rect2D {
                    offset: vk::Offset2D {
                        x: x0 as i32,
                        y: y0 as i32,
                    },
                    extent: vk::Extent2D {
                        width: ((x1 - x0).max(1.0)) as u32,
                        height: ((y1 - y0).max(1.0)) as u32,
                    },
                });
                prepared.push((scene, draws, vw.max(1.0) / vh.max(1.0)));
            }
            let scenes = first..prepared.len();
            // The depth target is sized before the frame.
            if !scenes.is_empty() && surface.depth.as_ref().is_none_or(|d| d.extent != extent) {
                if let Some(d) = surface.depth.take() {
                    unsafe { self.gfx.device.device_wait_idle() }.map_err(|e| e.to_string())?;
                    d.destroy(&self.gfx.device);
                }
                surface.depth = Some(self.gfx.create_depth_target(extent)?);
            }
            // The copies of it the GPU has finished since last frame.
            if let Some(read) = surface.read.as_mut() {
                read.collect(&self.gfx);
            }
            layer_base += (surface.layers.len() + surface.post.len()) as u32;
            plans.push(Plan {
                segs,
                post_lists,
                scenes,
                clear: surface.clear,
            });
        }
        self.ts.set_draw_scale(None);
        let mem_props = self.gfx.mem_props;

        let uploads = std::mem::take(&mut self.ts.pending);
        let mut sets = self.textures.sets.clone();
        let null = vk::DescriptorSet::null();
        sets.extend(
            self.extra
                .iter()
                .map(|s| s.picture.as_ref().map_or(null, |l| l.set)),
        );
        for s in self.extra.iter().chain([&self.main]) {
            sets.extend(s.layers.iter().chain(&s.post).map(|l| l.set));
        }
        let tex_sets = TexSets {
            atlas: self.atlas_set,
            previews: &sets,
            scene: None,
            blur: None,
            icons: Some(self.icon_set),
        };
        let frame_no = self.frames;

        let bgra = matches!(
            self.gfx.format(),
            vk::Format::B8G8R8A8_UNORM | vk::Format::B8G8R8A8_SRGB
        );
        // What each surface draws into, in the plans' order.
        let mut outs: Vec<Out<'_>> = self
            .extra
            .iter_mut()
            .chain([&mut self.main])
            .map(|s| Out {
                layers: &s.layers,
                post: &s.post,
                picture: s.picture.as_ref(),
                depth: s.depth.as_ref(),
                read: s.read.as_mut(),
            })
            .collect();
        // An own target kept from an earlier frame is not this frame's.
        if let Some(window) = outs.last_mut().filter(|_| !own_frame) {
            window.picture = None;
        }
        let shown: Vec<Option<&Target>> =
            outs.iter().map(|o| o.picture.map(|l| &l.target)).collect();
        let own_target = shown.last().copied().flatten();
        let r3d = &mut self.r3d;
        let renderer = &mut self.renderer;
        // Draws every surface's passes; the window's last pass goes to
        // `last`, or the screen.
        let mut record = |f: &mut crate::Frame<'_>, last: Option<&Target>| -> Result<(), String> {
            use crate::gpu::frame::Attachment;
            let frame_idx = f.frame_idx();
            let lists: Vec<&DrawList> = plans
                .iter()
                .flat_map(|p| p.segs.iter().map(|s| &s.list).chain(p.post_lists.iter()))
                .collect();
            let offsets = f.upload(|device, cmd| {
                renderer.record_pre(device, cmd, frame_idx, &lists, &uploads)
            })?;
            if let (false, Some(r)) = (prepared.is_empty(), r3d.as_mut()) {
                r.prepare(f.device(), &mem_props, frame_idx, &stage.models, &prepared)?;
            }
            // Where this surface's lists start among the frame's.
            let mut base = 0;
            for (plan, out) in plans.iter().zip(outs.iter_mut()) {
                let clear = plan.clear;
                let (layers, post) = (out.layers, out.post);
                let picture = out.picture;
                let last_att = || match (picture, last) {
                    (Some(l), _) => Attachment::from(&l.target),
                    (None, Some(t)) => Attachment::from(t),
                    (None, None) => Screen.into(),
                };
                let root_att = || match post.first() {
                    Some(scene) => Attachment::from(&scene.target),
                    None => last_att(),
                };
                // 3D first, into the root behind the 2D, which then keeps it.
                let mut drew3d = false;
                if let (Some(r), Some(depth)) = (r3d.as_ref(), out.depth) {
                    if r.draws_in(&plan.scenes) {
                        f.pass(root_att())
                            .clear(clear)
                            .depth_clear(depth, 0.0)
                            .record(|p| {
                                r.record(p.device, p.cmd, p.frame_idx, &viewports, &plan.scenes);
                                Ok(())
                            })?;
                        drew3d = true;
                    }
                }
                for (i, seg) in plan.segs.iter().enumerate() {
                    let dst = match seg.dst {
                        Dst::Root => root_att(),
                        Dst::Layer(l) => (&layers[l].target).into(),
                    };
                    let seen = seg.pictures.iter().filter_map(|&p| shown.get(p)?.as_ref());
                    let reads: Vec<&Target> = seg
                        .reads
                        .iter()
                        .map(|&l| &layers[l].target)
                        .chain(seen.copied())
                        .collect();
                    let color = if matches!(seg.dst, Dst::Root) {
                        clear
                    } else {
                        [0.0; 4]
                    };
                    let pass = f.pass(dst).reads(&reads);
                    // The first root pass keeps what 3D drew there.
                    let pass = if seg.clear && !(i == 0 && drew3d) {
                        pass.clear(color)
                    } else {
                        pass.keep()
                    };
                    pass.record(|p| {
                        renderer.record_pass(
                            p.device,
                            p.cmd,
                            p.extent,
                            p.frame_idx,
                            &seg.list,
                            offsets[base + i],
                            &tex_sets,
                        );
                        Ok(())
                    })?;
                }
                for (k, list) in plan.post_lists.iter().enumerate() {
                    let src = &post[k % 2].target;
                    let dst = if k + 1 == plan.post_lists.len() {
                        last_att()
                    } else {
                        (&post[(k + 1) % 2].target).into()
                    };
                    let at = offsets[base + plan.segs.len() + k];
                    f.pass(dst).reads(&[src]).clear(clear).record(|p| {
                        renderer.record_pass(
                            p.device,
                            p.cmd,
                            p.extent,
                            p.frame_idx,
                            list,
                            at,
                            &tex_sets,
                        );
                        Ok(())
                    })?;
                }
                base += plan.segs.len() + plan.post_lists.len();
                // Its pixels for the app, as of here in the frame.
                if let (Some(read), Some(picture)) = (out.read.as_deref_mut(), picture) {
                    let extent = picture.target.extent;
                    let handle = f.read_back(&picture.target, extent.into())?;
                    read.waiting.push_back(Copied {
                        handle,
                        frame: frame_no,
                        size: (extent.width, extent.height),
                        bgra,
                    });
                }
            }
            Ok(())
        };
        // One a frame: shots asked for together come out on frames in a row.
        let shot = self.shots.pop_front();
        let window_shot = shot.as_ref().filter(|(_, of)| *of == SurfaceId::MAIN);
        match &self.backend {
            Backend::Wayland { .. } => {
                let mut recorded = false;
                let mut copied = None;
                self.gfx
                    .frame(|f| {
                        recorded = true;
                        record(f, None)?;
                        let Some(own) = own_target else {
                            return Ok(());
                        };
                        // The picture is this frame's, copied as it is shown.
                        if window_shot.is_some() {
                            copied = Some(f.read_back(own, own.extent.into())?);
                        }
                        f.show(own)
                    })
                    .map_err(|e| format!("render failed: {e}"))?;
                if let (Some((path, _)), Some(own)) = (window_shot, own_target) {
                    match copied {
                        Some(handle) => self.window_shots.push_back(WindowShot {
                            path: path.clone(),
                            handle,
                            size: (own.extent.width, own.extent.height),
                            format: own.format,
                        }),
                        // The display wanted a new size first, and nothing
                        // was drawn: the next frame takes the picture.
                        None if !recorded => self.shots.push_front((path.clone(), SurfaceId::MAIN)),
                        None => {}
                    }
                } else if let Some((path, _)) = window_shot {
                    // This display can't take the copy an own target needs,
                    // and the screen can't be read back; draw the frame
                    // again into a target that can.
                    unsafe { self.gfx.device.device_wait_idle() }.map_err(|e| e.to_string())?;
                    let target = self
                        .gfx
                        .create_target(self.gfx.extent(), self.gfx.format())?;
                    let drawn = self.gfx.frame_offscreen(|f| record(f, Some(&target)));
                    let saved = drawn.and_then(|_| save_png(&self.gfx, &target, path));
                    target.destroy(&self.gfx.device);
                    saved?;
                }
            }
            Backend::Headless { target } => {
                self.gfx
                    .frame_offscreen(|f| record(f, Some(target)))
                    .map_err(|e| format!("render failed: {e}"))?;
                if let Some((path, _)) = window_shot {
                    save_png(&self.gfx, target, path)?;
                }
                clock::advance_virtual(Duration::from_secs(1) / 60);
            }
        }
        // Each further window shows the picture this frame drew for it. A
        // window with no image free, such as a covered one, misses a frame
        // sooner than hold up the main window.
        let hidden = |index: usize| match &self.backend {
            Backend::Wayland { platform, .. } => platform.extra(index).is_none_or(|e| e.suspended),
            Backend::Headless { .. } => true,
        };
        for surface in &mut self.extra {
            let (Some(shown), Some(picture)) = (surface.shown.as_mut(), &surface.picture) else {
                continue;
            };
            let index = shown.index;
            let Some(gpu) = shown.gpu.as_mut().filter(|g| g.swapchain.copy_into) else {
                continue;
            };
            if hidden(index) {
                continue;
            }
            let presented = self
                .gfx
                .try_frame_in(gpu, |f| f.show(&picture.target))
                .map_err(|e| format!("render failed: {e}"))?;
            if presented == crate::gpu::Presented::Shown {
                shown.frames += 1;
                if shown.frames == 1 {
                    let e = picture.target.extent;
                    crate::log_d!(
                        "Render",
                        "further window {index}: first frame, {}x{}",
                        e.width,
                        e.height
                    );
                }
            }
        }
        // A further surface's picture is a target already.
        if let Some((path, of)) = shot.as_ref().filter(|(_, of)| *of != SurfaceId::MAIN) {
            let surface = (of.0 as usize)
                .checked_sub(1)
                .and_then(|i| self.extra.get(i));
            match surface.and_then(|s| s.picture.as_ref()) {
                Some(picture) => {
                    unsafe { self.gfx.device.device_wait_idle() }.map_err(|e| e.to_string())?;
                    save_png(&self.gfx, &picture.target, path)?;
                }
                None => crate::log_w!("Render", "{}: no surface {}", path.display(), of.0),
            }
        }
        self.frames += 1;
        if self.frames == 1 {
            crate::log_d!(
                "Render",
                "first frame, {}x{} at scale {scale}",
                self.main.size.x,
                self.main.size.y,
            );
        }
        Ok(())
    }
}

/// What a finger did, as changes to its pointer, with `place` mapping the
/// window's pixels into the app's. A finger holds the left button while it
/// touches, and is gone once it lifts.
fn touch_changes(
    change: TouchChange,
    place: impl Fn(f32, f32) -> (f32, f32),
) -> Vec<PointerChange> {
    let button = |down| PointerChange::Button {
        button: MouseButton::Left,
        down,
    };
    let at = |x: f64, y: f64| {
        let (x, y) = place(x as f32, y as f32);
        PointerChange::Move { x, y }
    };
    match change {
        TouchChange::Down { x, y } => vec![at(x, y), button(true)],
        TouchChange::Move { x, y } => vec![at(x, y)],
        TouchChange::Up => vec![button(false), PointerChange::Gone],
    }
}

/// The mouse button changes a pointer state holds against what `held`
/// says is down. A press and release inside one poll arrive as both.
fn mouse_changes(p: &PointerState, held: impl Fn(MouseButton) -> bool) -> Vec<PointerChange> {
    let buttons = [
        (MouseButton::Left, p.is_down, p.pressed),
        (MouseButton::Right, p.right_down, p.right_pressed),
        (MouseButton::Middle, p.middle_down, p.middle_pressed),
        (MouseButton::Back, p.extra_down & 1 != 0, false),
        (MouseButton::Forward, p.extra_down & 2 != 0, false),
    ];
    let mut out = Vec::new();
    for (button, down, pressed) in buttons {
        let ev = |down| PointerChange::Button { button, down };
        if pressed && !down {
            out.extend([ev(true), ev(false)]);
        } else if down != held(button) || (pressed && held(button)) {
            if pressed && held(button) {
                out.push(ev(false));
            }
            out.push(ev(down));
        }
    }
    if p.scroll_dx != 0.0 || p.scroll_dy != 0.0 {
        // A wheel notch is about ten units; report notches.
        out.push(PointerChange::Scroll {
            dx: (p.scroll_dx / 10.0) as f32,
            dy: (p.scroll_dy / 10.0) as f32,
        });
    }
    out
}

/// Save a colour target as an opaque PNG. It waits for the GPU.
fn save_png(gfx: &Gfx, target: &Target, path: &Path) -> Result<(), String> {
    let pixels = gfx.read_target(target)?;
    let size = (target.extent.width, target.extent.height);
    save_pixels(path, target.format, size, &pixels)
}

/// Save pixels read back from a target of `format` as an opaque PNG.
fn save_pixels(
    path: &Path,
    format: vk::Format,
    (w, h): (u32, u32),
    bytes: &[u8],
) -> Result<(), String> {
    let (pixels, depth) =
        png_pixels(format, bytes).map_err(|e| format!("{}: {e}", path.display()))?;
    if let Some(dir) = path.parent().filter(|d| !d.as_os_str().is_empty()) {
        std::fs::create_dir_all(dir).map_err(|e| format!("{}: {e}", dir.display()))?;
    }
    image::save_buffer(path, &pixels, w, h, depth)
        .map_err(|e| format!("{}: {e}", path.display()))?;
    crate::log_i!("Render", "saved {}", path.display());
    Ok(())
}

/// Turn a target's pixels into what a PNG holds: red, green, blue and a
/// full alpha, at eight bits a channel for an 8-bit format and sixteen for
/// a deeper one, so a 10-bit or HDR frame keeps its steps.
///
/// A PNG has no brighter than white. A floating-point frame is taken as
/// linear light, clipped at white and given the sRGB curve. A 10-bit frame
/// is saved as it is encoded, whatever curve the display asked for.
fn png_pixels(format: vk::Format, bytes: &[u8]) -> Result<(Vec<u8>, image::ColorType), String> {
    use vk::Format as F;
    // Sixteen-bit samples are written in the machine's byte order.
    let deep = |px: &mut dyn Iterator<Item = [u16; 3]>| {
        let mut out = Vec::with_capacity(bytes.len() * 2);
        for [r, g, b] in px {
            for v in [r, g, b, u16::MAX] {
                out.extend_from_slice(&v.to_ne_bytes());
            }
        }
        (out, image::ColorType::Rgba16)
    };
    let word = |c: &[u8]| u32::from_le_bytes([c[0], c[1], c[2], c[3]]);
    // Ten bits spread over sixteen, so full stays full.
    let ten = |v: u32| {
        let v = (v & 0x3FF) as u16;
        v << 6 | v >> 4
    };
    let half = |c: &[u8]| {
        let linear = half_to_f32(u16::from_le_bytes([c[0], c[1]]));
        let linear = if linear.is_nan() {
            0.0
        } else {
            linear.clamp(0.0, 1.0)
        };
        let curved = if linear <= 0.003_130_8 {
            linear * 12.92
        } else {
            1.055 * linear.powf(1.0 / 2.4) - 0.055
        };
        (curved * 65535.0).round() as u16
    };
    Ok(match format {
        F::R8G8B8A8_UNORM | F::R8G8B8A8_SRGB | F::B8G8R8A8_UNORM | F::B8G8R8A8_SRGB => {
            let bgra = matches!(format, F::B8G8R8A8_UNORM | F::B8G8R8A8_SRGB);
            let mut out = bytes.to_vec();
            for px in out.chunks_exact_mut(4) {
                if bgra {
                    px.swap(0, 2);
                }
                px[3] = 255;
            }
            (out, image::ColorType::Rgba8)
        }
        // Red in the low bits.
        F::A2B10G10R10_UNORM_PACK32 => deep(&mut bytes.chunks_exact(4).map(|c| {
            let w = word(c);
            [ten(w), ten(w >> 10), ten(w >> 20)]
        })),
        // Blue in the low bits.
        F::A2R10G10B10_UNORM_PACK32 => deep(&mut bytes.chunks_exact(4).map(|c| {
            let w = word(c);
            [ten(w >> 20), ten(w >> 10), ten(w)]
        })),
        F::R16G16B16A16_UNORM => deep(&mut bytes.chunks_exact(8).map(|c| {
            let at = |i: usize| u16::from_le_bytes([c[i], c[i + 1]]);
            [at(0), at(2), at(4)]
        })),
        F::R16G16B16A16_SFLOAT => deep(
            &mut bytes
                .chunks_exact(8)
                .map(|c| [half(&c[0..]), half(&c[2..]), half(&c[4..])]),
        ),
        other => return Err(format!("no way to save a {other:?} frame as a PNG")),
    })
}

/// A 16-bit float's value.
fn half_to_f32(h: u16) -> f32 {
    let sign = if h & 0x8000 != 0 { -1.0 } else { 1.0 };
    let (exp, frac) = (i32::from(h >> 10 & 0x1F), f32::from(h & 0x3FF));
    sign * match exp {
        0 => frac * 2f32.powi(-24),
        31 if frac == 0.0 => f32::INFINITY,
        31 => f32::NAN,
        _ => (1.0 + frac / 1024.0) * 2f32.powi(exp - 15),
    }
}

impl Drop for Window {
    fn drop(&mut self) {
        crate::log_d!("Render", "{} frames", self.frames);
        unsafe {
            self.gfx.device.device_wait_idle().ok();
        }
        // Pictures taken on the last frames are ready now the GPU is idle.
        if let Err(e) = self.save_window_shots() {
            crate::log_w!("Render", "{e}");
        }
        if let Backend::Headless { target } = &self.backend {
            target.destroy(&self.gfx.device);
        }
        if let Some(mut r) = self.r3d.take() {
            r.destroy(&self.gfx.device);
        }
        for s in self.extra.iter_mut().chain([&mut self.main]) {
            s.release(&self.gfx);
        }
        self.textures.release(&self.gfx);
        unsafe {
            upload::destroy_texture(&self.gfx.device, &self.ts.texture);
            upload::destroy_texture(&self.gfx.device, &self.ts.icon_texture);
        }
        self.renderer.destroy(&self.gfx.device);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn each_surface_gets_the_draws_made_while_it_was_set() {
        let line = |y: f32| Draw::Line {
            from: [0.0, y],
            to: [1.0, y],
            width: 1.0,
            color: 0,
            alpha: 1.0,
        };
        let second = SurfaceId(1);
        let draws = [
            line(0.0),
            Draw::Surface(second),
            line(1.0),
            Draw::Surface(second),
            line(2.0),
            Draw::Surface(SurfaceId::MAIN),
            line(3.0),
        ];
        // Each draw by its line's height, with a leave as -1.
        let ys = |id| {
            let got = routed(&draws, id).into_iter().map(|d| match d {
                Some(Draw::Line { from, .. }) => from[1],
                _ => -1.0,
            });
            got.collect::<Vec<_>>()
        };
        assert_eq!(ys(SurfaceId::MAIN), [0.0, -1.0, 3.0]);
        assert_eq!(
            ys(second),
            [1.0, 2.0, -1.0],
            "naming it again isn't leaving"
        );
        assert!(ys(SurfaceId(7)).is_empty(), "no such surface draws nothing");
    }

    #[test]
    fn a_further_surface_fits_the_app_to_its_own_pixels() {
        let s = Surface::new(
            Fit::Letterbox,
            (320.0, 240.0),
            [0.0; 4],
            Point::new(800.0, 480.0),
            1.0,
        );
        let e = s.extent();
        assert_eq!((e.width, e.height), (800, 480));
        // Twice the size, centred: 80 pixels of letterbox each side.
        assert_eq!((s.view.scale, s.view.x, s.view.y), (2.0, 80.0, 0.0));
        assert_eq!(s.view.to_game(480.0, 240.0), (200.0, 120.0));
    }

    #[test]
    fn a_finger_presses_where_it_lands_in_the_apps_pixels() {
        // A window twice the app's size, letterboxed 10 pixels in.
        let view = View {
            scale: 2.0,
            x: 10.0,
            y: 0.0,
        };
        let place = |x, y| view.to_game(x, y);
        let press = |down| PointerChange::Button {
            button: MouseButton::Left,
            down,
        };
        let down = touch_changes(TouchChange::Down { x: 110.0, y: 40.0 }, place);
        assert_eq!(
            down,
            [PointerChange::Move { x: 50.0, y: 20.0 }, press(true)]
        );
        let up = touch_changes(TouchChange::Up, place);
        assert_eq!(up, [press(false), PointerChange::Gone]);
    }

    #[test]
    fn a_click_inside_one_poll_is_a_press_and_release() {
        let p = PointerState {
            pressed: true,
            released: true,
            ..Default::default()
        };
        let evs = mouse_changes(&p, |_| false);
        assert_eq!(
            evs,
            vec![
                PointerChange::Button {
                    button: MouseButton::Left,
                    down: true
                },
                PointerChange::Button {
                    button: MouseButton::Left,
                    down: false
                }
            ]
        );
        let held = PointerState {
            is_down: true,
            ..Default::default()
        };
        assert!(mouse_changes(&held, |b| b == MouseButton::Left).is_empty());
        assert_eq!(mouse_changes(&held, |_| false).len(), 1);
    }

    fn config(fit: Fit) -> Config<u8> {
        Config {
            title: "test",
            app_id: "stage.test",
            window: (1280, 720),
            fit,
            width: 640.0,
            height: 480.0,
            clear: [0.0; 4],
            filter: Filter::Linear,
            images: "images",
            audio: "audio",
            font: None,
            fallback_fonts: &[],
            volume: 1.0,
            bindings: |_| {},
            quit: &[],
        }
    }

    #[test]
    fn a_window_fit_is_the_window_divided_by_the_ui_scale() {
        use crate::Engine;
        let mut stage = Stage::new(&config(Fit::Window), crate::Vfs::new(), false);
        let window = Point::new(1280.0, 720.0);
        let mut size = (0.0, 0.0);
        let view = refit(Fit::Window, &mut size, window, 1.0, &mut stage);
        assert_eq!(stage.size(), (1280.0, 720.0));
        assert_eq!((view.scale, view.x, view.y), (1.0, 0.0, 0.0));

        stage.set_ui_scale(Some(1.25));
        let view = refit(Fit::Window, &mut size, window, 1.0, &mut stage);
        assert_eq!(stage.size(), (1024.0, 576.0));
        assert_eq!((view.scale, view.x, view.y), (1.25, 0.0, 0.0));
        // The pointer at the window's far corner is the app's far corner.
        assert_eq!(view.to_game(1280.0, 720.0), (1024.0, 576.0));

        // The desktop's scale is used until the app sets its own.
        stage.set_ui_scale(None);
        stage.desktop_ui_scale = 2.0;
        refit(Fit::Window, &mut size, window, 1.0, &mut stage);
        assert_eq!(stage.size(), (640.0, 360.0));
    }

    #[test]
    fn the_pixel_scale_is_the_display_scale_times_the_fit() {
        use crate::Engine;
        let window = Point::new(1280.0, 720.0);
        let mut stage = Stage::new(&config(Fit::Window), crate::Vfs::new(), false);
        stage.set_ui_scale(Some(1.25));
        let mut size = (0.0, 0.0);
        refit(Fit::Window, &mut size, window, 1.5, &mut stage);
        assert_eq!(stage.pixel_scale(), 1.875);
        // A display scale alone leaves the app's size alone.
        assert_eq!(stage.size(), (1024.0, 576.0));

        let mut stage = Stage::new(&config(Fit::Letterbox), crate::Vfs::new(), false);
        let mut size = (640.0, 480.0);
        refit(Fit::Letterbox, &mut size, window, 2.0, &mut stage);
        assert_eq!(stage.pixel_scale(), 3.0);
    }

    #[test]
    fn a_letterbox_keeps_its_size_whatever_the_ui_scale() {
        use crate::Engine;
        let mut stage = Stage::new(&config(Fit::Letterbox), crate::Vfs::new(), false);
        stage.set_ui_scale(Some(2.0));
        let mut size = (640.0, 480.0);
        let view = refit(
            Fit::Letterbox,
            &mut size,
            Point::new(1280.0, 720.0),
            1.0,
            &mut stage,
        );
        assert_eq!(stage.size(), (640.0, 480.0));
        assert_eq!((view.scale, view.x, view.y), (1.5, 160.0, 0.0));
    }

    #[test]
    fn frames_of_any_depth_become_png_pixels() {
        use ash::vk::Format as F;
        use image::ColorType::{Rgba16, Rgba8};
        let deep = |v: [u16; 4]| v.iter().flat_map(|c| c.to_ne_bytes()).collect::<Vec<u8>>();

        // Eight bits: blue first where the format says so, alpha made full.
        let (px, depth) = png_pixels(F::B8G8R8A8_UNORM, &[1, 2, 3, 0]).unwrap();
        assert_eq!((px, depth), (vec![3, 2, 1, 255], Rgba8));
        let (px, _) = png_pixels(F::R8G8B8A8_SRGB, &[1, 2, 3, 0]).unwrap();
        assert_eq!(px, [1, 2, 3, 255]);

        // Ten bits: full red, half green, no blue, in either packing.
        let (red, green) = (0x3FFu32, 0x200u32);
        let (px, depth) = png_pixels(
            F::A2B10G10R10_UNORM_PACK32,
            &(red | green << 10).to_le_bytes(),
        )
        .unwrap();
        assert_eq!((px, depth), (deep([65535, 0x8020, 0, 65535]), Rgba16));
        let (px, _) = png_pixels(
            F::A2R10G10B10_UNORM_PACK32,
            &(red << 20 | green << 10).to_le_bytes(),
        )
        .unwrap();
        assert_eq!(px, deep([65535, 0x8020, 0, 65535]));

        // Sixteen bits pass through.
        let words = [7u16, 300, 65535, 9];
        let bytes: Vec<u8> = words.iter().flat_map(|c| c.to_le_bytes()).collect();
        let (px, _) = png_pixels(F::R16G16B16A16_UNORM, &bytes).unwrap();
        assert_eq!(px, deep([7, 300, 65535, 65535]));

        // Floats are linear light: white and brighter are white, black and
        // darker black, and the middle takes the sRGB curve.
        let halves = [0x4000u16, 0xBC00, 0x3400, 0]; // 2.0, -1.0, 0.25
        let bytes: Vec<u8> = halves.iter().flat_map(|c| c.to_le_bytes()).collect();
        let (px, depth) = png_pixels(F::R16G16B16A16_SFLOAT, &bytes).unwrap();
        let quarter = ((1.055 * 0.25f32.powf(1.0 / 2.4) - 0.055) * 65535.0).round() as u16;
        assert_eq!((px, depth), (deep([65535, 0, quarter, 65535]), Rgba16));

        assert!(png_pixels(F::D32_SFLOAT, &[0; 4]).is_err());
        assert_eq!(half_to_f32(0x3C00), 1.0);
        assert_eq!(half_to_f32(0x0001), 2f32.powi(-24));
        assert!(half_to_f32(0x7E00).is_nan());
    }
}
