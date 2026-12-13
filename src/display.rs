//! The app's window: a Wayland window drawn with Vulkan. The app's loop
//! polls it for input, then presents the frame the app drew.

use std::hash::Hash;
use std::os::fd::AsRawFd;
use std::path::Path;
use std::time::Instant;

use ash::vk;
use wayland_client::{Connection, EventQueue, Proxy};

use crate::app::{Config, Draw, Stage};
use crate::geom::{Point, Rect};
use crate::gpu::upload::{self, Texture, TextureDesc};
use crate::images::Images;
use crate::render2d::{DrawList, Filter, Renderer2d, Rgba, TexSets, TexSlot};
use crate::text::{Font, TextSystem, Weight};
use crate::window::wayland::{self, Platform};
use crate::{Gfx, Screen};

/// Maps the app's pixels into the window, letterboxed.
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

fn rgb(color: u32) -> Rgba {
    let [_, r, g, b] = color.to_be_bytes();
    Rgba::new(r as f32 / 255.0, g as f32 / 255.0, b as f32 / 255.0, 1.0)
}

/// Images on the GPU, by image id, with the descriptor sets the renderer
/// samples them through.
#[derive(Default)]
struct Textures {
    list: Vec<Texture>,
    sets: Vec<vk::DescriptorSet>,
}

impl Textures {
    /// Upload the images loaded since the last frame, or all of them after a
    /// GPU move.
    fn upload(
        &mut self,
        images: &Images,
        filter: Filter,
        gfx: &Gfx,
        renderer: &mut Renderer2d,
    ) -> Result<(), String> {
        for id in self.list.len()..images.len() {
            let bitmap = images.get(crate::Image(id));
            let desc = TextureDesc::color(bitmap.width, bitmap.height, vk::Format::R8G8B8A8_UNORM);
            let texture = gfx.upload_texture(desc, &bitmap.pixels)?;
            let set = renderer.register_texture_with(&gfx.device, &texture, filter)?;
            self.list.push(texture);
            self.sets.push(set);
        }
        Ok(())
    }

    /// Free every texture. The caller has waited for the GPU to be idle.
    fn release(&mut self, device: &ash::Device) {
        for texture in self.list.drain(..) {
            unsafe { upload::destroy_texture(device, &texture) };
        }
        self.sets.clear();
    }
}

/// Everything on the GPU, for [`Gfx::settle`] to move to another device.
struct GpuState<'a> {
    renderer: &'a mut Renderer2d,
    ts: &'a mut TextSystem,
    atlas_set: &'a mut vk::DescriptorSet,
    textures: &'a mut Textures,
}

impl crate::GpuState for GpuState<'_> {
    fn release(&mut self, gfx: &Gfx) {
        self.textures.release(&gfx.device);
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
        // Images upload again before the next frame.
        Ok(())
    }
}

struct Frame {
    filter: Filter,
    clear: [f32; 4],
    face: Weight,
    view: View,
    window: Point,
}

fn build_frame<K>(list: &mut DrawList, ts: &mut TextSystem, stage: &Stage<K>, frame: &Frame) {
    let view = &frame.view;
    // A hair inside each source region, so sampling at a sprite sheet
    // frame's edge never picks up the neighbouring frame.
    let inset = match frame.filter {
        Filter::Nearest => 0.01,
        Filter::Linear => 0.5,
    };
    for draw in &stage.draws {
        match draw {
            Draw::Image {
                image,
                src,
                x,
                y,
                flip,
                alpha,
            } => {
                let img = stage.images.get(*image);
                let at = view.to_window(*x, *y);
                let rect = Rect::from_xywh(at.x, at.y, src[2] * view.scale, src[3] * view.scale);
                let (iw, ih) = (img.width as f32, img.height as f32);
                let u0 = (src[0] + inset) / iw;
                let v0 = (src[1] + inset) / ih;
                let u1 = (src[0] + src[2] - inset) / iw;
                let v1 = (src[1] + src[3] - inset) / ih;
                let uv = if *flip {
                    [[u1, v0], [u0, v0], [u0, v1], [u1, v1]]
                } else {
                    [[u0, v0], [u1, v0], [u1, v1], [u0, v1]]
                };
                let tint = Rgba::new(1.0, 1.0, 1.0, *alpha);
                list.image_slot_uv_quad(rect, TexSlot::Tex(image.0 as u32), uv, tint);
            }
            Draw::Outline { x, y, w, h, color } => {
                let at = view.to_window(*x, *y);
                let rect = Rect::from_xywh(at.x, at.y, w * view.scale, h * view.scale);
                list.rect_stroke(rect, rgb(*color), 0.0, 1.0);
            }
            Draw::Text {
                text,
                x,
                y,
                size,
                color,
            } => {
                let size = size * view.scale;
                let width = ts.measure_sized(text, frame.face, size).x;
                let centre = view.to_window(*x, *y);
                let baseline = Point::new(centre.x - width / 2.0, centre.y + size * 0.35);
                ts.draw_baseline_sized(list, baseline, text, rgb(*color), frame.face, size);
            }
        }
    }
    // Cover what spills into the letterbox: art wider than the screen, or
    // drawn near its edge.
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

    if let Some(status) = &stage.status {
        let size = 14.0;
        let width = ts.measure_sized(&status.text, Weight::Bold, size).x;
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
}

/// The app's font, or the engine's bold face if it has none or it can't be
/// read.
fn load_font(ts: &mut TextSystem, path: Option<&Path>) -> Weight {
    let Some(path) = path else {
        return Weight::Bold;
    };
    match std::fs::read(path)
        .map_err(|e| e.to_string())
        .and_then(|bytes| Font::from_bytes(bytes, 0).ok_or("not a font".to_string()))
    {
        Ok(font) => ts.add_face(font),
        Err(e) => {
            crate::log_w!("Text", "{}: {e}; using the default face", path.display());
            Weight::Bold
        }
    }
}

/// The app's window. Open it, then each frame: [`Window::poll`], tick
/// and draw the frame, and [`Window::present`].
pub struct Window<K: 'static> {
    // Declared first so it drops before the connection it reads from.
    queue: EventQueue<Platform>,
    _conn: Connection,
    platform: Platform,
    gfx: Gfx,
    renderer: Renderer2d,
    ts: TextSystem,
    atlas_set: vk::DescriptorSet,
    textures: Textures,
    face: Weight,
    app_id: &'static str,
    game_size: (f32, f32),
    filter: Filter,
    clear: [f32; 4],
    view: View,
    size: Point,
    key_for: fn(u32) -> Option<K>,
    quit: &'static [u32],
    frames: u64,
}

impl<K: Copy + Eq + Hash> Window<K> {
    /// Open the window and its renderer. `assets` holds the config's font.
    pub fn open(config: &Config<K>, assets: &Path) -> Result<Window<K>, String> {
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
        let renderer = Renderer2d::new(&gfx.device, gfx.mem_props, gfx.swapchain.format)?;
        let mut ts = TextSystem::new(&gfx.device, &gfx.mem_props, platform.scale() as f32)?;
        let atlas_set = renderer.register_texture(&gfx.device, &ts.texture)?;
        let font = config.font.map(|f| assets.join(f));
        let face = load_font(&mut ts, font.as_deref());
        let game_size = (config.width, config.height);
        let (w, h) = config.window;
        Ok(Window {
            queue,
            _conn: conn,
            platform,
            gfx,
            renderer,
            ts,
            atlas_set,
            textures: Textures::default(),
            face,
            app_id: config.app_id,
            game_size,
            filter: config.filter,
            clear: config.clear,
            view: View::new(game_size, w as f32, h as f32),
            size: Point::new(w as f32, h as f32),
            key_for: config.key_for,
            quit: config.quit,
            frames: 0,
        })
    }

    /// Read the window's events into `stage`: keys, the pointer, resizes.
    /// False when the app should end: the window closed, the app called
    /// quit, a quit key went down, or the display went away.
    pub fn poll(&mut self, stage: &mut Stage<K>) -> bool {
        if !self.pump() {
            return false;
        }

        let mut state = GpuState {
            renderer: &mut self.renderer,
            ts: &mut self.ts,
            atlas_set: &mut self.atlas_set,
            textures: &mut self.textures,
        };
        match self.gfx.settle(self.app_id, &mut self.platform, &mut state) {
            Ok(settled) => {
                if settled.scale_changed {
                    self.ts.set_scale(self.platform.scale() as f32);
                }
            }
            Err(e) => {
                crate::log_e!("Render", "GPU context update failed: {e}");
                return false;
            }
        }

        let (lw, lh) = self.platform.logical_size;
        self.size = Point::new(lw.max(1) as f32, lh.max(1) as f32);
        self.view = View::new(self.game_size, self.size.x, self.size.y);

        stage.presses.clear();
        for ev in self.platform.take_key_events() {
            let sym = ev.keysym.raw();
            stage.presses.push(sym);
            if self.quit.contains(&sym) {
                stage.quit = true;
            } else if let Some(key) = (self.key_for)(sym) {
                stage.keys.key_down(key);
            }
        }
        for ev in self.platform.key_releases.drain(..) {
            if let Some(key) = (self.key_for)(ev.keysym.raw()) {
                stage.keys.key_up(key);
            }
        }
        let pointer = &self.platform.pointer_state;
        let (x, y) = self.view.to_game(pointer.x as f32, pointer.y as f32);
        stage.pointer.x = x;
        stage.pointer.y = y;
        stage.pointer.down = pointer.is_down;
        if pointer.released {
            stage.pointer.released = true;
        }
        self.platform.end_input_frame();

        if stage
            .status
            .as_ref()
            .and_then(|s| s.until)
            .is_some_and(|t| Instant::now() >= t)
        {
            stage.status = None;
        }
        !stage.quit
    }

    /// Dispatch the display's events without waiting: the frame's present
    /// paces the loop. False when the window closed or the display went away.
    fn pump(&mut self) -> bool {
        if let Err(e) = self.queue.flush() {
            if wayland::connection_lost(&e) {
                return false;
            }
        }
        if self.queue.dispatch_pending(&mut self.platform).is_err() {
            return false;
        }
        if let Some(guard) = self.queue.prepare_read() {
            let mut fds = [libc::pollfd {
                fd: guard.connection_fd().as_raw_fd(),
                events: libc::POLLIN,
                revents: 0,
            }];
            let ret = unsafe { libc::poll(fds.as_mut_ptr(), 1, 0) };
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
            if self.queue.dispatch_pending(&mut self.platform).is_err() {
                return false;
            }
        }
        self.platform.running
    }

    /// Draw `stage`'s draws, letterboxed, and its status line, then show
    /// the frame. It waits for the display, which paces the app's loop.
    pub fn present(&mut self, stage: &Stage<K>) -> Result<(), String> {
        self.textures
            .upload(&stage.images, self.filter, &self.gfx, &mut self.renderer)
            .map_err(|e| format!("image upload failed: {e}"))?;
        let mut list = DrawList::new(self.platform.scale() as f32);
        self.ts.begin_frame();
        let frame = Frame {
            filter: self.filter,
            clear: self.clear,
            face: self.face,
            view: self.view,
            window: self.size,
        };
        build_frame(&mut list, &mut self.ts, stage, &frame);
        let uploads = std::mem::take(&mut self.ts.pending);
        let sets = TexSets {
            atlas: self.atlas_set,
            previews: &self.textures.sets,
            scene: None,
            blur: None,
            icons: None,
        };
        let renderer = &mut self.renderer;
        let clear = self.clear;
        self.gfx
            .frame(|f| {
                let frame_idx = f.frame_idx();
                let offsets = f.upload(|device, cmd| {
                    renderer.record_pre(device, cmd, frame_idx, &[&list], &uploads)
                })?;
                f.pass(Screen).clear(clear).record(|p| {
                    renderer.record_pass(
                        p.device,
                        p.cmd,
                        p.extent,
                        p.frame_idx,
                        &list,
                        offsets[0],
                        &sets,
                    );
                    Ok(())
                })
            })
            .map_err(|e| format!("render failed: {e}"))?;
        self.frames += 1;
        if self.frames == 1 {
            crate::log_d!(
                "Render",
                "first frame, {}x{} at scale {}",
                self.size.x,
                self.size.y,
                self.platform.scale()
            );
        }
        Ok(())
    }
}

impl<K> Drop for Window<K> {
    fn drop(&mut self) {
        crate::log_d!("Render", "{} frames", self.frames);
        unsafe {
            self.gfx.device.device_wait_idle().ok();
        }
        self.textures.release(&self.gfx.device);
        unsafe {
            upload::destroy_texture(&self.gfx.device, &self.ts.texture);
            upload::destroy_texture(&self.gfx.device, &self.ts.icon_texture);
        }
        self.renderer.destroy(&self.gfx.device);
    }
}
