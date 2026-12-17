//! What an app sees of the engine: its [`Config`], the [`Engine`] trait its
//! code is written against, and [`Stage`], the engine's state that
//! implements it.

use std::cell::RefCell;
use std::collections::HashMap;
use std::hash::Hash;
use std::rc::Rc;
use std::sync::Arc;
use std::time::Duration;

use crate::audio::{Audio, Bus, Emitter, Listener, Play, SoundHandle, SoundSource, SoundWriter};
use crate::clock::{self, GameClock};
use crate::images::{AlphaMask, Bitmap, Image, ImageOptions, ImageStats, Images};
use crate::input::{
    DeviceState, InputMap, Key, Origin, PadChoice, Player, Pointer, PointerChoice, State,
};
use crate::math::Vec3;
use crate::model::Model;
use crate::scene::{Instance, ModelId, Scene3d};
use crate::shape::{FontId, FontMetrics, Shaper, TextLayout, Weight};
use crate::vfs::Vfs;

/// A font file from the app's files.
fn read_font(vfs: &Vfs, name: &str) -> Result<crate::shape::Font, String> {
    let bytes = vfs.read(name)?;
    crate::shape::Font::from_bytes(bytes, 0).ok_or(format!("{name} is not a font"))
}

/// What makes one app different from another, to the engine. `A` is the
/// app's action type: what its input means, such as jump or pause.
pub struct Config<A: 'static> {
    /// The window's title, and the app id the platform knows it by. The id
    /// also names the app's save folder.
    pub title: &'static str,
    pub app_id: &'static str,
    /// The window's size when it opens, in logical pixels.
    pub window: (u32, u32),
    /// How the app's pixels cover the window.
    pub fit: Fit,
    /// The app's own resolution, for [`Fit::Letterbox`]: scaled to fit the
    /// window. [`Fit::Window`] ignores it.
    pub width: f32,
    pub height: f32,
    /// Behind the app, and over the letterbox.
    pub clear: [f32; 4],
    /// How images are scaled: nearest for pixel art, linear for painted.
    pub filter: Filter,
    /// Folders in the app's file system.
    pub images: &'static str,
    pub audio: &'static str,
    /// A font in the app's file system for [`Draw::Text`]; the engine's
    /// bold face if none.
    pub font: Option<&'static str>,
    /// Fonts in the app's file system for scripts its font lacks, such as
    /// CJK, tried before the system's fallbacks. Shipping one makes the
    /// game look the same on every machine.
    pub fallback_fonts: &'static [&'static str],
    /// Scales every sound: 1.0 as mastered.
    pub volume: f32,
    /// The default bindings of the app's actions, which every player starts
    /// with. Each rebinds their own through [`Engine::bindings`].
    pub bindings: fn(&mut InputMap<A>),
    /// Keys that close the app.
    pub quit: &'static [Key],
}

/// The engine's services, as app code sees them. Writing app code
/// against this, rather than [`Stage`], lets it run on another
/// implementation, such as a recording one in a test.
pub trait Engine<A> {
    /// An action's state this tick for a player (0 is the first).
    fn action(&self, player: usize, action: A) -> State;
    /// A 2D action for a player: x right and y down, length at most 1.
    fn stick(&self, player: usize, action: A) -> [f32; 2];
    /// Every device's raw state: typed text, the last device used, pads.
    fn devices(&self) -> &DeviceState;
    /// A player's own bindings, to rebind or to replace with a saved
    /// profile: no other player's change. `None` for a player that isn't
    /// there.
    fn bindings(&mut self, player: usize) -> Option<&mut InputMap<A>>;

    /// Whether the first player's action is held, or was tapped this tick.
    fn down(&self, action: A) -> bool {
        self.action(0, action).down()
    }
    /// Whether the first player's action went down this tick.
    fn pressed(&self, action: A) -> bool {
        self.action(0, action) == State::New
    }
    /// Whether the first player's action came up this tick.
    fn released(&self, action: A) -> bool {
        self.action(0, action) == State::Release
    }
    /// The pointer a menu follows, in app pixels: the mouse or finger that
    /// pressed last. A finger holds the left button while it touches.
    fn pointer(&self) -> &Pointer {
        self.devices().primary()
    }
    /// A player's pointers this tick: the mice and fingers it reads, and
    /// the cursors of its pads. Each says where it comes from, which tells
    /// two cursors on one pad apart.
    fn pointers(&self, player: usize) -> Vec<Pointer>;
    /// Put a pointer somewhere, such as a pad's cursor at the start of a
    /// turn. A pad's cursor has no place but the one Stage keeps for it,
    /// and the app draws it.
    fn place_pointer(&mut self, origin: Origin, x: f32, y: f32);
    /// Turn the cursors of a player's pads on or off: the sensors that make
    /// half a pad a mouse. Off until asked, like motion; a pad that
    /// connects later follows what was asked.
    fn pad_cursors(&mut self, player: usize, on: bool);

    /// Shake a player's pads: `strong` is the low, heavy motor and `weak`
    /// the high, light one, each 0 to 1.
    fn rumble(&mut self, player: usize, strong: f32, weak: f32, seconds: f32);
    /// Turn a player's pads' motion sensors on or off. Off until asked,
    /// since they report hundreds of times a second; a pad that connects
    /// later follows what was asked. Readings arrive in the pad's
    /// [`accel`](crate::input::Pad::accel), [`gyro`](crate::input::Pad::gyro)
    /// and [`turned`](crate::input::Pad::turned).
    fn motion(&mut self, player: usize, on: bool);
    /// Measure a player's pads' gyroscope error afresh: the next second the
    /// pad lies still replaces it, rather than being blended in. For a
    /// calibrate option; the error is measured whenever a pad rests anyway.
    fn calibrate(&mut self, player: usize);
    /// Take the measured error out of a player's pads' gyroscopes, or leave
    /// their readings as sent. On for every pad but a scripted one.
    fn correct_gyro(&mut self, player: usize, on: bool);

    /// Load an image from the images folder now, once per name.
    fn image(&mut self, name: &str) -> Result<Image, String>;
    /// Queue an image to load in the background; it draws as nothing until
    /// ready. For a level's art behind a loading screen.
    fn preload(&mut self, name: &str) -> Image;
    /// [`image`](Self::image) with options: premultiplied art (such as a
    /// Spine atlas page with `pma: true`), mipmaps, or its own filter.
    fn image_with(&mut self, name: &str, opts: ImageOptions) -> Result<Image, String>;
    /// [`preload`](Self::preload) with options.
    fn preload_with(&mut self, name: &str, opts: ImageOptions) -> Image;
    /// Let an image go, whether loaded or still loading: for a scene's art
    /// when leaving it. Its id draws as nothing from then on.
    fn free_image(&mut self, image: Image);
    /// Add an image from pixels the app made; see [`Images::insert`].
    fn insert_image(&mut self, name: &str, bitmap: Bitmap, opts: ImageOptions) -> Image;
    /// Give an image new pixels and keep its handle; see
    /// [`Images::replace`].
    fn replace_image(&mut self, image: Image, bitmap: Bitmap);
    /// Images ready to draw, and asked for: a loading screen is done when
    /// they match.
    fn loading(&self) -> (usize, usize);
    /// Image loading's running totals, to time a loading screen.
    fn image_stats(&self) -> ImageStats;
    /// An image's width and height in pixels, once ready to draw.
    fn image_size(&self, image: Image) -> Option<(u32, u32)>;
    /// The alpha mask an image was loaded to keep (its options' `mask`),
    /// once it has decoded.
    fn image_mask(&self, image: Image) -> Option<Arc<AlphaMask>>;
    /// Add to this frame's drawing.
    fn draw(&mut self, draw: Draw);
    /// Load a font file for labels, once per name.
    fn font(&mut self, name: &str) -> Result<FontId, String>;
    /// An SVG icon the app embeds, once per name, for [`Draw::Icon`]. It's
    /// rasterised at each size it's drawn, so it stays sharp at any scale. A
    /// `mono` icon is drawn in the draw's colour; otherwise in its own.
    fn icon(&mut self, name: &str, svg: &'static [u8], mono: bool) -> Icon;
    /// A font from bytes, once per name: for a library that embeds its own,
    /// such as a UI toolkit.
    fn font_bytes(&mut self, name: &str, bytes: &[u8]) -> Result<FontId, String>;
    /// Lay out a label as [`Draw::Label`] would draw it, without drawing:
    /// its size after fitting, its lines, and where each character falls.
    fn measure(&mut self, label: &Label) -> TextLayout;
    /// A font's lines at a size; `None` is the app's font.
    fn font_metrics(&mut self, font: Option<FontId>, size: f32) -> FontMetrics;
    /// Play a sound from the audio folder on the effects bus.
    fn sound(&mut self, name: &str) -> Result<(), String> {
        self.play(name, Play::default()).map(|_| ())
    }
    /// Play a sound with a bus, volume, pan, rate or looping: the handle
    /// stops it or changes its volume.
    fn play(&mut self, name: &str, opts: Play) -> Result<SoundHandle, String>;
    /// Play a sound at a place in the world. How loud it is in each ear
    /// and its pitch as it moves follow where it and the listener are; its
    /// options' pan is ignored.
    fn play_at(&mut self, name: &str, opts: Play, emitter: Emitter) -> Result<SoundHandle, String>;
    /// Make a sound from samples the app generated, to play by `name` like
    /// one from a file: `channels` interleaved (1 or 2) at `rate` a second.
    /// Replaces a sound already known by the name.
    fn make_sound(&mut self, name: &str, rate: u32, channels: u16, samples: &[f32]);
    /// Start a stream of sound the app makes as it goes, on `bus`: write
    /// samples to what this returns, `channels` interleaved (1 or 2) at
    /// `rate` a second. The handle stops it or changes its volume. With
    /// sound off the writer takes what it is given and plays nothing.
    fn stream(&mut self, bus: Bus, rate: u32, channels: u16) -> (SoundHandle, SoundWriter);
    /// Move a placed sound: where it is now, and how fast it is moving,
    /// which is what shifts its pitch.
    fn move_sound(&mut self, sound: SoundHandle, position: Vec3, velocity: Vec3);
    /// Say where the world's sounds are heard from: usually the camera,
    /// each frame it moves.
    fn listen(&mut self, listener: Listener);
    /// Move a sound's volume to `volume` over `fade` seconds.
    fn set_sound_volume(&mut self, sound: SoundHandle, volume: f32, fade: f32);
    /// Move a sound's balance to `pan`, -1.0 (left only) to 1.0 (right
    /// only), over `fade` seconds. A placed sound's place decides instead.
    fn set_sound_pan(&mut self, sound: SoundHandle, pan: f32, fade: f32);
    /// Move a sound's speed, and so its pitch, to `rate` over `fade`
    /// seconds: 2.0 is an octave up.
    fn set_sound_rate(&mut self, sound: SoundHandle, rate: f32, fade: f32);
    /// Stop a sound, fading out over `fade` seconds.
    fn stop(&mut self, sound: SoundHandle, fade: f32);
    /// Loop music from the audio folder, crossfading from what's playing
    /// over `fade` seconds. Asking for the track already playing does
    /// nothing.
    fn music(&mut self, name: &str, fade: f32) -> Result<(), String>;
    /// Fade the music out over `fade` seconds.
    fn stop_music(&mut self, fade: f32);
    /// A bus's volume: 1.0 as mastered. For a settings screen's sliders.
    fn set_volume(&mut self, bus: Bus, volume: f32);
    /// Ask for the window to fill its screen, or to be a window again. The
    /// desktop may decline; [`Engine::fullscreen`] says what happened.
    fn set_fullscreen(&mut self, on: bool);
    /// Whether the window fills its screen.
    fn fullscreen(&self) -> bool;
    /// The app's space this frame, in app pixels: what to lay out to. The
    /// config's size when letterboxed, or the window's size divided by the
    /// UI scale.
    fn size(&self) -> (f32, f32);
    /// The UI scale in use: the app's own if it set one, or the desktop's.
    /// Under [`Fit::Window`] it scales every draw; letterboxed, it's only a
    /// hint, such as for how large to make a HUD.
    fn ui_scale(&self) -> f32;
    /// Set the UI scale, from the next frame on, such as from a settings
    /// screen: `None` follows the desktop's again.
    fn set_ui_scale(&mut self, scale: Option<f32>);
    /// Screen pixels per app pixel this frame: the display's scale times
    /// the fit's. For drawing crisp edges, such as a UI's outlines: an
    /// edge at a multiple of its inverse lands on a pixel boundary, and a
    /// line that wide is one screen pixel. A [`View2d`]'s zoom isn't in it.
    fn pixel_scale(&self) -> f32;
    /// Show or hide the mouse cursor over the window: hidden while playing
    /// with a pad, shown again when the mouse moves.
    fn show_cursor(&mut self, show: bool);
    /// The cursor's shape over the window, until set again: such as arrows
    /// over a border that can be dragged, or a bar over text.
    fn set_cursor(&mut self, cursor: crate::Cursor);
    /// Hold the pointer still and hide it, or let it go back to where it
    /// was held. While held, the mouse's
    /// [`motion`](crate::input::Pointer::motion) keeps counting however far
    /// it goes: for dragging a value as far as the user likes. A desktop
    /// that can't hold it lets the drag stop at the screen's edge.
    fn lock_pointer(&mut self, on: bool);
    /// Keep the screen from blanking or locking while the window is shown,
    /// or let it again: for what is watched without being touched, such as
    /// a video while it plays. A desktop that can't be asked goes idle as
    /// it always did.
    fn keep_awake(&mut self, on: bool);
    /// Put text on the desktop's clipboard, for this app or another to
    /// paste. Call it on the tick a key or button asked for it: desktops
    /// only let an app copy when the user did something.
    fn copy(&mut self, text: &str);
    /// Ask for the clipboard's text. It arrives a tick or so later, in the
    /// devices' [`pasted`](crate::input::DeviceState::pasted), and never
    /// when the clipboard holds no text.
    fn paste(&mut self);
    /// Pause what plays on a bus where it is, fades included, for a pause
    /// menu; false carries on. [`Bus::Master`] pauses everything. Sounds
    /// played on a paused bus wait too.
    fn pause_bus(&mut self, bus: Bus, paused: bool);
    /// Load a material: a SPIR-V fragment shader in the app's files (see
    /// `shaders/blur.frag` for what it's given). Once per name.
    fn material(&mut self, name: &str) -> Result<Material, String>;
    /// Full-screen effects run over each of the window's frames in order,
    /// until replaced.
    fn set_post(&mut self, effects: Vec<Shade>) {
        self.set_surface_post(SurfaceId::MAIN, effects);
    }
    /// [`set_post`](Self::set_post) for any surface. Each has its own
    /// effects, so a second screen or a streamed view is not given the
    /// window's. Ignored for a surface that isn't there.
    fn set_surface_post(&mut self, surface: SurfaceId, effects: Vec<Shade>);

    /// Load a glTF model (`.glb`, or `.gltf` with its files beside it) from
    /// the app's files, once per name.
    fn model(&mut self, name: &str) -> Result<ModelId, String>;
    /// Add a model the app built, such as a [`crate::scene::solid`] shape.
    fn add_model(&mut self, model: Model) -> ModelId;
    /// Let a model go, with its meshes and textures: it no longer draws,
    /// and its id is not given to another. Loading its name again reads
    /// the file afresh.
    fn free_model(&mut self, id: ModelId);
    /// A model's data: its skeletons and clips, for an
    /// [`Animator`](crate::model::Animator).
    fn model_data(&self, id: ModelId) -> Option<Arc<Model>>;
    /// Start a 3D scene: the camera, light and viewport for the 3D drawn
    /// after it, until the next. Several a frame draw in turn, each in its
    /// own viewport, such as an editor's views from different sides. With
    /// none this frame, the last one set is used again.
    fn scene(&mut self, scene: Scene3d);
    /// Add a model to this frame's 3D drawing.
    fn draw3d(&mut self, instance: Instance);
    /// Draw what follows, 2D and 3D, onto another surface: one the window
    /// added, or [`SurfaceId::MAIN`] for the window again. Each frame
    /// starts on the window.
    fn surface(&mut self, surface: SurfaceId);
    /// A surface's space this frame, in its own app pixels: what to lay
    /// out to when drawing on it. `None` for a surface that isn't there.
    fn surface_size(&self, surface: SurfaceId) -> Option<(f32, f32)>;
    /// A random int with min <= n < max.
    fn random(&mut self, min: i64, max: i64) -> i64;
    /// Game seconds: stops while the window is hidden or the game paused.
    fn time(&self) -> f64;
    /// Show a line over the app, in the window's corner, or clear it.
    fn status(&mut self, status: Option<Status>);
    /// Ask the app's loop to end: [`crate::Window::poll`] returns false.
    fn quit(&mut self);
}

/// The engine's state: files, images, sound, input and this frame's
/// draws. It needs no window, so a test can run an app on it headless.
pub struct Stage<A> {
    pub vfs: Arc<Vfs>,
    pub images: Images,
    /// `None` runs silently: headless tests, or the app's mute variable.
    pub audio: Option<Audio>,
    audio_dir: String,
    pub devices: DeviceState,
    /// The config's bindings, which each new player starts with: for a
    /// rebinding screen's reset.
    pub defaults: InputMap<A>,
    /// Who reads which devices, each with bindings of their own. One player
    /// reading everything by default; a local multiplayer game adds more
    /// and assigns each a pad.
    pub players: Vec<Player<A>>,
    /// Game time, which the app may pause.
    pub clock: GameClock,
    /// What the app drew this frame, in order. The app's loop clears it
    /// before drawing a frame.
    pub draws: Vec<Draw>,
    /// Materials by name, and the shaders not yet given to the renderer.
    materials: HashMap<String, Material>,
    pub(crate) shaders: Vec<Vec<u8>>,
    /// Effects over the window's whole frame.
    pub(crate) post: Vec<Shade>,
    /// Each further surface's effects, by its id less one.
    pub(crate) surface_post: Vec<Vec<Shade>>,
    /// Models by the order they were added, and loaded ones by name. A
    /// freed one leaves `None`, so its id is never another model's.
    pub(crate) models: Vec<Option<Arc<Model>>>,
    model_names: HashMap<String, ModelId>,
    /// This frame's scenes, each with the first of [`Stage::draws3d`] it
    /// holds, and the last scene set, for a frame that sets none.
    pub(crate) scenes: Vec<(Scene3d, usize)>,
    /// The surface each of this frame's scenes is on.
    scene_surfaces: Vec<SurfaceId>,
    last_scene: Option<Scene3d>,
    /// Where draws and scenes go now, set by [`Engine::surface`].
    surface: SurfaceId,
    /// The app-pixel size of each further surface, by its id less one.
    /// The window's own is [`Stage::size`].
    /// `None` for one the window removed.
    pub(crate) surface_sizes: Vec<Option<(f32, f32)>>,
    /// This frame's 3D draws; cleared with the 2D ones.
    pub draws3d: Vec<Instance>,
    /// Rumble asked for this frame: pad slot, strong, weak, seconds.
    pub(crate) rumbles: Vec<(usize, f32, f32, f32)>,
    /// Which slots the app wants motion from.
    pub(crate) motion: [bool; crate::input::MAX_PADS],
    /// Which slots the app wants cursors from.
    pub(crate) pad_cursors: [bool; crate::input::MAX_PADS],
    pub(crate) status: Option<Status>,
    pub(crate) quit: bool,
    /// Fullscreen as asked for and not yet passed on, and as it is.
    pub(crate) fullscreen_request: Option<bool>,
    pub(crate) fullscreen: bool,
    pub(crate) cursor_shown: bool,
    pub(crate) cursor: crate::Cursor,
    pub(crate) pointer_lock: bool,
    pub(crate) keep_awake: bool,
    /// The last text copied, a copy asked for and not yet passed on, and
    /// whether a paste is asked for.
    pub(crate) clipboard: String,
    pub(crate) copy_request: Option<String>,
    pub(crate) paste_request: bool,
    /// Icons by the order they were added, and by name.
    pub(crate) icons: Vec<(&'static [u8], bool)>,
    icon_names: HashMap<String, Icon>,
    /// The app's space, as the window last fit it.
    pub(crate) size: (f32, f32),
    /// The UI scale the app asked for, and the one the desktop reports.
    ui_scale: Option<f32>,
    pub(crate) desktop_ui_scale: f32,
    /// Screen pixels per app pixel, as the window last fit it.
    pub(crate) pixel_scale: f32,
    /// Fonts and shaping, shared with the window's text system.
    pub(crate) shaper: Rc<RefCell<Shaper>>,
    /// The app's font: the config's, or the embedded bold face.
    pub(crate) face: Weight,
    fonts: HashMap<String, FontId>,
    rng: u64,
}

impl<A: Copy + Eq + Hash> Stage<A> {
    /// `vfs` holds the config's image and audio folders. `sound` false runs
    /// silently.
    pub fn new(config: &Config<A>, vfs: Vfs, sound: bool) -> Stage<A> {
        let seed = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0x9E37_79B9_7F4A_7C15, |d| d.as_nanos() as u64);
        let vfs = Arc::new(vfs);
        let mut defaults = InputMap::new();
        (config.bindings)(&mut defaults);
        let mut shaper = Shaper::new();
        let face = match config.font.map(|name| read_font(&vfs, name)) {
            None => Weight::Bold,
            Some(Ok(font)) => shaper.add_face(font),
            Some(Err(e)) => {
                crate::log_w!("Text", "{e}; using the default face");
                Weight::Bold
            }
        };
        // The app's fallbacks come before the system's, so they win.
        for name in config.fallback_fonts {
            match read_font(&vfs, name) {
                Ok(font) => shaper.add_fallback(font),
                Err(e) => crate::log_w!("Text", "{e}"),
            }
        }
        Stage {
            images: Images::new(vfs.clone(), config.images),
            audio: sound.then(|| Audio::new(config.volume)),
            audio_dir: config.audio.trim_matches('/').to_string(),
            vfs,
            devices: DeviceState::default(),
            players: vec![Player::new(defaults.clone())],
            defaults,
            clock: GameClock::new(),
            draws: Vec::new(),
            materials: HashMap::new(),
            shaders: Vec::new(),
            post: Vec::new(),
            models: Vec::new(),
            model_names: HashMap::new(),
            scenes: Vec::new(),
            scene_surfaces: Vec::new(),
            last_scene: None,
            surface: SurfaceId::MAIN,
            surface_sizes: Vec::new(),
            surface_post: Vec::new(),
            draws3d: Vec::new(),
            rumbles: Vec::new(),
            motion: [false; crate::input::MAX_PADS],
            pad_cursors: [false; crate::input::MAX_PADS],
            status: None,
            quit: false,
            fullscreen_request: None,
            fullscreen: false,
            cursor_shown: true,
            cursor: crate::Cursor::Default,
            pointer_lock: false,
            keep_awake: false,
            clipboard: String::new(),
            copy_request: None,
            paste_request: false,
            icons: Vec::new(),
            icon_names: HashMap::new(),
            size: match config.fit {
                Fit::Letterbox => (config.width, config.height),
                Fit::Window => (config.window.0 as f32, config.window.1 as f32),
            },
            ui_scale: None,
            desktop_ui_scale: 1.0,
            pixel_scale: 1.0,
            shaper: Rc::new(RefCell::new(shaper)),
            face,
            fonts: HashMap::new(),
            rng: seed | 1,
        }
    }

    /// Seed the random numbers, so a test runs the same way every time.
    /// Otherwise they're seeded from the clock.
    pub fn seed(&mut self, seed: u64) {
        // xorshift's state must never be zero.
        self.rng = seed | 1;
    }

    /// Every key pressed this tick, including keys the app doesn't bind:
    /// for keys outside the app, like a restart.
    pub fn presses(&self) -> &[Key] {
        &self.devices.presses
    }

    /// Give the shaper a face, known from then on by `name`.
    fn add_font(&mut self, name: &str, font: crate::shape::Font) -> FontId {
        let Weight::Face(face) = self.shaper.borrow_mut().add_face(font) else {
            unreachable!("an added face is a Face");
        };
        let id = FontId(face.index());
        self.fonts.insert(name.to_string(), id);
        id
    }

    /// Start a frame's drawing over.
    pub fn clear_draws(&mut self) {
        self.draws.clear();
        self.draws3d.clear();
        // The scene a frame without one reuses is the window's last.
        let main = |i: &usize| self.scene_surfaces[*i] == SurfaceId::MAIN;
        if let Some(i) = (0..self.scenes.len()).rev().find(main) {
            self.last_scene = Some(self.scenes[i].0);
        }
        self.scenes.clear();
        self.scene_surfaces.clear();
        self.surface = SurfaceId::MAIN;
    }

    /// Forget this tick's presses and releases: each reaches one tick. The
    /// app's loop calls it after every tick.
    pub fn end_tick(&mut self) {
        self.devices.end_tick();
        // Placed sounds are heard again from where things are now, gliding
        // there over about two ticks so no tick's change is a step.
        if let Some(audio) = &mut self.audio {
            audio.update(1.0 / 30.0);
        }
        // Each pad's cursors move at the speed of the player who reads it,
        // inside the app's space.
        let pointers = &mut self.devices.pointers;
        pointers.bounds = self.size;
        for (slot, speed) in pointers.pad_speed.iter_mut().enumerate() {
            let reader = self.players.iter().find(|p| p.slots().contains(&slot));
            *speed = reader.map_or(1.0, |p| p.bindings.cursor_speed);
        }
    }

    /// Add a player reading `pad` and neither the keyboard nor a mouse,
    /// with the config's bindings. Returns its number, for
    /// [`Engine::action`].
    pub fn add_player(&mut self, pad: PadChoice) -> usize {
        self.players.push(Player {
            keyboard: false,
            pointer: PointerChoice::None,
            pad,
            bindings: self.defaults.clone(),
        });
        self.players.len() - 1
    }

    /// The pad slots a player reads: none for a player that isn't there.
    fn slots(&self, player: usize) -> std::ops::Range<usize> {
        self.players.get(player).map_or(0..0, Player::slots)
    }

    /// Where a sound's samples come from, or `None` when running silently.
    /// Decoded sounds are kept by name; only a first play reads the file,
    /// on the decode thread. A missing file still fails here.
    fn sound_source(&self, name: &str) -> Result<Option<SoundSource>, String> {
        let Some(audio) = &self.audio else {
            return Ok(None);
        };
        let path = self.audio_path(name);
        if audio.has(name) {
            Ok(Some(SoundSource::Bytes(Arc::from([]))))
        } else if self.vfs.exists(&path) {
            Ok(Some(SoundSource::File(self.vfs.clone(), path)))
        } else {
            Err(format!("{path}: not found"))
        }
    }

    fn audio_path(&self, name: &str) -> String {
        if self.audio_dir.is_empty() {
            name.to_string()
        } else {
            format!("{}/{name}", self.audio_dir)
        }
    }
}

impl<A> Stage<A> {
    /// This frame's scenes and the draws each holds. Draws made before the
    /// first scene belong to it.
    pub(crate) fn scenes3d(&self) -> Vec<(Scene3d, &[Instance])> {
        if self.draws3d.is_empty() {
            return Vec::new();
        }
        if self.scenes.is_empty() {
            return self
                .last_scene
                .map(|s| vec![(s, &self.draws3d[..])])
                .unwrap_or_default();
        }
        let n = self.draws3d.len();
        (0..self.scenes.len())
            .map(|i| {
                let start = if i == 0 { 0 } else { self.scenes[i].1 };
                let end = self.scenes.get(i + 1).map_or(n, |s| s.1);
                (self.scenes[i].0, &self.draws3d[start.min(end)..end])
            })
            .collect()
    }

    /// The surface each of [`scenes3d`](Self::scenes3d)'s scenes is on, in
    /// the same order. A frame reusing the last scene shows it in the
    /// window.
    pub(crate) fn scene_surfaces(&self) -> &[SurfaceId] {
        if self.scenes.is_empty() {
            &[SurfaceId::MAIN]
        } else {
            &self.scene_surfaces
        }
    }
}

impl<A: Copy + Eq + Hash> Engine<A> for Stage<A> {
    fn action(&self, player: usize, action: A) -> State {
        self.players
            .get(player)
            .map_or(State::Off, |p| p.state(action, &self.devices))
    }

    fn stick(&self, player: usize, action: A) -> [f32; 2] {
        self.players
            .get(player)
            .map_or([0.0; 2], |p| p.stick(action, &self.devices))
    }

    fn bindings(&mut self, player: usize) -> Option<&mut InputMap<A>> {
        self.players.get_mut(player).map(|p| &mut p.bindings)
    }

    fn devices(&self) -> &DeviceState {
        &self.devices
    }

    fn rumble(&mut self, player: usize, strong: f32, weak: f32, seconds: f32) {
        for slot in self.slots(player) {
            if self.devices.pads.get(slot).is_some_and(|p| p.connected) {
                self.rumbles.push((slot, strong, weak, seconds));
            }
        }
    }

    fn motion(&mut self, player: usize, on: bool) {
        for slot in self.slots(player) {
            if let Some(m) = self.motion.get_mut(slot) {
                *m = on;
            }
        }
    }

    fn pointers(&self, player: usize) -> Vec<Pointer> {
        let player = self.players.get(player);
        player.map_or_else(Vec::new, |p| p.pointers(&self.devices).copied().collect())
    }

    fn place_pointer(&mut self, origin: Origin, x: f32, y: f32) {
        self.devices.pointers.place(origin, x, y);
    }

    fn pad_cursors(&mut self, player: usize, on: bool) {
        for slot in self.slots(player) {
            if let Some(c) = self.pad_cursors.get_mut(slot) {
                *c = on;
            }
        }
    }

    fn calibrate(&mut self, player: usize) {
        for slot in self.slots(player) {
            if let Some(pad) = self.devices.pads.get_mut(slot) {
                pad.calibration.restart();
            }
        }
    }

    fn correct_gyro(&mut self, player: usize, on: bool) {
        for slot in self.slots(player) {
            if let Some(pad) = self.devices.pads.get_mut(slot) {
                pad.correct_gyro = on;
            }
        }
    }

    fn image(&mut self, name: &str) -> Result<Image, String> {
        self.images.load(name)
    }

    fn preload(&mut self, name: &str) -> Image {
        self.images.preload(name)
    }

    fn image_with(&mut self, name: &str, opts: ImageOptions) -> Result<Image, String> {
        self.images.load_with(name, opts)
    }

    fn preload_with(&mut self, name: &str, opts: ImageOptions) -> Image {
        self.images.preload_with(name, opts)
    }

    fn free_image(&mut self, image: Image) {
        self.images.free(image);
    }

    fn insert_image(&mut self, name: &str, bitmap: Bitmap, opts: ImageOptions) -> Image {
        self.images.insert(name, bitmap, opts)
    }

    fn replace_image(&mut self, image: Image, bitmap: Bitmap) {
        self.images.replace(image, bitmap)
    }

    fn loading(&self) -> (usize, usize) {
        self.images.progress()
    }

    fn image_stats(&self) -> ImageStats {
        self.images.stats()
    }

    fn image_mask(&self, image: Image) -> Option<Arc<AlphaMask>> {
        self.images.mask(image)
    }

    fn image_size(&self, image: Image) -> Option<(u32, u32)> {
        self.images.size(image)
    }

    fn draw(&mut self, draw: Draw) {
        self.draws.push(draw);
    }

    fn font(&mut self, name: &str) -> Result<FontId, String> {
        if let Some(&id) = self.fonts.get(name) {
            return Ok(id);
        }
        let font = read_font(&self.vfs, name)?;
        Ok(self.add_font(name, font))
    }

    fn font_bytes(&mut self, name: &str, bytes: &[u8]) -> Result<FontId, String> {
        if let Some(&id) = self.fonts.get(name) {
            return Ok(id);
        }
        let font = crate::shape::Font::from_bytes(bytes.to_vec(), 0)
            .ok_or(format!("{name} is not a font"))?;
        Ok(self.add_font(name, font))
    }

    fn icon(&mut self, name: &str, svg: &'static [u8], mono: bool) -> Icon {
        if let Some(&icon) = self.icon_names.get(name) {
            return icon;
        }
        let icon = Icon(self.icons.len() as u32);
        self.icons.push((svg, mono));
        self.icon_names.insert(name.to_string(), icon);
        icon
    }

    fn measure(&mut self, label: &Label) -> TextLayout {
        self.shaper.borrow_mut().label(label, self.face)
    }

    fn font_metrics(&mut self, font: Option<FontId>, size: f32) -> FontMetrics {
        let face = font.map_or(self.face, FontId::weight);
        self.shaper.borrow().metrics(face, size)
    }

    fn play(&mut self, name: &str, opts: Play) -> Result<SoundHandle, String> {
        let source = self.sound_source(name)?;
        Ok(match (&mut self.audio, source) {
            (Some(audio), Some(source)) => audio.play(name, source, opts),
            _ => SoundHandle::default(),
        })
    }

    fn play_at(&mut self, name: &str, opts: Play, emitter: Emitter) -> Result<SoundHandle, String> {
        let source = self.sound_source(name)?;
        Ok(match (&mut self.audio, source) {
            (Some(audio), Some(source)) => audio.play_at(name, source, opts, emitter),
            _ => SoundHandle::default(),
        })
    }

    fn make_sound(&mut self, name: &str, rate: u32, channels: u16, samples: &[f32]) {
        if let Some(audio) = &mut self.audio {
            audio.load_samples(name, rate, channels, samples);
        }
    }

    fn stream(&mut self, bus: Bus, rate: u32, channels: u16) -> (SoundHandle, SoundWriter) {
        match &mut self.audio {
            Some(audio) => audio.stream(bus, rate, channels),
            None => (SoundHandle::default(), SoundWriter::silent(rate, channels)),
        }
    }

    fn move_sound(&mut self, sound: SoundHandle, position: Vec3, velocity: Vec3) {
        if let Some(audio) = &mut self.audio {
            audio.move_sound(sound, position, velocity);
        }
    }

    fn listen(&mut self, listener: Listener) {
        if let Some(audio) = &mut self.audio {
            audio.listen(listener);
        }
    }

    fn set_sound_volume(&mut self, sound: SoundHandle, volume: f32, fade: f32) {
        if let Some(audio) = &mut self.audio {
            audio.set_sound_volume(sound, volume, fade);
        }
    }

    fn set_sound_pan(&mut self, sound: SoundHandle, pan: f32, fade: f32) {
        if let Some(audio) = &mut self.audio {
            audio.set_sound_pan(sound, pan, fade);
        }
    }

    fn set_sound_rate(&mut self, sound: SoundHandle, rate: f32, fade: f32) {
        if let Some(audio) = &mut self.audio {
            audio.set_sound_rate(sound, rate, fade);
        }
    }

    fn stop(&mut self, sound: SoundHandle, fade: f32) {
        if let Some(audio) = &mut self.audio {
            audio.stop(sound, fade);
        }
    }

    fn music(&mut self, name: &str, fade: f32) -> Result<(), String> {
        let path = self.audio_path(name);
        let Some(audio) = &mut self.audio else {
            return Ok(());
        };
        if audio.music() == Some(name) {
            return Ok(());
        }
        // Read by the music's own thread, so a long track doesn't stall.
        if !self.vfs.exists(&path) {
            return Err(format!("{path}: not found"));
        }
        audio.play_music(name, SoundSource::File(self.vfs.clone(), path), fade);
        Ok(())
    }

    fn stop_music(&mut self, fade: f32) {
        if let Some(audio) = &mut self.audio {
            audio.fade_out_music(fade);
        }
    }

    fn set_volume(&mut self, bus: Bus, volume: f32) {
        if let Some(audio) = &mut self.audio {
            audio.set_volume(bus, volume);
        }
    }

    fn set_fullscreen(&mut self, on: bool) {
        self.fullscreen_request = Some(on);
    }

    fn fullscreen(&self) -> bool {
        self.fullscreen
    }

    fn size(&self) -> (f32, f32) {
        self.size
    }

    fn ui_scale(&self) -> f32 {
        self.ui_scale.unwrap_or(self.desktop_ui_scale)
    }

    fn set_ui_scale(&mut self, scale: Option<f32>) {
        self.ui_scale = scale.map(|s| s.clamp(MIN_UI_SCALE, MAX_UI_SCALE));
    }

    fn pixel_scale(&self) -> f32 {
        self.pixel_scale
    }

    fn show_cursor(&mut self, show: bool) {
        self.cursor_shown = show;
    }

    fn set_cursor(&mut self, cursor: crate::Cursor) {
        self.cursor = cursor;
    }

    fn lock_pointer(&mut self, on: bool) {
        self.pointer_lock = on;
    }

    fn keep_awake(&mut self, on: bool) {
        self.keep_awake = on;
    }

    fn copy(&mut self, text: &str) {
        self.clipboard = text.to_string();
        self.copy_request = Some(self.clipboard.clone());
    }

    fn paste(&mut self) {
        self.paste_request = true;
    }

    fn pause_bus(&mut self, bus: Bus, paused: bool) {
        if let Some(audio) = &mut self.audio {
            audio.pause_bus(bus, paused);
        }
    }

    fn material(&mut self, name: &str) -> Result<Material, String> {
        if let Some(&m) = self.materials.get(name) {
            return Ok(m);
        }
        let spv = self.vfs.read(name)?;
        if spv.len() < 20 || spv[..4] != [0x03, 0x02, 0x23, 0x07] {
            return Err(format!("{name}: not SPIR-V"));
        }
        let m = Material(Material::FIRST_APP + self.shaders.len() as u32);
        self.shaders.push(spv);
        self.materials.insert(name.to_string(), m);
        Ok(m)
    }

    fn set_surface_post(&mut self, surface: SurfaceId, effects: Vec<Shade>) {
        match surface.0.checked_sub(1) {
            None => self.post = effects,
            Some(i) if matches!(self.surface_sizes.get(i as usize), Some(Some(_))) => {
                let i = i as usize;
                if self.surface_post.len() <= i {
                    self.surface_post.resize_with(i + 1, Vec::new);
                }
                self.surface_post[i] = effects;
            }
            Some(_) => {}
        }
    }

    fn model(&mut self, name: &str) -> Result<ModelId, String> {
        if let Some(&id) = self.model_names.get(name) {
            return Ok(id);
        }
        let model = crate::scene::load(&self.vfs, name)?;
        let id = self.add_model(model);
        self.model_names.insert(name.to_string(), id);
        Ok(id)
    }

    fn add_model(&mut self, model: Model) -> ModelId {
        self.models.push(Some(Arc::new(model)));
        ModelId(self.models.len() - 1)
    }

    fn free_model(&mut self, id: ModelId) {
        if let Some(slot) = self.models.get_mut(id.0) {
            *slot = None;
            self.model_names.retain(|_, named| *named != id);
        }
    }

    fn model_data(&self, id: ModelId) -> Option<Arc<Model>> {
        self.models.get(id.0).cloned().flatten()
    }

    fn scene(&mut self, scene: Scene3d) {
        self.scenes.push((scene, self.draws3d.len()));
        self.scene_surfaces.push(self.surface);
    }

    fn surface(&mut self, surface: SurfaceId) {
        self.surface = surface;
        self.draws.push(Draw::Surface(surface));
    }

    fn surface_size(&self, surface: SurfaceId) -> Option<(f32, f32)> {
        match surface.0.checked_sub(1) {
            None => Some(self.size),
            Some(i) => self.surface_sizes.get(i as usize).copied().flatten(),
        }
    }

    fn draw3d(&mut self, instance: Instance) {
        self.draws3d.push(instance);
    }

    /// xorshift64: plenty for an app.
    fn random(&mut self, min: i64, max: i64) -> i64 {
        let (lo, hi) = (min.min(max), min.max(max));
        if lo == hi {
            return lo;
        }
        self.rng ^= self.rng << 13;
        self.rng ^= self.rng >> 7;
        self.rng ^= self.rng << 17;
        lo + (self.rng % (hi - lo) as u64) as i64
    }

    fn time(&self) -> f64 {
        self.clock.time()
    }

    fn status(&mut self, status: Option<Status>) {
        self.status = status;
    }

    fn quit(&mut self) {
        self.quit = true;
    }
}

/// A line shown over the app: for a developer, not a user.
pub struct Status {
    pub text: String,
    /// Drawn in red rather than green.
    pub error: bool,
    /// When it goes away, by [`clock::now`]; `None` stays until replaced.
    pub until: Option<Duration>,
}

impl Status {
    /// A note that goes away after a few seconds.
    pub fn info(text: impl Into<String>) -> Option<Status> {
        Some(Status {
            text: text.into(),
            error: false,
            until: Some(clock::now() + Duration::from_secs(3)),
        })
    }

    /// An error that stays until replaced.
    pub fn error(text: impl Into<String>) -> Option<Status> {
        Some(Status {
            text: text.into(),
            error: true,
            until: None,
        })
    }
}

/// How a registered texture is sampled when drawn at another size than its
/// pixels. Linear suits photos, previews and anything scaled smoothly;
/// nearest keeps pixel art's edges hard at any magnification (a game's
/// sprites drawn at 3x).
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug, Default)]
pub enum Filter {
    #[default]
    Linear,
    Nearest,
}

/// How the app's pixels cover the window.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Fit {
    /// The config's width and height, scaled to fit and centred, with bars
    /// of the clear colour beside: one layout on every screen.
    #[default]
    Letterbox,
    /// The whole window, at the window's logical pixels divided by the UI
    /// scale: the app lays out to whatever size it's given, and a larger
    /// UI scale makes everything larger without resizing the window. For
    /// editors and tools, and games that adapt their layout.
    Window,
}

/// The UI scales an app may set: a quarter size to eight times.
pub const MIN_UI_SCALE: f32 = 0.25;
pub const MAX_UI_SCALE: f32 = 8.0;

/// How a draw combines with what's beneath it. Colour is premultiplied
/// throughout, so each works with translucent art.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum BlendMode {
    /// Over what's beneath, by alpha.
    #[default]
    Normal,
    /// Brightens: light, fire, glow.
    Add,
    /// Darkens by the draw's colour: shadows, tints.
    Multiply,
    /// Brightens without blowing out: haze, soft light.
    Screen,
}

/// An icon the app added with [`Engine::icon`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Icon(pub(crate) u32);
/// Which corners of a [`RoundRect`] are round, one bit each from the top
/// left, clockwise. Boxes joined edge to edge leave the joined corners
/// square, as in a row of buttons.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Corners(pub u8);

impl Corners {
    pub const NONE: Corners = Corners(0);
    pub const TOP_LEFT: Corners = Corners(1);
    pub const TOP_RIGHT: Corners = Corners(2);
    pub const BOTTOM_RIGHT: Corners = Corners(4);
    pub const BOTTOM_LEFT: Corners = Corners(8);
    pub const TOP: Corners = Corners(1 | 2);
    pub const RIGHT: Corners = Corners(2 | 4);
    pub const BOTTOM: Corners = Corners(4 | 8);
    pub const LEFT: Corners = Corners(1 | 8);
    pub const ALL: Corners = Corners(15);
}

impl std::ops::BitOr for Corners {
    type Output = Corners;
    fn bitor(self, o: Corners) -> Corners {
        Corners(self.0 | o.0)
    }
}

/// A box for interfaces: a fill shaded from top to bottom, an outline
/// wholly inside its edge, and only the chosen corners round. Edges land
/// where they're placed, so drawing code that wants them crisp puts them on
/// screen pixels (see [`Engine::pixel_scale`]).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct RoundRect {
    pub x: f32,
    pub y: f32,
    pub w: f32,
    pub h: f32,
    pub radius: f32,
    pub corners: Corners,
    /// 0xRRGGBB at the top and the bottom: the same for a flat fill.
    pub top: u32,
    pub bottom: u32,
    /// The fill's opacity: 0 draws the outline alone.
    pub alpha: f32,
    /// 0xRRGGBB.
    pub outline: u32,
    pub outline_alpha: f32,
    /// In app pixels: 0 draws no outline.
    pub outline_width: f32,
}

impl RoundRect {
    /// A flat, opaque box with square corners and no outline.
    pub fn new(x: f32, y: f32, w: f32, h: f32, color: u32) -> RoundRect {
        RoundRect {
            x,
            y,
            w,
            h,
            radius: 0.0,
            corners: Corners::ALL,
            top: color,
            bottom: color,
            alpha: 1.0,
            outline: 0,
            outline_alpha: 1.0,
            outline_width: 0.0,
        }
    }
}

/// Floats of parameters a material gets per draw: seven vec4s.
pub const MATERIAL_PARAMS: usize = 28;

/// A fragment shader that shades draws in place of the built-in one, from
/// [`Engine::material`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Material(pub u32);

impl Material {
    /// A Gaussian blur; parameter 0 is the radius in source pixels. Cheap
    /// and wide on a reduced-resolution [`Group`].
    pub const BLUR: Material = Material(1);
    /// The first id given to an app's own materials.
    pub(crate) const FIRST_APP: u32 = 2;
}

/// A material and what it's given for one draw.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Shade {
    pub material: Material,
    pub params: [f32; MATERIAL_PARAMS],
    /// A second texture the material samples, such as a mask or pattern.
    pub texture: Option<Image>,
}

impl Shade {
    /// `material` with its first parameters set from `params`.
    pub fn new(material: Material, params: &[f32]) -> Shade {
        let mut p = [0.0; MATERIAL_PARAMS];
        let n = params.len().min(MATERIAL_PARAMS);
        p[..n].copy_from_slice(&params[..n]);
        Shade {
            material,
            params: p,
            texture: None,
        }
    }

    pub fn with_texture(mut self, image: Image) -> Shade {
        self.texture = Some(image);
        self
    }
}

/// Triangles cut from an image, for art that bends rather than turns:
/// skeletal animation (such as Spine), deformed images and trails. Each
/// three indices make a triangle; one naming a missing vertex is skipped.
/// Without an image the triangles fill with their corners' colours: shapes
/// built at run time, such as a torn paper outline.
#[derive(Clone, Debug, PartialEq)]
pub struct Mesh2d {
    pub image: Option<Image>,
    pub vertices: Vec<MeshVertex>,
    pub indices: Vec<u32>,
    pub blend: BlendMode,
    pub shade: Option<Shade>,
}

/// A mesh corner. `uv` runs 0 to 1 across the whole image. `color`
/// multiplies the image's colour as straight RGBA, 0 to 1: white at full
/// alpha draws it as it is.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct MeshVertex {
    pub pos: [f32; 2],
    pub uv: [f32; 2],
    pub color: [f32; 4],
}

/// An image drawn with every option: turned, scaled, tinted, blended and
/// shaded. [`Sprite::new`] gives the plain defaults.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Sprite {
    pub image: Image,
    /// Source rectangle in image pixels: x, y, width, height.
    pub src: [f32; 4],
    /// Where the origin lands.
    pub x: f32,
    pub y: f32,
    /// The point turned and scaled about, in source pixels from the source
    /// rectangle's top-left.
    pub origin: [f32; 2],
    pub scale: [f32; 2],
    /// Clockwise, in radians.
    pub rotation: f32,
    pub flip_x: bool,
    pub flip_y: bool,
    /// Multiplies the image's colour: 0xFFFFFF leaves it as it is.
    pub tint: u32,
    pub alpha: f32,
    pub blend: BlendMode,
    pub shade: Option<Shade>,
}

impl Sprite {
    /// `src` of `image` with its top-left at (x, y), drawn as it is.
    pub fn new(image: Image, src: [f32; 4], x: f32, y: f32) -> Sprite {
        Sprite {
            image,
            src,
            x,
            y,
            origin: [0.0, 0.0],
            scale: [1.0, 1.0],
            rotation: 0.0,
            flip_x: false,
            flip_y: false,
            tint: 0xFFFFFF,
            alpha: 1.0,
            blend: BlendMode::Normal,
            shade: None,
        }
    }

    /// Turn and scale about the source's centre, placed at (x, y).
    pub fn centered(mut self) -> Sprite {
        self.origin = [self.src[2] / 2.0, self.src[3] / 2.0];
        self
    }
}

/// Where a label's lines sit against its x.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Align {
    #[default]
    Left,
    Center,
    Right,
}

/// A reading shown small above part of a label's text: furigana over kanji,
/// or a gloss over a word.
#[derive(Clone, Debug, PartialEq)]
pub struct Ruby {
    /// The byte range of the label's text it reads.
    pub start: usize,
    pub end: usize,
    pub text: String,
}

/// Text with layout: wrapping, alignment, shrinking to fit, revealing a
/// glyph at a time, and readings above.
#[derive(Clone, Debug, PartialEq)]
pub struct Label {
    pub text: String,
    /// The top of the first line, at the side `align` names.
    pub x: f32,
    pub y: f32,
    pub size: f32,
    /// 0xRRGGBB.
    pub color: u32,
    pub alpha: f32,
    pub align: Align,
    /// Wrap lines longer than this. CJK text breaks between any two
    /// characters; other text between words.
    pub wrap: Option<f32>,
    /// Shrink the text until it fits a box this wide and high, wrapping at
    /// its width.
    pub fit: Option<[f32; 2]>,
    /// Show only this many characters, the last fractional one fading in:
    /// typewriter text.
    pub reveal: Option<f32>,
    pub ruby: Vec<Ruby>,
    /// Line spacing as a multiple of the font's line height.
    pub spacing: f32,
    /// A font from [`Engine::font`]; `None` is the app's.
    pub font: Option<FontId>,
    /// Space added between characters, as a fraction of the size: 0.1 adds
    /// a tenth. Negative draws them closer.
    pub tracking: f32,
    /// Widens the glyphs and their spacing: 1.2 is a fifth wider, below 1
    /// narrower. Heights stay as they are.
    pub stretch: f32,
}

impl Label {
    pub fn new(text: impl Into<String>, x: f32, y: f32, size: f32, color: u32) -> Label {
        Label {
            text: text.into(),
            x,
            y,
            size,
            color,
            alpha: 1.0,
            align: Align::Left,
            wrap: None,
            fit: None,
            reveal: None,
            ruby: Vec::new(),
            spacing: 1.0,
            font: None,
            tracking: 0.0,
            stretch: 1.0,
        }
    }
}

/// Draws between [`Draw::Begin`] and [`Draw::End`] are drawn together into
/// an offscreen layer, then onto what's beneath as one: it fades as a
/// whole without overlaps showing through, a material outlines or blurs the
/// whole silhouette, and a lower resolution makes wide blurs cheap.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Group {
    pub alpha: f32,
    pub blend: BlendMode,
    pub shade: Option<Shade>,
    /// The layer's size against the window: 0.5 draws at half size.
    pub resolution: f32,
    /// Where the group's draws are, as x, y, width and height through the
    /// current view. Only this part is drawn onto what's beneath, and a
    /// material's position runs 0 to 1 across it, so a pattern stays on a
    /// sprite as it moves. `None` is the whole window.
    pub bounds: Option<[f32; 4]>,
}

impl Default for Group {
    fn default() -> Group {
        Group {
            alpha: 1.0,
            blend: BlendMode::Normal,
            shade: None,
            resolution: 1.0,
            bounds: None,
        }
    }
}

/// A camera's view of a 2D world: app point = world point x zoom + offset.
/// [`crate::camera2d::Camera2d`] makes one.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct View2d {
    pub zoom: f32,
    pub offset: [f32; 2],
}

impl Default for View2d {
    fn default() -> View2d {
        View2d {
            zoom: 1.0,
            offset: [0.0, 0.0],
        }
    }
}

impl View2d {
    pub fn apply(&self, x: f32, y: f32) -> (f32, f32) {
        (
            x * self.zoom + self.offset[0],
            y * self.zoom + self.offset[1],
        )
    }
}

/// One thing drawn, in app pixels, y down from the top-left.
pub enum Draw {
    Image {
        image: Image,
        /// Source rectangle in image pixels: x, y, width, height. Drawn at
        /// that size.
        src: [f32; 4],
        /// Top-left corner.
        x: f32,
        y: f32,
        /// Mirrored left-right.
        flip: bool,
        /// 0 (invisible) to 1 (opaque).
        alpha: f32,
    },
    /// A rectangle's outline, one window pixel wide.
    Outline {
        x: f32,
        y: f32,
        w: f32,
        h: f32,
        color: u32,
    },
    /// Text centred on (x, y). `color` is 0xRRGGBB.
    Text {
        text: String,
        x: f32,
        y: f32,
        size: f32,
        color: u32,
    },
    Sprite(Sprite),
    Mesh(Mesh2d),
    /// A filled rectangle with rounded corners, anti-aliased.
    Rect {
        x: f32,
        y: f32,
        w: f32,
        h: f32,
        color: u32,
        alpha: f32,
        radius: f32,
    },
    Line {
        from: [f32; 2],
        to: [f32; 2],
        width: f32,
        color: u32,
        alpha: f32,
    },
    /// A soft drop shadow under a rectangle, blurred by `blur` pixels.
    Shadow {
        x: f32,
        y: f32,
        w: f32,
        h: f32,
        blur: f32,
        color: u32,
        alpha: f32,
    },
    Label(Label),
    /// An image stretched to a box, its corners kept at their size and its
    /// edges stretched one way: panels and buttons at any size.
    NinePatch {
        image: Image,
        /// Source rectangle in image pixels.
        src: [f32; 4],
        /// Left, top, right and bottom borders, in source pixels.
        border: [f32; 4],
        x: f32,
        y: f32,
        w: f32,
        h: f32,
        alpha: f32,
    },
    /// A rectangle shaded from one colour to another, with rounded corners.
    /// `angle` is the way it runs, clockwise from left to right in radians:
    /// a quarter turn runs top to bottom.
    Gradient {
        x: f32,
        y: f32,
        w: f32,
        h: f32,
        /// 0xRRGGBB at the start and the end.
        from: u32,
        to: u32,
        from_alpha: f32,
        to_alpha: f32,
        angle: f32,
        radius: f32,
    },
    /// An icon from [`Engine::icon`], as large as fits the box and centred
    /// in it on whole screen pixels. `color` is 0xRRGGBB, for a mono icon.
    Icon {
        icon: Icon,
        x: f32,
        y: f32,
        w: f32,
        h: f32,
        color: u32,
        alpha: f32,
    },
    /// A box for interfaces: shaded, outlined, with chosen corners round.
    RoundRect(RoundRect),
    /// Cut what follows to x, y, width and height, placed through the
    /// current view; `None` stops cutting. A group drawn while it is set
    /// is cut as a whole, and its draws as well.
    Clip(Option<[f32; 4]>),
    /// Draw what follows through a camera; `None` goes back to app pixels.
    View(Option<View2d>),
    /// Start a [`Group`].
    Begin(Group),
    /// End the innermost group.
    End,
    /// Draw what follows onto another surface, until the next of these or
    /// the frame's end: [`Engine::surface`] adds it. Any open group, camera
    /// and clip end with the surface they were on.
    Surface(SurfaceId),
    /// What another surface shows this frame, drawn into a box here: a
    /// second view inside the main one, such as a map or a mirror. A
    /// surface can't show itself, and the main surface can't be shown.
    Picture {
        surface: SurfaceId,
        x: f32,
        y: f32,
        w: f32,
        h: f32,
        alpha: f32,
    },
}

/// Somewhere a frame is drawn: the window, or a further surface the window
/// was asked to add. Each has its own size in app pixels, so a second
/// screen is laid out to its own shape.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct SurfaceId(pub(crate) u32);

impl SurfaceId {
    /// The window: where a frame's draws go unless told otherwise.
    pub const MAIN: SurfaceId = SurfaceId(0);
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::math::Mat4;
    use crate::scene::{Light, ModelId};

    fn stage() -> Stage<u8> {
        let config = Config {
            title: "test",
            app_id: "stage.test",
            window: (64, 64),
            fit: Fit::Window,
            width: 64.0,
            height: 64.0,
            clear: [0.0; 4],
            filter: Filter::Linear,
            images: "images",
            audio: "audio",
            font: None,
            fallback_fonts: &[],
            volume: 1.0,
            bindings: |map| {
                map.bind_button(0, crate::Button::South);
            },
            quit: &[],
        };
        Stage::new(&config, Vfs::new(), false)
    }

    #[test]
    fn draws_and_scenes_go_to_the_surface_set_until_the_frame_ends() {
        let mut s = stage();
        let second = SurfaceId(1);
        s.surface_sizes.push(Some((40.0, 30.0)));
        s.scene(scene(0.0));
        draw(&mut s, 0);
        s.surface(second);
        s.scene(scene(20.0));
        draw(&mut s, 1);
        assert!(matches!(s.draws[..], [Draw::Surface(id)] if id == second));
        assert_eq!(s.scene_surfaces(), [SurfaceId::MAIN, second]);
        assert_eq!(s.scenes3d().len(), 2);
        assert_eq!(s.surface_size(second), Some((40.0, 30.0)));
        assert_eq!(s.surface_size(SurfaceId(2)), None);
        s.clear_draws();
        // The window's scene is the one a frame without any reuses.
        draw(&mut s, 2);
        assert_eq!(s.scene_surfaces(), [SurfaceId::MAIN]);
        assert_eq!(s.scenes3d()[0].0.viewport, scene(0.0).viewport);
        s.scene(scene(5.0));
        assert_eq!(s.scene_surfaces(), [SurfaceId::MAIN], "back on the window");
    }

    #[test]
    fn a_players_rebind_leaves_the_others_alone() {
        use crate::input::{Family, InputEvent, PadEvent};
        let mut s = stage();
        s.players[0].pad = PadChoice::Slot(0);
        let two = s.add_player(PadChoice::Slot(1));
        let theirs = s.bindings(two).unwrap();
        theirs.clear(0);
        theirs.bind_button(0, crate::Button::East);
        for slot in 0..2 {
            s.devices.apply(&InputEvent::Pad(PadEvent::Connected {
                slot,
                name: "p".into(),
                family: Family::Xbox,
                motion: false,
            }));
            s.devices.apply(&InputEvent::Pad(PadEvent::Button {
                slot,
                button: crate::Button::East,
                down: true,
            }));
        }
        assert_eq!(s.action(0, 0), State::Off);
        assert_eq!(s.action(two, 0), State::New);
        assert_eq!(s.action(7, 0), State::Off, "no such player");
        assert!(s.bindings(7).is_none());
        assert_eq!(s.defaults.sources(0).count(), 1);
    }

    fn scene(x: f32) -> Scene3d {
        Scene3d {
            camera: crate::camera::Camera::default(),
            light: Light::default(),
            viewport: Some([x, 0.0, 10.0, 10.0]),
        }
    }

    fn draw(s: &mut Stage<u8>, n: usize) {
        s.draw3d(Instance::new(ModelId(n), Mat4::IDENTITY));
    }

    #[test]
    fn each_scene_holds_the_draws_after_it() {
        let mut s = stage();
        draw(&mut s, 0);
        s.scene(scene(0.0));
        draw(&mut s, 1);
        s.scene(scene(20.0));
        draw(&mut s, 2);
        draw(&mut s, 3);
        let got: Vec<_> = s
            .scenes3d()
            .iter()
            .map(|(sc, d)| {
                (
                    sc.viewport.unwrap()[0],
                    d.iter().map(|i| i.model.0).collect::<Vec<_>>(),
                )
            })
            .collect();
        // Draws before the first scene are the first scene's.
        assert_eq!(got, vec![(0.0, vec![0, 1]), (20.0, vec![2, 3])]);
    }

    #[test]
    fn a_frame_without_a_scene_uses_the_last() {
        let mut s = stage();
        s.scene(scene(5.0));
        draw(&mut s, 0);
        s.clear_draws();
        assert!(s.scenes3d().is_empty(), "nothing drawn, nothing to show");
        draw(&mut s, 1);
        let got = s.scenes3d();
        assert_eq!(got.len(), 1);
        assert_eq!(got[0].0.viewport.unwrap()[0], 5.0);
    }
}
