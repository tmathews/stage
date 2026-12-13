//! What an app sees of the engine: its [`Config`], the [`Engine`] trait its
//! code is written against, and [`Stage`], the engine's state that
//! implements it.

use std::collections::HashSet;
use std::hash::Hash;
use std::path::Path;
use std::time::{Duration, Instant};

use crate::audio::Audio;
use crate::images::{Image, Images};
use crate::render2d::Filter;

/// What makes one app different from another, to the engine.
pub struct Config<K: 'static> {
    /// The window's title, and the app id the compositor knows it by.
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
    /// Directories under the assets directory.
    pub images: &'static str,
    pub audio: &'static str,
    /// A font under the assets directory for [`Draw::Text`]; the engine's
    /// bold face if none.
    pub font: Option<&'static str>,
    /// Scales every sound: 1.0 as mastered.
    pub volume: f32,
    /// An environment variable that, when set, turns sound off.
    pub mute_env: &'static str,
    /// The app's keys, from keyboard keysyms (see [`crate::keysyms`]).
    pub key_for: fn(u32) -> Option<K>,
    /// Keys that close the app.
    pub quit: &'static [u32],
}

/// The engine's services, as app code sees them. Writing app code
/// against this, rather than [`Stage`], lets it run on another
/// implementation, such as a recording one in a test.
pub trait Engine<K> {
    /// Whether a key is held.
    fn key_down(&self, key: K) -> bool;
    /// Whether a key went down since the previous tick.
    fn key_pressed(&self, key: K) -> bool;
    /// The mouse in app pixels.
    fn pointer(&self) -> Pointer;
    /// Load an image from the images directory, once per name.
    fn image(&mut self, name: &str) -> Result<Image, String>;
    /// An image's width and height in pixels.
    fn image_size(&self, image: Image) -> (u32, u32);
    /// Add to this frame's drawing.
    fn draw(&mut self, draw: Draw);
    /// Play a sound from the audio directory.
    fn sound(&mut self, name: &str) -> Result<(), String>;
    /// Loop music from the audio directory, replacing what's playing.
    fn music(&mut self, name: &str) -> Result<(), String>;
    fn stop_music(&mut self);
    /// A random int with min <= n < max.
    fn random(&mut self, min: i64, max: i64) -> i64;
    /// Show a line over the app, in the window's corner, or clear it.
    fn status(&mut self, status: Option<Status>);
    /// Ask the app's loop to end: [`crate::Window::poll`] returns false.
    fn quit(&mut self);
}

/// Measures each frame's elapsed time, for an app that scales its motion
/// and timers by it.
pub struct Clock {
    last: Option<Instant>,
}

impl Clock {
    /// After a stall, such as a dragged window, step this far at most so
    /// the app doesn't leap.
    const MAX_DT: f32 = 0.1;

    pub fn new() -> Clock {
        Clock { last: None }
    }

    /// Seconds since the previous call, at most a tenth of a second. The
    /// first call returns 0.
    pub fn dt(&mut self) -> f32 {
        let now = Instant::now();
        let dt = self
            .last
            .map_or(0.0, |t| now.duration_since(t).as_secs_f32());
        self.last = Some(now);
        dt.min(Self::MAX_DT)
    }
}

impl Default for Clock {
    fn default() -> Clock {
        Clock::new()
    }
}

/// Counts the fixed-length ticks a frame owes, so an app runs at the same
/// speed however fast the display is.
pub struct FixedStep {
    step: f64,
    pending: f64,
    last: Option<Instant>,
}

impl FixedStep {
    /// After a stall, catch up at most this many ticks rather than racing.
    const MAX_TICKS: u32 = 5;

    pub fn hz(rate: f64) -> FixedStep {
        FixedStep {
            step: 1.0 / rate,
            pending: 0.0,
            last: None,
        }
    }

    /// How many ticks the time since the previous call holds. The first
    /// call returns 0.
    pub fn ticks(&mut self) -> u32 {
        let now = Instant::now();
        let elapsed = self
            .last
            .map_or(0.0, |t| now.duration_since(t).as_secs_f64());
        self.last = Some(now);
        self.pending = (self.pending + elapsed).min(self.step * Self::MAX_TICKS as f64);
        let n = (self.pending / self.step) as u32;
        self.pending -= n as f64 * self.step;
        n
    }
}

/// The engine's state: images, sound, input and this frame's draws. It
/// needs no window, so a test can run an app on it headless.
pub struct Stage<K> {
    pub images: Images,
    /// `None` runs silently: headless tests, or the app's mute variable.
    pub audio: Option<Audio>,
    pub keys: Keys<K>,
    pub pointer: Pointer,
    /// What the app drew this frame, in order. The app's loop clears it
    /// before drawing a frame.
    pub draws: Vec<Draw>,
    /// Every key pressed since the previous frame, as keysyms, including
    /// keys the app doesn't map.
    pub(crate) presses: Vec<u32>,
    pub(crate) status: Option<Status>,
    pub(crate) quit: bool,
    rng: u64,
}

impl<K: Copy + Eq + Hash> Stage<K> {
    /// `assets` holds the config's image and audio directories. `sound`
    /// false runs silently.
    pub fn new(config: &Config<K>, assets: &Path, sound: bool) -> Stage<K> {
        let seed = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0x9E37_79B9_7F4A_7C15, |d| d.as_nanos() as u64);
        Stage {
            images: Images::new(assets.join(config.images)),
            audio: sound.then(|| Audio::new(assets.join(config.audio), config.volume)),
            keys: Keys::default(),
            pointer: Pointer::default(),
            draws: Vec::new(),
            presses: Vec::new(),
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

    /// Every key pressed since the previous frame, as keysyms, including
    /// keys the app doesn't map: for keys outside the app, like a restart.
    pub fn presses(&self) -> &[u32] {
        &self.presses
    }

    /// Start a frame's drawing over.
    pub fn clear_draws(&mut self) {
        self.draws.clear();
    }

    /// Forget this tick's presses and releases: each reaches one tick. The
    /// app's loop calls it after every tick.
    pub fn end_tick(&mut self) {
        self.keys.pressed.clear();
        self.pointer.released = false;
    }
}

impl<K: Copy + Eq + Hash> Engine<K> for Stage<K> {
    fn key_down(&self, key: K) -> bool {
        self.keys.is_down(key)
    }

    fn key_pressed(&self, key: K) -> bool {
        self.keys.was_pressed(key)
    }

    fn pointer(&self) -> Pointer {
        self.pointer
    }

    fn image(&mut self, name: &str) -> Result<Image, String> {
        self.images.load(name)
    }

    fn image_size(&self, image: Image) -> (u32, u32) {
        let bitmap = self.images.get(image);
        (bitmap.width, bitmap.height)
    }

    fn draw(&mut self, draw: Draw) {
        self.draws.push(draw);
    }

    fn sound(&mut self, name: &str) -> Result<(), String> {
        match &mut self.audio {
            Some(audio) => audio.sound(name),
            None => Ok(()),
        }
    }

    fn music(&mut self, name: &str) -> Result<(), String> {
        match &mut self.audio {
            Some(audio) => audio.music(name),
            None => Ok(()),
        }
    }

    fn stop_music(&mut self) {
        if let Some(audio) = &mut self.audio {
            audio.stop_music();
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
    /// When it goes away; `None` stays until replaced.
    pub until: Option<Instant>,
}

impl Status {
    /// A note that goes away after a few seconds.
    pub fn info(text: impl Into<String>) -> Option<Status> {
        Some(Status {
            text: text.into(),
            error: false,
            until: Some(Instant::now() + Duration::from_secs(3)),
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

/// The app's keys, as of this tick.
pub struct Keys<K> {
    held: HashSet<K>,
    pressed: HashSet<K>,
}

impl<K> Default for Keys<K> {
    fn default() -> Self {
        Keys {
            held: HashSet::new(),
            pressed: HashSet::new(),
        }
    }
}

impl<K: Copy + Eq + Hash> Keys<K> {
    pub fn key_down(&mut self, key: K) {
        // Repeats arrive as presses of a key already held.
        if self.held.insert(key) {
            self.pressed.insert(key);
        }
    }

    pub fn key_up(&mut self, key: K) {
        self.held.remove(&key);
    }

    /// Whether a key is held.
    pub fn is_down(&self, key: K) -> bool {
        self.held.contains(&key)
    }

    /// Whether a key went down since the previous tick.
    pub fn was_pressed(&self, key: K) -> bool {
        self.pressed.contains(&key)
    }
}

/// The mouse in app pixels, y down. `released`: the button came up since
/// the previous tick.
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
