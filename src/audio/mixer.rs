//! The real-time mixer. The device callback runs it, so it never allocates,
//! locks or blocks: commands arrive through a lock-free ring, voices live in
//! slots allocated up front, and anything that would free memory is sent back
//! out through a second ring to be dropped on another thread.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

use rtrb::{Consumer, Producer};

use super::{Bus, Clip, Play};

/// Voices that can sound at once. A play beyond this is dropped.
pub(super) const VOICES: usize = 64;
/// Capacity of the command ring from the control side.
pub(super) const COMMANDS: usize = 1024;
/// Capacity of the ring carrying buffers out of the callback to be freed.
pub(super) const GARBAGE: usize = 1024;
/// Frames mixed per internal block; scratch buffers are sized for this.
const BLOCK: usize = 512;
/// Seconds over which an instant change ramps, so it doesn't click.
const DECLICK: f32 = 0.01;
/// Samples a new music stream buffers before it starts, so a crossfade's
/// curve isn't spent on silence while its decoder starts up.
const STREAM_READY: usize = 4096;

/// A message from the control side to the mixer.
pub(super) enum Cmd {
    Play {
        id: u64,
        clip: Arc<Clip>,
        opts: Play,
        /// For a sound with a place in the world: the left and right gains
        /// it starts at, in place of its options' pan. It also says when
        /// it ends, since the control side keeps placing it until then.
        placed: Option<(f32, f32)>,
    },
    /// Move a sound's left and right gains to these over `fade` seconds.
    Gains {
        id: u64,
        left: f32,
        right: f32,
        fade: f32,
    },
    /// Move a sound's playback speed to `rate` over `fade` seconds.
    Rate {
        id: u64,
        rate: f32,
        fade: f32,
    },
    /// Start mixing samples the app feeds through a ring.
    Feed {
        id: u64,
        ring: Consumer<f32>,
        bus: Bus,
        volume: f32,
        /// Set by the app's writer while it wants the stream held.
        held: Arc<AtomicBool>,
    },
    Stop {
        id: u64,
        fade: f32,
    },
    Volume {
        id: u64,
        volume: f32,
        fade: f32,
    },
    Bus {
        bus: Bus,
        volume: f32,
    },
    Music {
        ring: Consumer<f32>,
        fade: f32,
    },
    StopMusic {
        fade: f32,
    },
    Pause(bool),
    PauseBus {
        bus: Bus,
        paused: bool,
    },
}

/// Memory the callback is done with, to be dropped outside it.
pub(super) enum Garbage {
    // The fields are never read: holding them until drop is the point.
    #[allow(dead_code)]
    Clip(Arc<Clip>),
    #[allow(dead_code)]
    Stream(Consumer<f32>),
    #[allow(dead_code)]
    Held(Arc<AtomicBool>),
}

/// A gain that moves linearly to its target over a number of frames.
#[derive(Clone, Copy, Debug)]
pub(super) struct Ramp {
    value: f32,
    target: f32,
    step: f32,
    left: u32,
}

impl Ramp {
    fn new(value: f32) -> Ramp {
        Ramp {
            value,
            target: value,
            step: 0.0,
            left: 0,
        }
    }

    fn set(&mut self, target: f32, frames: u32) {
        self.target = target;
        if frames == 0 {
            self.value = target;
            self.left = 0;
        } else {
            self.step = (target - self.value) / frames as f32;
            self.left = frames;
        }
    }

    #[inline]
    fn next(&mut self) -> f32 {
        if self.left > 0 {
            self.left -= 1;
            // From the target rather than summed steps, which drift.
            self.value = self.target - self.step * self.left as f32;
        }
        self.value
    }

    fn settled_at(&self, value: f32) -> bool {
        self.left == 0 && self.value == value
    }
}

/// A slot playing a decoded sound. It is free while `clip` is `None`.
struct Voice {
    id: u64,
    clip: Option<Arc<Clip>>,
    /// Position in frames, fractional for pitch changes.
    pos: f64,
    /// Ramped like the gains: a sound that moves changes all three many
    /// times a second, and a stepped gain clicks.
    rate: Ramp,
    bus: Bus,
    left: Ramp,
    right: Ramp,
    looped: bool,
    volume: Ramp,
    fade: Ramp,
    stopping: bool,
    /// Tell the control side when it ends.
    report: bool,
}

/// The left and right gains of a balance from -1 (left only) to 1 (right
/// only): full on both at the centre.
pub(super) fn balance(pan: f32) -> (f32, f32) {
    let pan = pan.clamp(-1.0, 1.0);
    ((1.0 - pan).min(1.0), (1.0 + pan).min(1.0))
}

/// Samples the app feeds, mixed on a bus until the app lets go of them.
struct Fed {
    id: u64,
    bus: Bus,
    stream: Stream,
    /// What the app's writer asks for, and what the mixer last acted on.
    held: Arc<AtomicBool>,
    holding: bool,
}

/// App-fed streams that can sound at once.
pub(super) const FEEDS: usize = 8;

impl Voice {
    fn empty() -> Voice {
        Voice {
            id: 0,
            clip: None,
            pos: 0.0,
            rate: Ramp::new(1.0),
            bus: Bus::Effects,
            left: Ramp::new(1.0),
            right: Ramp::new(1.0),
            looped: false,
            volume: Ramp::new(1.0),
            fade: Ramp::new(1.0),
            stopping: false,
            report: false,
        }
    }

    /// Mix up to `out.len() / 2` frames in; returns false once finished.
    fn render(&mut self, out: &mut [f32]) -> bool {
        let Some(clip) = &self.clip else {
            return false;
        };
        // Still decoding: wait without advancing.
        let Some(data) = clip.get() else {
            return !self.stopping;
        };
        let frames = data.len() / 2;
        if frames == 0 {
            return false;
        }
        let end = frames as f64;
        for frame in out.chunks_exact_mut(2) {
            if self.pos >= end {
                if !self.looped {
                    return false;
                }
                self.pos %= end;
            }
            let i = self.pos as usize;
            let t = (self.pos - i as f64) as f32;
            let j = if i + 1 < frames {
                i + 1
            } else if self.looped {
                0
            } else {
                i
            };
            let l = data[i * 2] + (data[j * 2] - data[i * 2]) * t;
            let r = data[i * 2 + 1] + (data[j * 2 + 1] - data[i * 2 + 1]) * t;
            let fade = self.fade.next();
            let gain = self.volume.next() * fade;
            frame[0] += l * gain * self.left.next();
            frame[1] += r * gain * self.right.next();
            self.pos += self.rate.next() as f64;
            if self.stopping && fade == 0.0 {
                return false;
            }
        }
        true
    }
}

/// A streamed music track read from a ring its decoder thread fills.
struct Stream {
    ring: Consumer<f32>,
    gain: Ramp,
    /// Fades to nothing while the stream is held, so a pause never clicks.
    hold: Ramp,
    stopping: bool,
}

impl Stream {
    fn ready(&self) -> bool {
        self.ring.slots() >= STREAM_READY || self.ring.is_abandoned()
    }

    /// Mix up to `out.len() / 2` frames in, using `scratch` to read the
    /// ring; returns false once finished.
    fn render(&mut self, out: &mut [f32], scratch: &mut [f32]) -> bool {
        let scratch = &mut scratch[..out.len()];
        // Only whole frames, so the channels never swap.
        let even = self.ring.slots().min(scratch.len()) & !1;
        let (got, _) = self.ring.pop_partial_slice(&mut scratch[..even]);
        let got = got.len();
        for (i, frame) in out.chunks_exact_mut(2).enumerate() {
            let gain = self.gain.next() * self.hold.next();
            if i * 2 < got {
                frame[0] += scratch[i * 2] * gain;
                frame[1] += scratch[i * 2 + 1] * gain;
            }
        }
        let drained = got == 0 && self.ring.is_abandoned();
        !(drained || (self.stopping && self.gain.settled_at(0.0)))
    }
}

/// Mixes voices and music through the buses into interleaved stereo.
///
/// The output device's callback calls [`Mixer::process`]; an app without a
/// device (a test, or an offline render) can call it directly after
/// [`super::Audio::offline`].
pub struct Mixer {
    rate: u32,
    cmds: Consumer<Cmd>,
    garbage: Producer<Garbage>,
    /// The ids of reporting voices that ended.
    ended: Producer<u64>,
    voices: Box<[Voice]>,
    feeds: Box<[Option<Fed>]>,
    music: Option<Stream>,
    outgoing: Option<Stream>,
    incoming: Option<(Stream, f32)>,
    buses: [Ramp; 4],
    /// One mix buffer per bus below master.
    mix: [Box<[f32]>; 3],
    scratch: Box<[f32]>,
    pause: Ramp,
    paused: bool,
    /// Buses the app paused, apart from the whole-mixer pause, which is
    /// the window's.
    bus_pause: [Ramp; 4],
    bus_paused: [bool; 4],
}

impl Mixer {
    pub(super) fn new(
        rate: u32,
        volume: f32,
        cmds: Consumer<Cmd>,
        garbage: Producer<Garbage>,
        ended: Producer<u64>,
    ) -> Mixer {
        let mut buses = [Ramp::new(1.0); 4];
        buses[Bus::Master as usize] = Ramp::new(volume);
        Mixer {
            rate,
            cmds,
            garbage,
            ended,
            voices: (0..VOICES).map(|_| Voice::empty()).collect(),
            feeds: (0..FEEDS).map(|_| None).collect(),
            music: None,
            outgoing: None,
            incoming: None,
            buses,
            mix: std::array::from_fn(|_| vec![0.0; BLOCK * 2].into_boxed_slice()),
            scratch: vec![0.0; BLOCK * 2].into_boxed_slice(),
            pause: Ramp::new(1.0),
            paused: false,
            bus_pause: [Ramp::new(1.0); 4],
            bus_paused: [false; 4],
        }
    }

    /// The output rate in frames per second.
    pub fn rate(&self) -> u32 {
        self.rate
    }

    /// Fill `out`, interleaved stereo, with the next frames of the mix.
    pub fn process(&mut self, out: &mut [f32]) {
        self.commands();
        for block in out.chunks_mut(BLOCK * 2) {
            self.block(block);
        }
    }

    fn frames(&self, seconds: f32) -> u32 {
        (seconds.max(0.0) * self.rate as f32) as u32
    }

    /// Frames for a fade that may be zero but must not click.
    fn fade_frames(&self, seconds: f32) -> u32 {
        self.frames(seconds.max(DECLICK))
    }

    /// Hand memory to the control side to free. If that ring is full the
    /// memory leaks rather than being freed here.
    fn discard(&mut self, garbage: Garbage) {
        if let Err(rtrb::PushError::Full(g)) = self.garbage.push(garbage) {
            std::mem::forget(g);
        }
    }

    fn commands(&mut self) {
        while let Ok(cmd) = self.cmds.pop() {
            match cmd {
                Cmd::Play {
                    id,
                    clip,
                    opts,
                    placed,
                } => self.play(id, clip, opts, placed),
                Cmd::Stop { id, fade } => {
                    let frames = self.fade_frames(fade);
                    if let Some(v) = self.voice(id) {
                        v.stopping = true;
                        v.fade.set(0.0, frames);
                    } else if let Some(f) = self.feed(id) {
                        f.stream.stopping = true;
                        f.stream.gain.set(0.0, frames);
                    }
                }
                Cmd::Volume { id, volume, fade } => {
                    let frames = self.fade_frames(fade);
                    if let Some(v) = self.voice(id) {
                        v.volume.set(volume.max(0.0), frames);
                    } else if let Some(f) = self.feed(id).filter(|f| !f.stream.stopping) {
                        f.stream.gain.set(volume.max(0.0), frames);
                    }
                }
                Cmd::Gains {
                    id,
                    left,
                    right,
                    fade,
                } => {
                    let frames = self.fade_frames(fade);
                    if let Some(v) = self.voice(id) {
                        v.left.set(left.max(0.0), frames);
                        v.right.set(right.max(0.0), frames);
                    }
                }
                Cmd::Rate { id, rate, fade } => {
                    let frames = self.fade_frames(fade);
                    if let Some(v) = self.voice(id) {
                        v.rate.set(rate.max(0.0), frames);
                    }
                }
                Cmd::Feed {
                    id,
                    ring,
                    bus,
                    volume,
                    held,
                } => match self.feeds.iter_mut().find(|f| f.is_none()) {
                    Some(slot) => {
                        let stream = Stream {
                            ring,
                            gain: Ramp::new(volume.max(0.0)),
                            hold: Ramp::new(1.0),
                            stopping: false,
                        };
                        *slot = Some(Fed {
                            id,
                            bus,
                            stream,
                            held,
                            holding: false,
                        });
                    }
                    // Every feed is taken: the app's writer finds its end
                    // of the ring abandoned.
                    None => {
                        self.discard(Garbage::Stream(ring));
                        self.discard(Garbage::Held(held));
                    }
                },
                Cmd::Bus { bus, volume } => {
                    let frames = self.fade_frames(0.0);
                    self.buses[bus as usize].set(volume.max(0.0), frames);
                }
                Cmd::Music { ring, fade } => {
                    if let Some((old, _)) = self.incoming.take() {
                        self.discard(Garbage::Stream(old.ring));
                    }
                    let stream = Stream {
                        ring,
                        gain: Ramp::new(0.0),
                        hold: Ramp::new(1.0),
                        stopping: false,
                    };
                    self.incoming = Some((stream, fade));
                }
                Cmd::StopMusic { fade } => {
                    if let Some((old, _)) = self.incoming.take() {
                        self.discard(Garbage::Stream(old.ring));
                    }
                    self.retire_music(fade);
                }
                Cmd::Pause(paused) => {
                    self.paused = paused;
                    let frames = self.fade_frames(0.0);
                    self.pause.set(if paused { 0.0 } else { 1.0 }, frames);
                }
                Cmd::PauseBus { bus, paused } => {
                    let b = bus as usize;
                    self.bus_paused[b] = paused;
                    let frames = self.fade_frames(0.0);
                    self.bus_pause[b].set(if paused { 0.0 } else { 1.0 }, frames);
                }
            }
        }
    }

    fn voice(&mut self, id: u64) -> Option<&mut Voice> {
        self.voices
            .iter_mut()
            .find(|v| v.clip.is_some() && v.id == id)
    }

    fn feed(&mut self, id: u64) -> Option<&mut Fed> {
        self.feeds.iter_mut().flatten().find(|f| f.id == id)
    }

    fn play(&mut self, id: u64, clip: Arc<Clip>, opts: Play, placed: Option<(f32, f32)>) {
        let report = placed.is_some();
        let Some(v) = self.voices.iter_mut().find(|v| v.clip.is_none()) else {
            self.discard(Garbage::Clip(clip));
            if report {
                let _ = self.ended.push(id);
            }
            return;
        };
        let (left, right) = placed.unwrap_or_else(|| balance(opts.pan));
        *v = Voice {
            id,
            clip: Some(clip),
            pos: 0.0,
            rate: Ramp::new(opts.rate.max(0.0)),
            bus: opts.bus,
            left: Ramp::new(left.max(0.0)),
            right: Ramp::new(right.max(0.0)),
            looped: opts.looped,
            volume: Ramp::new(opts.volume.max(0.0)),
            fade: Ramp::new(1.0),
            stopping: false,
            report,
        };
    }

    /// Fade the current track out, replacing any track already fading out.
    fn retire_music(&mut self, fade: f32) {
        let Some(mut music) = self.music.take() else {
            return;
        };
        if let Some(old) = self.outgoing.take() {
            self.discard(Garbage::Stream(old.ring));
        }
        music.stopping = true;
        music.gain.set(0.0, self.fade_frames(fade));
        self.outgoing = Some(music);
    }

    fn block(&mut self, out: &mut [f32]) {
        out.fill(0.0);
        // Fully paused: frozen, so every fade resumes where it stopped. A
        // paused bus freezes the same way once it has faded out.
        let frozen: [bool; 4] =
            std::array::from_fn(|b| self.bus_paused[b] && self.bus_pause[b].settled_at(0.0));
        if (self.paused && self.pause.settled_at(0.0)) || frozen[Bus::Master as usize] {
            return;
        }
        for buf in &mut self.mix {
            buf[..out.len()].fill(0.0);
        }
        self.start_music();

        for i in 0..self.voices.len() {
            let v = &mut self.voices[i];
            if frozen[v.bus as usize] {
                continue;
            }
            let target = match v.bus {
                Bus::Master => &mut *out,
                bus => &mut self.mix[bus as usize - 1][..out.len()],
            };
            if v.clip.is_some() && !v.render(target) {
                let (id, report) = (v.id, v.report);
                if let Some(clip) = v.clip.take() {
                    self.discard(Garbage::Clip(clip));
                }
                // A full ring only delays the control side forgetting it.
                if report {
                    let _ = self.ended.push(id);
                }
            }
        }

        // What the app feeds: silent while it has fed nothing, and gone
        // once the app lets go and the last of it has played.
        let declick = self.fade_frames(0.0);
        for slot in self.feeds.iter_mut() {
            let Some(fed) = slot else {
                continue;
            };
            if frozen[fed.bus as usize] {
                continue;
            }
            let held = fed.held.load(Ordering::Relaxed);
            if held != fed.holding {
                fed.holding = held;
                fed.stream.hold.set(if held { 0.0 } else { 1.0 }, declick);
            }
            // Held and faded out: frozen where it is, unless it is over.
            let live = if fed.holding && fed.stream.hold.settled_at(0.0) {
                !(fed.stream.stopping || fed.stream.ring.is_abandoned())
            } else {
                let target = match fed.bus {
                    Bus::Master => &mut *out,
                    bus => &mut self.mix[bus as usize - 1][..out.len()],
                };
                fed.stream.render(target, &mut self.scratch)
            };
            if !live {
                let fed = slot.take().unwrap();
                for g in [Garbage::Stream(fed.stream.ring), Garbage::Held(fed.held)] {
                    if let Err(rtrb::PushError::Full(g)) = self.garbage.push(g) {
                        std::mem::forget(g);
                    }
                }
            }
        }

        let music = &mut self.mix[Bus::Music as usize - 1][..out.len()];
        let music_frozen = frozen[Bus::Music as usize];
        for slot in [&mut self.music, &mut self.outgoing] {
            if music_frozen {
                break;
            }
            if let Some(s) = slot {
                if !s.render(music, &mut self.scratch) {
                    let s = slot.take().unwrap();
                    if let Err(rtrb::PushError::Full(g)) =
                        self.garbage.push(Garbage::Stream(s.ring))
                    {
                        std::mem::forget(g);
                    }
                }
            }
        }

        for (i, frame) in out.chunks_exact_mut(2).enumerate() {
            let mut l = frame[0];
            let mut r = frame[1];
            for (bus, buf) in self.mix.iter().enumerate() {
                let gain = self.buses[bus + 1].next() * self.bus_pause[bus + 1].next();
                l += buf[i * 2] * gain;
                r += buf[i * 2 + 1] * gain;
            }
            let master = Bus::Master as usize;
            let gain =
                self.buses[master].next() * self.bus_pause[master].next() * self.pause.next();
            frame[0] = l * gain;
            frame[1] = r * gain;
        }
    }

    /// Start an incoming track once it has buffered, crossfading from the
    /// current one.
    fn start_music(&mut self) {
        if !self.incoming.as_ref().is_some_and(|(s, _)| s.ready()) {
            return;
        }
        let (mut stream, fade) = self.incoming.take().unwrap();
        self.retire_music(fade);
        stream.gain.set(1.0, self.frames(fade));
        self.music = Some(stream);
    }
}
