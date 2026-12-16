//! Sound effects and music through a real-time mixer.
//!
//! [`Audio`] is the control side, called from the frame path. It never
//! blocks: the output device opens on a thread of its own, sounds decode on a
//! worker thread, music streams from a thread per track, and commands reach
//! the [`Mixer`] through a lock-free ring. Sounds come in as bytes, or as a
//! file those threads read, so a large file never stalls the frame.
//!
//! Every voice plays through a [`Bus`]: its own volume, then the bus's, then
//! the master volume. A playing sound's volume, balance and speed can each
//! change, and every change ramps so it doesn't click.
//!
//! A sound can have a place in the world ([`Emitter`]) heard by a
//! [`Listener`]. That is worked out here, on the control side, as gains and
//! a speed the mixer is told: the mixer itself knows nothing of places. An
//! app can also make its own sound, as samples played by name or as a
//! stream it feeds through a [`SoundWriter`].

mod decode;
mod device;
mod mixer;
mod space;
#[cfg(test)]
mod tests;

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{mpsc, Arc, Condvar, Mutex, OnceLock};
use std::time::Duration;

use rtrb::{Consumer, Producer, RingBuffer};

use crate::clock;
use crate::vfs::Vfs;

pub use mixer::Mixer;
pub use space::{Emitter, Listener, SPEED_OF_SOUND};

use crate::math::Vec3;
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

    fn get(&self) -> Option<u32> {
        *self.0 .0.lock().unwrap()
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
    /// Samples the app made: `channels` interleaved, at `rate` a second.
    Samples {
        rate: u32,
        channels: u16,
        data: Arc<[f32]>,
    },
}

impl SoundSource {
    fn read(self) -> Result<Arc<[u8]>, String> {
        match self {
            SoundSource::Bytes(b) => Ok(b),
            SoundSource::File(vfs, path) => vfs.read(&path).map(Arc::from),
            SoundSource::Samples { .. } => Err("samples are not a file to decode".into()),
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
    /// The placed sounds that ended, from the mixer.
    ended: Consumer<u64>,
    /// Sounds with a place in the world, heard afresh every tick.
    placed: HashMap<u64, Placed>,
    listener: Listener,
    /// How fast sound travels, in the world's units a second: what a
    /// moving sound's pitch shifts by. Zero leaves pitch alone.
    pub speed_of_sound: f32,
    /// Dropping it stops the device thread.
    _quit: Option<mpsc::Sender<()>>,
}

/// A sound with a place: where it is, and how it plays before its place
/// is heard.
struct Placed {
    emitter: Emitter,
    rate: f32,
}

/// The app's end of a stream of samples it makes itself: a synthesiser, a
/// voice from the network, a video's sound. What it writes plays on the
/// stream's bus. Dropping it ends the stream once what was written has
/// played.
///
/// The app writes at the rate and channel count it named, and the writer
/// turns that into the output's here, on the app's thread, so the mixer
/// only ever plays what is ready for it.
pub struct SoundWriter {
    to: Sink,
    /// The app's samples: frames a second, and one channel or two.
    from: u32,
    channels: usize,
    /// The last frame taken and how far past it the output has got, as a
    /// part of the way to the next: what joins one write to the following.
    prev: Option<[f32; 2]>,
    t: f64,
    /// Frames of the app's taken so far.
    taken: u64,
}

/// Where a writer's samples go.
enum Sink {
    /// To the mixer, at the output's rate once that is known.
    Mixer {
        ring: Producer<f32>,
        rate: Rate,
        /// Read by the mixer: the stream is held while set.
        held: Arc<AtomicBool>,
    },
    /// Nowhere, with sound off: taken at the pace they would have played,
    /// so an app that keeps time by its sound behaves the same.
    Silent {
        queued: f64,
        since: Duration,
        held: bool,
        /// The clock it plays by: the app's, so it stops while the window
        /// is hidden as sound does, and a headless run steps it.
        now: fn() -> Duration,
    },
}

/// How much sound a silent writer holds before it is full, in seconds.
const SILENT_QUEUE: f64 = 1.0;

impl SoundWriter {
    /// A writer that plays nothing: what a stream is with sound off.
    pub fn silent(rate: u32, channels: u16) -> SoundWriter {
        SoundWriter::silent_by(rate, channels, clock::now)
    }

    /// A silent writer that plays by `now`.
    fn silent_by(rate: u32, channels: u16, now: fn() -> Duration) -> SoundWriter {
        let to = Sink::Silent {
            queued: 0.0,
            since: now(),
            held: false,
            now,
        };
        SoundWriter::new(to, rate, channels)
    }

    fn new(to: Sink, rate: u32, channels: u16) -> SoundWriter {
        SoundWriter {
            to,
            from: rate.max(1),
            channels: channels.clamp(1, 2) as usize,
            prev: None,
            t: 0.0,
            taken: 0,
        }
    }

    /// Queue interleaved samples, and return how many were taken: all of
    /// them, unless the queue is full or the output has not opened yet. A
    /// part of a frame left over is not taken. A stream written too slowly
    /// goes silent until more arrives, and never stalls the rest of the mix.
    pub fn write(&mut self, samples: &[f32]) -> usize {
        let taken = self.push(samples);
        self.taken += (taken / self.channels) as u64;
        taken
    }

    fn push(&mut self, samples: &[f32]) -> usize {
        let channels = self.channels;
        let room = self.space() / channels;
        let waiting = self.waiting();
        let frames = samples.chunks_exact(channels);
        let (ring, out) = match &mut self.to {
            Sink::Silent {
                queued, since, now, ..
            } => {
                // What has played since the last write is no longer kept.
                let take = room.min(frames.len());
                *queued = waiting + take as f64;
                *since = now();
                return take * channels;
            }
            Sink::Mixer { ring, rate, .. } => match rate.get() {
                Some(out) => (ring, out),
                None => return 0,
            },
        };
        let stereo = |f: &[f32]| [f[0], f[f.len() - 1]];
        let mut free = ring.slots() / 2;
        let push = |ring: &mut Producer<f32>, f: [f32; 2]| {
            // Room for both was counted, so neither can fail.
            let _ = ring.push(f[0]);
            let _ = ring.push(f[1]);
        };
        let mut taken = 0;
        if out == self.from {
            for f in frames.take(free) {
                push(ring, stereo(f));
                taken += 1;
            }
            return taken * channels;
        }
        // Each output frame is a point on the line between two of the
        // app's; a frame is taken once the output has passed it.
        let step = self.from as f64 / out as f64;
        for f in frames {
            let cur = stereo(f);
            let Some(prev) = self.prev else {
                self.prev = Some(cur);
                taken += 1;
                continue;
            };
            while self.t < 1.0 {
                if free == 0 {
                    return taken * channels;
                }
                let t = self.t as f32;
                let mix = |i: usize| prev[i] + (cur[i] - prev[i]) * t;
                push(ring, [mix(0), mix(1)]);
                free -= 1;
                self.t += step;
            }
            self.t -= 1.0;
            self.prev = Some(cur);
            taken += 1;
        }
        taken * channels
    }

    /// How many samples can be written now with none left over: none until
    /// the output has opened.
    pub fn space(&self) -> usize {
        let frames = match &self.to {
            Sink::Silent { .. } => {
                let rate = self.from as f64;
                (SILENT_QUEUE * rate - self.waiting()).max(0.0) as usize
            }
            Sink::Mixer { ring, rate, .. } => match rate.get() {
                Some(out) if out == self.from => ring.slots() / 2,
                // One frame short, for the frame the output is part way to.
                Some(out) => {
                    let free = (ring.slots() / 2) as u64 * self.from as u64 / out as u64;
                    (free as usize).saturating_sub(1)
                }
                None => 0,
            },
        };
        frames * self.channels
    }

    /// The app's frames taken and not yet played.
    fn waiting(&self) -> f64 {
        match &self.to {
            Sink::Silent {
                queued, held: true, ..
            } => *queued,
            Sink::Silent {
                queued, since, now, ..
            } => {
                let gone = now().saturating_sub(*since).as_secs_f64() * self.from as f64;
                (queued - gone).max(0.0)
            }
            Sink::Mixer { ring, rate, .. } => match rate.get() {
                Some(out) => {
                    let held = (ring.buffer().capacity() - ring.slots()) / 2;
                    held as f64 * self.from as f64 / out as f64
                }
                None => 0.0,
            },
        }
    }

    /// Seconds of sound written and still waiting to play.
    pub fn queued(&self) -> f64 {
        self.waiting() / self.from as f64
    }

    /// Seconds of the sound written that have played: the clock an app
    /// keeps a picture in step with. It stops while the stream has nothing
    /// to play, and while sound is paused.
    pub fn played(&self) -> f64 {
        (self.taken as f64 - self.waiting()).max(0.0) / self.from as f64
    }

    /// Hold the stream where it is, or let it carry on: what is waiting
    /// stays waiting, and the played time stops. It fades over a moment,
    /// so a pause never clicks. Writing still works while held, until the
    /// stream is full.
    pub fn set_paused(&mut self, paused: bool) {
        let waiting = self.waiting();
        match &mut self.to {
            Sink::Mixer { held, .. } => held.store(paused, Ordering::Relaxed),
            Sink::Silent {
                queued,
                since,
                held,
                now,
            } => {
                (*queued, *since, *held) = (waiting, now(), paused);
            }
        }
    }

    pub fn paused(&self) -> bool {
        match &self.to {
            Sink::Mixer { held, .. } => held.load(Ordering::Relaxed),
            Sink::Silent { held, .. } => *held,
        }
    }

    /// Whether the mixer has let go of the stream: it was stopped, or
    /// there were too many at once.
    pub fn ended(&self) -> bool {
        match &self.to {
            Sink::Mixer { ring, .. } => ring.is_abandoned(),
            Sink::Silent { .. } => false,
        }
    }
}

impl Audio {
    /// Start audio on the default output device. `volume` is the master
    /// volume: 1.0 as mastered. Without a device everything still works but
    /// is silent.
    pub fn new(volume: f32) -> Audio {
        let (cmds, cmds_out) = RingBuffer::new(mixer::COMMANDS);
        let rate = Rate::default();
        let (quit, quit_rx) = mpsc::channel();
        let (ended_in, ended) = RingBuffer::new(mixer::VOICES * 4);
        device::spawn(
            volume,
            cmds_out,
            RingBuffer::new(mixer::GARBAGE),
            ended_in,
            rate.clone(),
            quit_rx,
        );
        Audio::control(cmds, None, ended, rate, Some(quit))
    }

    /// Audio with no device: the caller renders by calling
    /// [`Mixer::process`] at `rate` frames per second.
    pub fn offline(rate: u32, volume: f32) -> (Audio, Mixer) {
        let (cmds, cmds_out) = RingBuffer::new(mixer::COMMANDS);
        let (garbage_in, garbage_out) = RingBuffer::new(mixer::GARBAGE);
        let (ended_in, ended) = RingBuffer::new(mixer::VOICES * 4);
        let mixer = Mixer::new(rate, volume, cmds_out, garbage_in, ended_in);
        let cell = Rate::default();
        cell.set(rate);
        let audio = Audio::control(cmds, Some(garbage_out), ended, cell, None);
        (audio, mixer)
    }

    fn control(
        cmds: Producer<Cmd>,
        garbage: Option<Consumer<Garbage>>,
        ended: Consumer<u64>,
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
                    let data = match job.source {
                        SoundSource::Samples {
                            rate: from,
                            channels,
                            data,
                        } => Ok(decode::from_samples(&data, channels, from, rate)),
                        source => source
                            .read()
                            .and_then(|b| decode::decode(&job.name, b, rate)),
                    };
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
            ended,
            placed: HashMap::new(),
            listener: Listener::default(),
            speed_of_sound: SPEED_OF_SOUND,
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

    /// Whether `name` is a sound this already has, decoded or on its way:
    /// one that plays by name alone. A sound that failed to decode isn't.
    pub fn has(&self, name: &str) -> bool {
        self.sounds
            .get(name)
            .is_some_and(|c| c.get().is_none_or(|d| !d.is_empty()))
    }

    /// Forget a decoded sound; voices playing it play on.
    pub fn unload(&mut self, name: &str) {
        self.sounds.remove(name);
    }

    /// Play a sound, decoding it first if `name` is new. A sound asked for
    /// before it has decoded starts once it has.
    pub fn play(&mut self, name: &str, source: impl Into<SoundSource>, opts: Play) -> SoundHandle {
        self.start(name, source.into(), opts, None)
    }

    /// `placed` is the left and right gains a sound with a place starts at.
    fn start(
        &mut self,
        name: &str,
        source: SoundSource,
        opts: Play,
        placed: Option<(f32, f32)>,
    ) -> SoundHandle {
        let clip = self.clip(name, source);
        self.next_id += 1;
        let id = self.next_id;
        self.send(Cmd::Play {
            id,
            clip,
            opts,
            placed,
        });
        SoundHandle(id)
    }

    /// Play a sound at a place in the world: how loud it is in each ear,
    /// and its pitch as it moves, follow where it and the listener are
    /// from then on. `opts`' pan is ignored, since its place decides that.
    pub fn play_at(
        &mut self,
        name: &str,
        source: impl Into<SoundSource>,
        opts: Play,
        emitter: Emitter,
    ) -> SoundHandle {
        // It starts as heard from where it is, not centred for a moment.
        let heard = space::hear(&self.listener, &emitter, self.speed_of_sound);
        let heard_opts = Play {
            rate: opts.rate * heard.rate,
            ..opts
        };
        let gains = Some((heard.left, heard.right));
        let sound = self.start(name, source.into(), heard_opts, gains);
        let rate = opts.rate;
        self.placed.insert(sound.0, Placed { emitter, rate });
        sound
    }

    /// Move a placed sound: where it is now, and how it is moving.
    pub fn move_sound(&mut self, sound: SoundHandle, position: Vec3, velocity: Vec3) {
        if let Some(p) = self.placed.get_mut(&sound.0) {
            (p.emitter.position, p.emitter.velocity) = (position, velocity);
        }
    }

    /// Say where the world's sounds are heard from.
    pub fn listen(&mut self, listener: Listener) {
        self.listener = listener;
    }

    /// Hear every placed sound again from where things are now, taking
    /// `seconds` to get there, which is how long until the next update: an
    /// app's tick. Each change is a ramp, so a sound that moves glides.
    pub fn update(&mut self, seconds: f32) {
        self.collect();
        while let Ok(id) = self.ended.pop() {
            self.placed.remove(&id);
        }
        let fade = seconds.clamp(0.0, 0.25);
        let heard: Vec<(u64, space::Heard, f32)> = self
            .placed
            .iter()
            .map(|(id, p)| {
                let heard = space::hear(&self.listener, &p.emitter, self.speed_of_sound);
                (*id, heard, p.rate)
            })
            .collect();
        for (id, h, rate) in heard {
            let (left, right) = (h.left, h.right);
            self.send(Cmd::Gains {
                id,
                left,
                right,
                fade,
            });
            let rate = rate * h.rate;
            self.send(Cmd::Rate { id, rate, fade });
        }
    }

    /// Move a sound's balance to `pan`, from -1.0 (left only) to 1.0
    /// (right only), over `fade` seconds. A placed sound's place decides
    /// its balance instead.
    pub fn set_sound_pan(&mut self, sound: SoundHandle, pan: f32, fade: f32) {
        if self.placed.contains_key(&sound.0) {
            return;
        }
        let (left, right) = mixer::balance(pan);
        self.send(Cmd::Gains {
            id: sound.0,
            left,
            right,
            fade,
        });
    }

    /// Move a sound's speed, and so its pitch, to `rate` over `fade`
    /// seconds: 2.0 is an octave up.
    pub fn set_sound_rate(&mut self, sound: SoundHandle, rate: f32, fade: f32) {
        match self.placed.get_mut(&sound.0) {
            // Its motion is heard on top of this at the next update.
            Some(p) => p.rate = rate,
            None => self.send(Cmd::Rate {
                id: sound.0,
                rate,
                fade,
            }),
        }
    }

    /// Start a stream of samples the app makes itself, on `bus`: write
    /// them to what this returns, `channels` interleaved (1 or 2) at `rate`
    /// a second. Its handle stops it or changes its volume like any
    /// sound's.
    pub fn stream(&mut self, bus: Bus, rate: u32, channels: u16) -> (SoundHandle, SoundWriter) {
        let (ring, ring_out) = RingBuffer::new(MUSIC_RING);
        self.next_id += 1;
        let id = self.next_id;
        let held = Arc::new(AtomicBool::new(false));
        self.send(Cmd::Feed {
            id,
            ring: ring_out,
            bus,
            volume: 1.0,
            held: held.clone(),
        });
        let to = Sink::Mixer {
            ring,
            rate: self.rate.clone(),
            held,
        };
        (SoundHandle(id), SoundWriter::new(to, rate, channels))
    }

    /// Make a sound from samples the app generated, to play by `name` like
    /// one from a file: `samples` hold `channels` interleaved (1 or 2), at
    /// `rate` a second. Replaces a sound already known by the name.
    pub fn load_samples(&mut self, name: &str, rate: u32, channels: u16, samples: &[f32]) {
        self.sounds.remove(name);
        self.clip(
            name,
            SoundSource::Samples {
                rate: rate.max(1),
                channels,
                data: samples.into(),
            },
        );
    }

    /// The output's rate in frames a second, once the device has opened.
    pub fn rate(&self) -> Option<u32> {
        self.rate.get()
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

    /// Free what the mixer is done with, when no device thread does.
    fn collect(&mut self) {
        if let Some(garbage) = &mut self.garbage {
            while garbage.pop().is_ok() {}
        }
    }

    fn send(&mut self, cmd: Cmd) {
        self.collect();
        // An abandoned ring means no device: stay silent quietly.
        if self.cmds.push(cmd).is_err() && !self.cmds.is_abandoned() {
            crate::log_w!("Audio", "command queue full");
        }
    }
}
