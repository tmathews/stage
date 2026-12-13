//! Sound effects and music through a real-time mixer.
//!
//! [`Audio`] is the control side, called from the frame path. It never
//! blocks: the output device opens on a thread of its own, sounds decode on a
//! worker thread, music streams from a thread per track, and commands reach
//! the [`Mixer`] through a lock-free ring. Sounds come in as bytes, or as a
//! file those threads read, so a large file never stalls the frame.
//!
//! Every voice plays through a [`Bus`]: its own volume, then the bus's, then
//! the master volume. Volume changes ramp so they don't click.

mod decode;
mod device;
mod mixer;
#[cfg(test)]
mod tests;

use std::collections::HashMap;
use std::sync::{mpsc, Arc, Condvar, Mutex, OnceLock};

use rtrb::{Consumer, Producer, RingBuffer};

use crate::vfs::Vfs;

pub use mixer::Mixer;
use mixer::{Cmd, Garbage};

/// A group of voices sharing a volume. Every bus feeds [`Bus::Master`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Bus {
    /// Straight to the output, under the master volume only.
    Master = 0,
    /// Where music plays.
    Music = 1,
    /// Sound effects; where sounds play unless asked otherwise.
    Effects = 2,
    /// Speech.
    Voice = 3,
}

/// How to play a sound.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Play {
    pub bus: Bus,
    /// Gain: 1.0 as mastered.
    pub volume: f32,
    /// Balance from -1.0 (left only) through 0.0 (both) to 1.0 (right only).
    pub pan: f32,
    /// Playback speed, which also shifts pitch: 2.0 is an octave up.
    pub rate: f32,
    /// Repeat until stopped.
    pub looped: bool,
}

impl Default for Play {
    fn default() -> Play {
        Play {
            bus: Bus::Effects,
            volume: 1.0,
            pan: 0.0,
            rate: 1.0,
            looped: false,
        }
    }
}

/// One playing sound, to stop or change its volume. A handle to a sound that
/// has finished does nothing.
/// The default handle names no sound, as a silent run returns.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct SoundHandle(u64);

/// A decoded sound: interleaved stereo at the output rate, set once decoding
/// ends. A sound that failed to decode is empty.
type Clip = OnceLock<Box<[f32]>>;

/// The output rate, known once the device opens. Decoding waits on it.
#[derive(Clone, Default)]
struct Rate(Arc<(Mutex<Option<u32>>, Condvar)>);

impl Rate {
    fn set(&self, rate: u32) {
        *self.0 .0.lock().unwrap() = Some(rate);
        self.0 .1.notify_all();
    }

    fn wait(&self) -> u32 {
        let mut rate = self.0 .0.lock().unwrap();
        loop {
            if let Some(r) = *rate {
                return r;
            }
            rate = self.0 .1.wait(rate).unwrap();
        }
    }
}

/// Where a sound's bytes come from.
pub enum SoundSource {
    Bytes(Arc<[u8]>),
    /// A file, read by the thread that decodes it.
    File(Arc<Vfs>, String),
}

impl SoundSource {
    fn read(self) -> Result<Arc<[u8]>, String> {
        match self {
            SoundSource::Bytes(b) => Ok(b),
            SoundSource::File(vfs, path) => vfs.read(&path).map(Arc::from),
        }
    }
}

impl From<Arc<[u8]>> for SoundSource {
    fn from(bytes: Arc<[u8]>) -> SoundSource {
        SoundSource::Bytes(bytes)
    }
}

impl From<Vec<u8>> for SoundSource {
    fn from(bytes: Vec<u8>) -> SoundSource {
        SoundSource::Bytes(bytes.into())
    }
}

struct Job {
    name: String,
    source: SoundSource,
    clip: Arc<Clip>,
}

/// Samples of music buffered ahead of the mixer: over a second at 48 kHz.
const MUSIC_RING: usize = 1 << 17;

/// The control side of the audio system.
pub struct Audio {
    cmds: Producer<Cmd>,
    /// Freed here only when offline; otherwise the device thread frees it.
    garbage: Option<Consumer<Garbage>>,
    rate: Rate,
    jobs: mpsc::Sender<Job>,
    sounds: HashMap<String, Arc<Clip>>,
    next_id: u64,
    /// The track playing, so asking for it again does nothing.
    music: Option<String>,
    paused: bool,
    /// Dropping it stops the device thread.
    _quit: Option<mpsc::Sender<()>>,
}

impl Audio {
    /// Start audio on the default output device. `volume` is the master
    /// volume: 1.0 as mastered. Without a device everything still works but
    /// is silent.
    pub fn new(volume: f32) -> Audio {
        let (cmds, cmds_out) = RingBuffer::new(mixer::COMMANDS);
        let rate = Rate::default();
        let (quit, quit_rx) = mpsc::channel();
        device::spawn(
            volume,
            cmds_out,
            RingBuffer::new(mixer::GARBAGE),
            rate.clone(),
            quit_rx,
        );
        Audio::control(cmds, None, rate, Some(quit))
    }

    /// Audio with no device: the caller renders by calling
    /// [`Mixer::process`] at `rate` frames per second.
    pub fn offline(rate: u32, volume: f32) -> (Audio, Mixer) {
        let (cmds, cmds_out) = RingBuffer::new(mixer::COMMANDS);
        let (garbage_in, garbage_out) = RingBuffer::new(mixer::GARBAGE);
        let mixer = Mixer::new(rate, volume, cmds_out, garbage_in);
        let cell = Rate::default();
        cell.set(rate);
        (Audio::control(cmds, Some(garbage_out), cell, None), mixer)
    }

    fn control(
        cmds: Producer<Cmd>,
        garbage: Option<Consumer<Garbage>>,
        rate: Rate,
        quit: Option<mpsc::Sender<()>>,
    ) -> Audio {
        let (jobs, jobs_rx) = mpsc::channel::<Job>();
        let worker_rate = rate.clone();
        let spawned = std::thread::Builder::new()
            .name("audio-decode".into())
            .spawn(move || {
                for job in jobs_rx {
                    let rate = worker_rate.wait();
                    let data = job.source.read();
                    let data = data.and_then(|b| decode::decode(&job.name, b, rate));
                    let data = data.unwrap_or_else(|e| {
                        crate::log_w!("Audio", "{e}");
                        Box::default()
                    });
                    let _ = job.clip.set(data);
                }
            });
        if let Err(e) = spawned {
            crate::log_w!("Audio", "no decode thread: {e}");
        }
        Audio {
            cmds,
            garbage,
            rate,
            jobs,
            sounds: HashMap::new(),
            next_id: 0,
            music: None,
            paused: false,
            _quit: quit,
        }
    }

    /// Decode a sound ahead of playing it. Sounds are cached by name, so
    /// `source` is ignored once `name` is known.
    pub fn load(&mut self, name: &str, source: impl Into<SoundSource>) {
        self.clip(name, source.into());
    }

    /// Whether `name` has decoded and can start without delay.
    pub fn is_loaded(&self, name: &str) -> bool {
        self.sounds
            .get(name)
            .and_then(|c| c.get())
            .is_some_and(|d| !d.is_empty())
    }

    /// Forget a decoded sound; voices playing it play on.
    pub fn unload(&mut self, name: &str) {
        self.sounds.remove(name);
    }

    /// Play a sound, decoding it first if `name` is new. A sound asked for
    /// before it has decoded starts once it has.
    pub fn play(&mut self, name: &str, source: impl Into<SoundSource>, opts: Play) -> SoundHandle {
        let clip = self.clip(name, source.into());
        self.next_id += 1;
        let id = self.next_id;
        self.send(Cmd::Play { id, clip, opts });
        SoundHandle(id)
    }

    /// Stop a sound, fading it out over `fade` seconds.
    pub fn stop(&mut self, sound: SoundHandle, fade: f32) {
        self.send(Cmd::Stop { id: sound.0, fade });
    }

    /// Move a sound's volume to `volume` over `fade` seconds.
    pub fn set_sound_volume(&mut self, sound: SoundHandle, volume: f32, fade: f32) {
        self.send(Cmd::Volume {
            id: sound.0,
            volume,
            fade,
        });
    }

    /// Set a bus's volume: 1.0 as mastered.
    pub fn set_volume(&mut self, bus: Bus, volume: f32) {
        self.send(Cmd::Bus { bus, volume });
    }

    /// Stream a track on the music bus, looping, crossfading over `fade`
    /// seconds from the track playing. Asking for the track already playing
    /// does nothing.
    pub fn play_music(&mut self, name: &str, source: impl Into<SoundSource>, fade: f32) {
        let source = source.into();
        if self.music.as_deref() == Some(name) {
            return;
        }
        self.music = Some(name.to_string());
        let (ring, ring_out) = RingBuffer::new(MUSIC_RING);
        let rate = self.rate.clone();
        let track = name.to_string();
        let spawned = std::thread::Builder::new()
            .name("audio-music".into())
            .spawn(move || match source.read() {
                Ok(bytes) => decode::stream(&track, bytes, rate.wait(), ring),
                Err(e) => crate::log_w!("Audio", "{e}"),
            });
        if let Err(e) = spawned {
            return crate::log_w!("Audio", "no music thread: {e}");
        }
        self.send(Cmd::Music {
            ring: ring_out,
            fade,
        });
    }

    /// Fade the music out over `fade` seconds.
    pub fn fade_out_music(&mut self, fade: f32) {
        self.music = None;
        self.send(Cmd::StopMusic { fade });
    }

    /// Pause everything, fades included, until [`Audio::resume`].
    pub fn pause(&mut self) {
        if !self.paused {
            self.paused = true;
            self.send(Cmd::Pause(true));
        }
    }

    /// Carry on from [`Audio::pause`].
    pub fn resume(&mut self) {
        if self.paused {
            self.paused = false;
            self.send(Cmd::Pause(false));
        }
    }

    /// Pause what plays on `bus` where it is, fades included; the master
    /// bus pauses everything. Apart from [`Audio::pause`]: resuming one
    /// leaves the other as it is.
    pub fn pause_bus(&mut self, bus: Bus, paused: bool) {
        self.send(Cmd::PauseBus { bus, paused });
    }

    /// Whether [`Audio::pause`] is in effect.
    pub fn is_paused(&self) -> bool {
        self.paused
    }

    /// The music track playing or fading in, by name.
    pub fn music(&self) -> Option<&str> {
        self.music.as_deref()
    }

    fn clip(&mut self, name: &str, source: SoundSource) -> Arc<Clip> {
        if let Some(clip) = self.sounds.get(name) {
            return clip.clone();
        }
        let clip = Arc::new(Clip::new());
        let job = Job {
            name: name.to_string(),
            source,
            clip: clip.clone(),
        };
        if self.jobs.send(job).is_err() {
            let _ = clip.set(Box::default());
        }
        self.sounds.insert(name.to_string(), clip.clone());
        clip
    }

    fn send(&mut self, cmd: Cmd) {
        if let Some(garbage) = &mut self.garbage {
            while garbage.pop().is_ok() {}
        }
        // An abandoned ring means no device: stay silent quietly.
        if self.cmds.push(cmd).is_err() && !self.cmds.is_abandoned() {
            crate::log_w!("Audio", "command queue full");
        }
    }
}
