//! What an app sees of the engine: its [`Config`], the [`Engine`] trait its
//! code is written against, and [`Stage`], the engine's state that
//! implements it.

use std::hash::Hash;
use std::sync::Arc;
use std::time::Duration;

use crate::audio::{Audio, Bus, Play, SoundHandle};
use crate::clock::{self, GameClock};
use crate::images::{Image, Images};
use crate::input::{DeviceState, InputMap, Key, MouseButton, PadChoice, Player, State};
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
    /// Scales every sound: 1.0 as mastered.
    pub volume: f32,
    /// An environment variable that, when set, turns sound off.
    pub mute_env: &'static str,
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

    /// Load an image from the images folder now, once per name.
    fn image(&mut self, name: &str) -> Result<Image, String>;
    /// Queue an image to load in the background; it draws as nothing until
    /// ready. For a level's art behind a loading screen.
    fn preload(&mut self, name: &str) -> Image;
    /// Images ready, and asked for.
    fn loading(&self) -> (usize, usize);
    /// An image's width and height in pixels, once loaded.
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
    /// Rumble asked for this frame: pad slot, strong, weak, seconds.
    pub(crate) rumbles: Vec<(usize, f32, f32, f32)>,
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
            rumbles: Vec::new(),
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
        let slots = match self.player(player).pad {
            PadChoice::None => 0..0,
            PadChoice::Any => 0..crate::input::MAX_PADS,
            PadChoice::Slot(s) => s..s + 1,
        };
        for slot in slots {
            if self.devices.pads.get(slot).is_some_and(|p| p.connected) {
                self.rumbles.push((slot, strong, weak, seconds));
            }
        }
    }

    fn image(&mut self, name: &str) -> Result<Image, String> {
        self.images.load(name)
    }

    fn preload(&mut self, name: &str) -> Image {
        self.images.preload(name)
    }

    fn loading(&self) -> (usize, usize) {
        self.images.progress()
    }

    fn image_size(&self, image: Image) -> Option<(u32, u32)> {
        self.images.get(image).map(|b| (b.width, b.height))
    }

    fn draw(&mut self, draw: Draw) {
        self.draws.push(draw);
    }

    fn play(&mut self, name: &str, opts: Play) -> Result<SoundHandle, String> {
        let path = self.audio_path(name);
        let Some(audio) = &mut self.audio else {
            return Ok(SoundHandle::default());
        };
        // Decoded sounds are kept by name; only a first play reads the file.
        let bytes: Arc<[u8]> = if audio.is_loaded(name) {
            Arc::from([])
        } else {
            self.vfs.read(&path)?.into()
        };
        Ok(audio.play(name, bytes, opts))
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
        let bytes = self.vfs.read(&path)?;
        audio.play_music(name, bytes.into(), fade);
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
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub enum Filter {
    #[default]
    Linear,
    Nearest,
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
}
