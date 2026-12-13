//! What an app sees of the engine: its [`Config`], the [`Engine`] trait its
//! code is written against, and [`Stage`], the engine's state that
//! implements it.

use std::collections::HashMap;
use std::hash::Hash;
use std::sync::Arc;
use std::time::Duration;

use crate::audio::{Audio, Bus, Play, SoundHandle, SoundSource};
use crate::clock::{self, GameClock};
use crate::images::{Image, ImageOptions, ImageStats, Images};
use crate::input::{DeviceState, InputMap, Key, MouseButton, PadChoice, Player, State};
use crate::model::Model;
use crate::scene::{Instance, ModelId, Scene3d};
use crate::vfs::Vfs;

/// What makes one app different from another, to the engine. `A` is the
/// app's action type: what its input means, such as jump or pause.
pub struct Config<A: 'static> {
    /// The window's title, and the app id the platform knows it by. The id
    /// also names the app's save folder.
    pub title: &'static str,
    pub app_id: &'static str,
    /// The window's size when it opens, in logical pixels.
    pub window: (u32, u32),
    /// The app's own resolution: scaled to fit the window, letterboxed.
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
    /// The default bindings of the app's actions. Players can rebind them
    /// through [`Stage::input`].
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
    /// The mouse in app pixels.
    fn pointer(&self) -> Pointer {
        let m = &self.devices().mouse;
        Pointer {
            x: m.x,
            y: m.y,
            down: m.down(MouseButton::Left),
            released: m.released(MouseButton::Left),
        }
    }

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
    /// Images ready to draw, and asked for: a loading screen is done when
    /// they match.
    fn loading(&self) -> (usize, usize);
    /// Image loading's running totals, to time a loading screen.
    fn image_stats(&self) -> ImageStats;
    /// An image's width and height in pixels, once ready to draw.
    fn image_size(&self, image: Image) -> Option<(u32, u32)>;
    /// Add to this frame's drawing.
    fn draw(&mut self, draw: Draw);
    /// Play a sound from the audio folder on the effects bus.
    fn sound(&mut self, name: &str) -> Result<(), String> {
        self.play(name, Play::default()).map(|_| ())
    }
    /// Play a sound with a bus, volume, pan, rate or looping: the handle
    /// stops it or changes its volume.
    fn play(&mut self, name: &str, opts: Play) -> Result<SoundHandle, String>;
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
    /// Load a material: a SPIR-V fragment shader in the app's files (see
    /// `shaders/blur.frag` for what it's given). Once per name.
    fn material(&mut self, name: &str) -> Result<Material, String>;
    /// Full-screen effects run over each frame in order, until replaced.
    fn set_post(&mut self, effects: Vec<Shade>);

    /// Load a glTF model (`.glb`, or `.gltf` with its files beside it) from
    /// the app's files, once per name.
    fn model(&mut self, name: &str) -> Result<ModelId, String>;
    /// Add a model the app built, such as a [`crate::scene::solid`] shape.
    fn add_model(&mut self, model: Model) -> ModelId;
    /// A model's data: its skeletons and clips, for an
    /// [`Animator`](crate::model::Animator).
    fn model_data(&self, id: ModelId) -> Option<Arc<Model>>;
    /// The camera and light for this frame's 3D draws.
    fn scene(&mut self, scene: Scene3d);
    /// Add a model to this frame's 3D drawing.
    fn draw3d(&mut self, instance: Instance);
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
    /// The app's bindings: rebind here, or save and load them as text.
    pub input: InputMap<A>,
    /// Who reads which devices. One player reading everything by default;
    /// a local multiplayer game assigns each a pad.
    pub players: Vec<Player>,
    /// Game time, which the app may pause.
    pub clock: GameClock,
    /// What the app drew this frame, in order. The app's loop clears it
    /// before drawing a frame.
    pub draws: Vec<Draw>,
    /// Materials by name, and the shaders not yet given to the renderer.
    materials: HashMap<String, Material>,
    pub(crate) shaders: Vec<Vec<u8>>,
    /// Effects over the whole frame.
    pub(crate) post: Vec<Shade>,
    /// Models by the order they were added, and loaded ones by name.
    pub(crate) models: Vec<Arc<Model>>,
    model_names: HashMap<String, ModelId>,
    pub(crate) scene: Option<Scene3d>,
    /// This frame's 3D draws; cleared with the 2D ones.
    pub draws3d: Vec<Instance>,
    /// Rumble asked for this frame: pad slot, strong, weak, seconds.
    pub(crate) rumbles: Vec<(usize, f32, f32, f32)>,
    /// Which slots the app wants motion from.
    pub(crate) motion: [bool; crate::input::MAX_PADS],
    pub(crate) status: Option<Status>,
    pub(crate) quit: bool,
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
        let mut input = InputMap::new();
        (config.bindings)(&mut input);
        Stage {
            images: Images::new(vfs.clone(), config.images),
            audio: sound.then(|| Audio::new(config.volume)),
            audio_dir: config.audio.trim_matches('/').to_string(),
            vfs,
            devices: DeviceState::default(),
            input,
            players: vec![Player::default()],
            clock: GameClock::new(),
            draws: Vec::new(),
            materials: HashMap::new(),
            shaders: Vec::new(),
            post: Vec::new(),
            models: Vec::new(),
            model_names: HashMap::new(),
            scene: None,
            draws3d: Vec::new(),
            rumbles: Vec::new(),
            motion: [false; crate::input::MAX_PADS],
            status: None,
            quit: false,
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

    /// Start a frame's drawing over.
    pub fn clear_draws(&mut self) {
        self.draws.clear();
        self.draws3d.clear();
    }

    /// Forget this tick's presses and releases: each reaches one tick. The
    /// app's loop calls it after every tick.
    pub fn end_tick(&mut self) {
        self.devices.end_tick();
    }

    fn player(&self, player: usize) -> Player {
        self.players.get(player).copied().unwrap_or(Player {
            keyboard: false,
            mouse: false,
            pad: PadChoice::None,
        })
    }

    /// The pad slots a player reads.
    fn slots(&self, player: usize) -> std::ops::Range<usize> {
        match self.player(player).pad {
            PadChoice::None => 0..0,
            PadChoice::Any => 0..crate::input::MAX_PADS,
            PadChoice::Slot(s) => s..s + 1,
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

impl<A: Copy + Eq + Hash> Engine<A> for Stage<A> {
    fn action(&self, player: usize, action: A) -> State {
        self.input
            .state(action, &self.devices, &self.player(player))
    }

    fn stick(&self, player: usize, action: A) -> [f32; 2] {
        self.input
            .stick(action, &self.devices, &self.player(player))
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

    fn loading(&self) -> (usize, usize) {
        self.images.progress()
    }

    fn image_stats(&self) -> ImageStats {
        self.images.stats()
    }

    fn image_size(&self, image: Image) -> Option<(u32, u32)> {
        self.images.size(image)
    }

    fn draw(&mut self, draw: Draw) {
        self.draws.push(draw);
    }

    fn play(&mut self, name: &str, opts: Play) -> Result<SoundHandle, String> {
        let path = self.audio_path(name);
        let Some(audio) = &mut self.audio else {
            return Ok(SoundHandle::default());
        };
        // Decoded sounds are kept by name; only a first play reads the
        // file, on the decode thread. A missing file still fails here.
        let source = if audio.is_loaded(name) {
            SoundSource::Bytes(Arc::from([]))
        } else if self.vfs.exists(&path) {
            SoundSource::File(self.vfs.clone(), path)
        } else {
            return Err(format!("{path}: not found"));
        };
        Ok(audio.play(name, source, opts))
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

    fn set_post(&mut self, effects: Vec<Shade>) {
        self.post = effects;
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
        self.models.push(Arc::new(model));
        ModelId(self.models.len() - 1)
    }

    fn model_data(&self, id: ModelId) -> Option<Arc<Model>> {
        self.models.get(id.0).cloned()
    }

    fn scene(&mut self, scene: Scene3d) {
        self.scene = Some(scene);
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

/// The mouse in app pixels, y down. `released`: the left button came up
/// this tick.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Pointer {
    pub x: f32,
    pub y: f32,
    pub down: bool,
    pub released: bool,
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
#[derive(Clone, Debug, PartialEq)]
pub struct Mesh2d {
    pub image: Image,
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
}

impl Default for Group {
    fn default() -> Group {
        Group {
            alpha: 1.0,
            blend: BlendMode::Normal,
            shade: None,
            resolution: 1.0,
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
    /// Draw what follows through a camera; `None` goes back to app pixels.
    View(Option<View2d>),
    /// Start a [`Group`].
    Begin(Group),
    /// End the innermost group.
    End,
}
