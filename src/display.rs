//! The app's window: a Wayland window drawn with Vulkan, or an offscreen
//! one for headless runs. The app's loop polls it for input, then presents
//! the frame the app drew.
//!
//! Two environment variables turn any app into an automated test:
//!
//! | Variable | Effect |
//! | --- | --- |
//! | `STAGE_HEADLESS` | Draw offscreen with no display, at the window size or `WxH` |
//! | `STAGE_SCRIPT` | Play input from a script file (see [`crate::input::Script`]) |
//!
//! A headless run steps time by a 60th of a second a frame, so a scripted
//! run plays the same however fast the machine is.

use std::hash::Hash;
use std::os::fd::AsRawFd;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use ash::vk;
use wayland_client::{Connection, EventQueue, Proxy};

use crate::app::{Config, Draw, Stage};
use crate::clock;
use crate::geom::{Point, Rect};
use crate::gpu::upload::{self, Texture, TextureDesc};
use crate::gpu::Target;
use crate::images::Images;
use crate::input::{InputEvent, Key, MouseButton, PointerState, Script, Step};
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
/// samples them through. An image still loading has a null set and no
/// texture.
#[derive(Default)]
struct Textures {
    list: Vec<Option<Texture>>,
    sets: Vec<vk::DescriptorSet>,
}

impl Textures {
    /// Upload the images that became ready since the last frame, or all of
    /// them after a GPU move.
    fn upload(
        &mut self,
        images: &Images,
        filter: Filter,
        gfx: &Gfx,
        renderer: &mut Renderer2d,
    ) -> Result<(), String> {
        self.list.resize_with(images.len(), || None);
        self.sets.resize(images.len(), vk::DescriptorSet::null());
        for id in 0..images.len() {
            if self.list[id].is_some() {
                continue;
            }
            let Some(bitmap) = images.get(crate::Image(id)) else {
                continue;
            };
            let desc = TextureDesc::color(bitmap.width, bitmap.height, vk::Format::R8G8B8A8_UNORM);
            let texture = gfx.upload_texture(desc, &bitmap.pixels)?;
            self.sets[id] = renderer.register_texture_with(&gfx.device, &texture, filter)?;
            self.list[id] = Some(texture);
        }
        Ok(())
    }

    /// Free every texture. The caller has waited for the GPU to be idle.
    fn release(&mut self, device: &ash::Device) {
        for texture in self.list.drain(..).flatten() {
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

fn build_frame<A>(list: &mut DrawList, ts: &mut TextSystem, stage: &Stage<A>, frame: &Frame) {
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
                let Some(img) = stage.images.get(*image) else {
                    continue;
                };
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
fn load_font<A>(ts: &mut TextSystem, stage: &Stage<A>, name: Option<&str>) -> Weight {
    let Some(name) = name else {
        return Weight::Bold;
    };
    match stage
        .vfs
        .read(name)
        .and_then(|bytes| Font::from_bytes(bytes, 0).ok_or("not a font".to_string()))
    {
        Ok(font) => ts.add_face(font),
        Err(e) => {
            crate::log_w!("Text", "{name}: {e}; using the default face");
            Weight::Bold
        }
    }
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
    quit: &'static [Key],
    script: Option<Script>,
    /// A picture asked for this frame, saved once it's drawn.
    shot: Option<PathBuf>,
    frames: u64,
    /// Gamepads, for a real window; a headless run's come from its script.
    pads: Option<crate::gamepad::Pads>,
    pad_events: Vec<crate::input::PadEvent>,
    /// Keep polling while the window is hidden, rather than waiting for it
    /// to show again: for a game that must keep time with a network.
    pub run_hidden: bool,
}

impl Window {
    /// Open the window and its renderer, or an offscreen one when
    /// `STAGE_HEADLESS` is set. `STAGE_SCRIPT` names a script to play.
    pub fn open<A>(config: &Config<A>, stage: &Stage<A>) -> Result<Window, String> {
        let script = match std::env::var_os("STAGE_SCRIPT") {
            Some(path) => {
                let text = std::fs::read_to_string(&path)
                    .map_err(|e| format!("{}: {e}", Path::new(&path).display()))?;
                Some(Script::parse(&text)?)
            }
            None => None,
        };
        let mut window = match std::env::var("STAGE_HEADLESS") {
            Ok(size) => {
                let size = size
                    .split_once('x')
                    .and_then(|(w, h)| Some((w.parse().ok()?, h.parse().ok()?)))
                    .unwrap_or(config.window);
                Window::headless(config, stage, size)?
            }
            Err(_) => Window::wayland(config, stage)?,
        };
        window.script = script;
        Ok(window)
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
        Window::finish(Backend::Headless { target }, gfx, config, stage, 1.0, size)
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
        let mut window = Window::finish(backend, gfx, config, stage, scale, config.window)?;
        window.pads = Some(crate::gamepad::Pads::open());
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
        let mut ts = TextSystem::new(&gfx.device, &gfx.mem_props, scale)?;
        let atlas_set = renderer.register_texture(&gfx.device, &ts.texture)?;
        let face = load_font(&mut ts, stage, config.font);
        let game_size = (config.width, config.height);
        Ok(Window {
            backend,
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
            quit: config.quit,
            script: None,
            shot: None,
            frames: 0,
            pads: None,
            pad_events: Vec::new(),
            run_hidden: false,
        })
    }

    /// Frames presented so far.
    pub fn frames(&self) -> u64 {
        self.frames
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
        self.view = View::new(self.game_size, self.size.x, self.size.y);

        let headless = matches!(self.backend, Backend::Headless { .. });
        if let Some(script) = &mut self.script {
            for (_, step) in script.due(self.frames) {
                match step {
                    Step::Input(ev) => stage.devices.apply(ev),
                    Step::Shot(path) => self.shot = Some(path.clone()),
                    Step::Quit => stage.quit = true,
                }
            }
            // A headless run has no one to close it.
            if headless && script.finished() && self.shot.is_none() {
                stage.quit = true;
            }
        }

        if let Some(pads) = &mut self.pads {
            pads.poll(&mut self.pad_events);
            for ev in self.pad_events.drain(..) {
                stage.devices.apply(&InputEvent::Pad(ev));
            }
        }
        for (slot, strong, weak, seconds) in stage.rumbles.drain(..) {
            if let Some(pads) = &mut self.pads {
                pads.rumble(slot, strong, weak, seconds);
            }
        }

        stage.images.collect(false);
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
        let Backend::Wayland { platform, .. } = &mut self.backend else {
            return true;
        };

        let mut state = GpuState {
            renderer: &mut self.renderer,
            ts: &mut self.ts,
            atlas_set: &mut self.atlas_set,
            textures: &mut self.textures,
        };
        match self.gfx.settle(self.app_id, platform, &mut state) {
            Ok(settled) => {
                if settled.scale_changed {
                    self.ts.set_scale(platform.scale() as f32);
                }
            }
            Err(e) => {
                crate::log_e!("Render", "GPU context update failed: {e}");
                return false;
            }
        }

        let (lw, lh) = platform.logical_size;
        self.size = Point::new(lw.max(1) as f32, lh.max(1) as f32);
        self.view = View::new(self.game_size, self.size.x, self.size.y);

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
        let pointer = platform.pointer_state;
        let (x, y) = self.view.to_game(pointer.x as f32, pointer.y as f32);
        if (x, y) != (stage.devices.mouse.x, stage.devices.mouse.y) {
            stage.devices.apply(&InputEvent::MouseMove { x, y });
        }
        for ev in mouse_events(&pointer, |b| stage.devices.mouse.down(b)) {
            stage.devices.apply(&ev);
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

    /// Draw `stage`'s draws, letterboxed, and its status line, then show
    /// the frame. It waits for the display, which paces the app's loop.
    pub fn present<A>(&mut self, stage: &Stage<A>) -> Result<(), String> {
        self.textures
            .upload(&stage.images, self.filter, &self.gfx, &mut self.renderer)
            .map_err(|e| format!("image upload failed: {e}"))?;
        let scale = self.platform().map_or(1.0, |p| p.scale() as f32);
        let mut list = DrawList::new(scale);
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
        let record = |f: &mut crate::Frame<'_>, dst: crate::gpu::frame::Attachment<'_>| {
            let frame_idx = f.frame_idx();
            let offsets = f.upload(|device, cmd| {
                renderer.record_pre(device, cmd, frame_idx, &[&list], &uploads)
            })?;
            f.pass(dst).clear(clear).record(|p| {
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
        };
        match &self.backend {
            Backend::Wayland { .. } => {
                let mut record = record;
                self.gfx
                    .frame(|f| record(f, Screen.into()))
                    .map_err(|e| format!("render failed: {e}"))?;
                if let Some(path) = self.shot.take() {
                    // The swapchain can't be read back; draw the frame again
                    // into a target that can.
                    unsafe { self.gfx.device.device_wait_idle() }.map_err(|e| e.to_string())?;
                    let target = self
                        .gfx
                        .create_target(self.gfx.extent(), self.gfx.format())?;
                    let drawn = self.gfx.frame_offscreen(|f| record(f, (&target).into()));
                    let saved = drawn.and_then(|_| save_png(&self.gfx, &target, &path));
                    target.destroy(&self.gfx.device);
                    saved?;
                }
            }
            Backend::Headless { target } => {
                let mut record = record;
                self.gfx
                    .frame_offscreen(|f| record(f, target.into()))
                    .map_err(|e| format!("render failed: {e}"))?;
                if let Some(path) = self.shot.take() {
                    save_png(&self.gfx, target, &path)?;
                }
                clock::advance_virtual(Duration::from_secs(1) / 60);
            }
        }
        self.frames += 1;
        if self.frames == 1 {
            crate::log_d!(
                "Render",
                "first frame, {}x{} at scale {scale}",
                self.size.x,
                self.size.y,
            );
        }
        Ok(())
    }
}

/// The mouse button changes a pointer state holds against what `held`
/// says is down. A press and release inside one poll arrive as both.
fn mouse_events(p: &PointerState, held: impl Fn(MouseButton) -> bool) -> Vec<InputEvent> {
    let buttons = [
        (MouseButton::Left, p.is_down, p.pressed),
        (MouseButton::Right, p.right_down, p.right_pressed),
        (MouseButton::Middle, p.middle_down, p.middle_pressed),
        (MouseButton::Back, p.extra_down & 1 != 0, false),
        (MouseButton::Forward, p.extra_down & 2 != 0, false),
    ];
    let mut out = Vec::new();
    for (button, down, pressed) in buttons {
        let ev = |down| InputEvent::MouseButton { button, down };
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
        out.push(InputEvent::Scroll {
            dx: (p.scroll_dx / 10.0) as f32,
            dy: (p.scroll_dy / 10.0) as f32,
        });
    }
    out
}

/// Save a colour target as an opaque PNG.
fn save_png(gfx: &Gfx, target: &Target, path: &Path) -> Result<(), String> {
    let mut pixels = gfx.read_target(target)?;
    let bgra = matches!(
        target.format,
        vk::Format::B8G8R8A8_UNORM | vk::Format::B8G8R8A8_SRGB
    );
    for px in pixels.chunks_exact_mut(4) {
        if bgra {
            px.swap(0, 2);
        }
        px[3] = 255;
    }
    if let Some(dir) = path.parent().filter(|d| !d.as_os_str().is_empty()) {
        std::fs::create_dir_all(dir).map_err(|e| format!("{}: {e}", dir.display()))?;
    }
    let (w, h) = (target.extent.width, target.extent.height);
    image::save_buffer(path, &pixels, w, h, image::ColorType::Rgba8)
        .map_err(|e| format!("{}: {e}", path.display()))?;
    crate::log_i!("Render", "saved {}", path.display());
    Ok(())
}

impl Drop for Window {
    fn drop(&mut self) {
        crate::log_d!("Render", "{} frames", self.frames);
        unsafe {
            self.gfx.device.device_wait_idle().ok();
        }
        if let Backend::Headless { target } = &self.backend {
            target.destroy(&self.gfx.device);
        }
        self.textures.release(&self.gfx.device);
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
    fn a_click_inside_one_poll_is_a_press_and_release() {
        let p = PointerState {
            pressed: true,
            released: true,
            ..Default::default()
        };
        let evs = mouse_events(&p, |_| false);
        assert_eq!(
            evs,
            vec![
                InputEvent::MouseButton {
                    button: MouseButton::Left,
                    down: true
                },
                InputEvent::MouseButton {
                    button: MouseButton::Left,
                    down: false
                }
            ]
        );
        let held = PointerState {
            is_down: true,
            ..Default::default()
        };
        assert!(mouse_events(&held, |b| b == MouseButton::Left).is_empty());
        assert_eq!(mouse_events(&held, |_| false).len(), 1);
    }
}
