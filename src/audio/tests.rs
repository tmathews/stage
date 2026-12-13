//! Offline renders through the mixer, with WAV files made in memory.

use std::alloc::{GlobalAlloc, Layout, System};
use std::cell::Cell;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use super::*;

/// Counts allocations made on a thread that asked, to prove the mixer
/// makes none.
struct Counting;

static ALLOCATIONS: AtomicUsize = AtomicUsize::new(0);
thread_local!(static COUNTING: Cell<bool> = const { Cell::new(false) });

unsafe impl GlobalAlloc for Counting {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        if COUNTING.with(|c| c.get()) {
            ALLOCATIONS.fetch_add(1, Ordering::Relaxed);
        }
        System.alloc(layout)
    }

    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        if COUNTING.with(|c| c.get()) {
            ALLOCATIONS.fetch_add(1, Ordering::Relaxed);
        }
        System.dealloc(ptr, layout)
    }
}

#[global_allocator]
static ALLOCATOR: Counting = Counting;

const RATE: u32 = 48000;

/// A 16-bit PCM WAV file.
fn wav(rate: u32, channels: u16, samples: &[i16]) -> Arc<[u8]> {
    let data = (samples.len() * 2) as u32;
    let mut b = Vec::new();
    b.extend_from_slice(b"RIFF");
    b.extend_from_slice(&(36 + data).to_le_bytes());
    b.extend_from_slice(b"WAVEfmt ");
    b.extend_from_slice(&16u32.to_le_bytes());
    b.extend_from_slice(&1u16.to_le_bytes());
    b.extend_from_slice(&channels.to_le_bytes());
    b.extend_from_slice(&rate.to_le_bytes());
    b.extend_from_slice(&(rate * channels as u32 * 2).to_le_bytes());
    b.extend_from_slice(&(channels * 2).to_le_bytes());
    b.extend_from_slice(&16u16.to_le_bytes());
    b.extend_from_slice(b"data");
    b.extend_from_slice(&data.to_le_bytes());
    for s in samples {
        b.extend_from_slice(&s.to_le_bytes());
    }
    b.into()
}

/// A mono WAV holding one level for `frames` frames.
fn level(value: f32, frames: usize) -> Arc<[u8]> {
    wav(RATE, 1, &vec![(value * 32768.0) as i16; frames])
}

fn wait_loaded(audio: &Audio, name: &str) {
    let start = Instant::now();
    while !audio.is_loaded(name) {
        assert!(
            start.elapsed() < Duration::from_secs(5),
            "{name} never loaded"
        );
        std::thread::sleep(Duration::from_millis(1));
    }
}

/// Render `frames` frames, returning the left channel.
fn render(mixer: &mut Mixer, frames: usize) -> Vec<f32> {
    let mut out = vec![0.0; frames * 2];
    COUNTING.with(|c| c.set(true));
    let before = ALLOCATIONS.load(Ordering::Relaxed);
    mixer.process(&mut out);
    let after = ALLOCATIONS.load(Ordering::Relaxed);
    COUNTING.with(|c| c.set(false));
    assert_eq!(before, after, "the mixer allocated or freed");
    out.chunks_exact(2).map(|f| f[0]).collect()
}

fn close(a: f32, b: f32) -> bool {
    (a - b).abs() < 1e-3
}

/// The largest change between neighbouring samples.
fn max_step(samples: &[f32]) -> f32 {
    samples
        .windows(2)
        .map(|w| (w[1] - w[0]).abs())
        .fold(0.0, f32::max)
}

fn loaded(names: &[(&str, Arc<[u8]>)]) -> (Audio, Mixer) {
    let (mut audio, mixer) = Audio::offline(RATE, 1.0);
    for (name, bytes) in names {
        audio.load(name, bytes.clone());
    }
    for (name, _) in names {
        wait_loaded(&audio, name);
    }
    (audio, mixer)
}

#[test]
fn a_file_is_read_on_the_decode_thread() {
    let dir = std::env::temp_dir().join(format!("stage-audio-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("a.wav"), &*level(0.25, 4800)).unwrap();
    let vfs = Arc::new(Vfs::dir(&dir));
    let (mut audio, mut mixer) = Audio::offline(RATE, 1.0);
    audio.play(
        "a.wav",
        SoundSource::File(vfs, "a.wav".into()),
        Play::default(),
    );
    wait_loaded(&audio, "a.wav");
    let out = render(&mut mixer, 1000);
    assert!(out.iter().any(|&s| close(s, 0.25)), "{:?}", &out[..4]);
}

#[test]
fn two_voices_add() {
    let (a, b) = (level(0.25, 4800), level(0.5, 4800));
    let (mut audio, mut mixer) = loaded(&[("a.wav", a.clone()), ("b.wav", b.clone())]);
    audio.play("a.wav", a, Play::default());
    audio.play("b.wav", b, Play::default());
    let out = render(&mut mixer, 1000);
    assert!(out.iter().all(|&s| close(s, 0.75)), "{:?}", &out[..4]);
}

#[test]
fn bus_volume_scales_its_voices() {
    let a = level(0.5, 48000);
    let (mut audio, mut mixer) = loaded(&[("a.wav", a.clone())]);
    let voice = Play {
        bus: Bus::Voice,
        ..Play::default()
    };
    audio.play("a.wav", a.clone(), Play::default());
    audio.play("a.wav", a, voice);
    audio.set_volume(Bus::Effects, 0.5);
    audio.set_volume(Bus::Master, 0.5);
    let out = render(&mut mixer, 4800);
    // Two buses fall together over the 10 ms declick.
    assert!(max_step(&out) < 2e-3, "bus change stepped");
    // (0.5 * 0.5 + 0.5) * 0.5
    assert!(close(*out.last().unwrap(), 0.375));
}

#[test]
fn fades_reach_targets_without_steps() {
    let a = level(0.5, 4800);
    let (mut audio, mut mixer) = loaded(&[("a.wav", a.clone())]);
    let looped = Play {
        looped: true,
        ..Play::default()
    };
    let sound = audio.play("a.wav", a, looped);
    render(&mut mixer, 480);
    audio.set_sound_volume(sound, 0.2, 0.5);
    let out = render(&mut mixer, 48000);
    assert!(max_step(&out) < 1e-4, "volume fade stepped");
    assert!(close(out[24000 - 1], 0.1), "{}", out[24000 - 1]);
    assert!(close(*out.last().unwrap(), 0.1));

    audio.stop(sound, 0.25);
    let out = render(&mut mixer, 24000);
    assert!(max_step(&out) < 1e-4, "stop fade stepped");
    assert!(out[12000..].iter().all(|&s| s == 0.0));
}

#[test]
fn loops_wrap_and_one_shots_end() {
    let frames: Vec<i16> = (1..=100).map(|i| i * 100).collect();
    let ramp = wav(RATE, 1, &frames);
    let expect = |i: usize| frames[i % 100] as f32 / 32768.0;
    let (mut audio, mut mixer) = loaded(&[("ramp.wav", ramp.clone())]);
    let looped = Play {
        looped: true,
        ..Play::default()
    };
    let sound = audio.play("ramp.wav", ramp.clone(), looped);
    let out = render(&mut mixer, 350);
    assert!((0..350).all(|i| close(out[i], expect(i))));
    audio.stop(sound, 0.0);
    render(&mut mixer, 4800);

    audio.play("ramp.wav", ramp, Play::default());
    let out = render(&mut mixer, 350);
    assert!((0..100).all(|i| close(out[i], expect(i))));
    assert!(out[100..].iter().all(|&s| s == 0.0));
}

#[test]
fn sound_asked_for_early_starts_from_its_beginning() {
    let frames: Vec<i16> = (1..=4800).map(|i| i as i16).collect();
    let ramp = wav(RATE, 1, &frames);
    let (mut audio, mut mixer) = Audio::offline(RATE, 1.0);
    audio.play("ramp.wav", ramp, Play::default());
    let start = Instant::now();
    let first = loop {
        assert!(start.elapsed() < Duration::from_secs(5), "never played");
        if let Some(&s) = render(&mut mixer, 64).iter().find(|&&s| s != 0.0) {
            break s;
        }
    };
    assert_eq!(first, 1.0 / 32768.0);
}

#[test]
fn pause_freezes_a_fade() {
    let a = level(0.5, 4800);
    let (mut audio, mut mixer) = loaded(&[("a.wav", a.clone())]);
    let looped = Play {
        looped: true,
        ..Play::default()
    };
    let sound = audio.play("a.wav", a, looped);
    audio.set_sound_volume(sound, 0.0, 1.0);
    let before = *render(&mut mixer, 24000).last().unwrap();
    assert!(close(before, 0.25), "{before}");

    audio.pause();
    let out = render(&mut mixer, 48000);
    assert!(max_step(&out) < 1e-3, "pause clicked");
    assert!(out[960..].iter().all(|&s| s == 0.0));

    audio.resume();
    let out = render(&mut mixer, 960);
    assert!(max_step(&out) < 1e-3, "resume clicked");
    // Only the two declick ramps (20 ms) of fade have passed.
    let after = *out.last().unwrap();
    assert!((0.23..0.25).contains(&after), "{after}");
    let out = render(&mut mixer, 24000);
    assert_eq!(*out.last().unwrap(), 0.0);
}

#[test]
fn a_paused_bus_freezes_while_others_play() {
    let a = level(0.25, 4800);
    let (mut audio, mut mixer) = loaded(&[("a.wav", a.clone())]);
    let looped = Play {
        looped: true,
        ..Play::default()
    };
    let effects = Play {
        bus: Bus::Effects,
        ..looped
    };
    let voice = Play {
        bus: Bus::Voice,
        ..looped
    };
    audio.play("a.wav", a.clone(), effects);
    audio.play("a.wav", a, voice);
    render(&mut mixer, 4800);
    audio.pause_bus(Bus::Effects, true);
    let out = render(&mut mixer, 4800);
    assert!(max_step(&out) < 1e-3, "pause clicked");
    // Only the voice is left.
    assert!(close(*out.last().unwrap(), 0.25), "{}", out.last().unwrap());
    // The window's pause and resume leave the bus paused.
    audio.pause();
    render(&mut mixer, 4800);
    audio.resume();
    let out = render(&mut mixer, 4800);
    assert!(close(*out.last().unwrap(), 0.25));
    audio.pause_bus(Bus::Effects, false);
    let out = render(&mut mixer, 4800);
    assert!(close(*out.last().unwrap(), 0.5), "{}", out.last().unwrap());
    // Master pauses everything.
    audio.pause_bus(Bus::Master, true);
    let out = render(&mut mixer, 4800);
    assert!(out[960..].iter().all(|&s| s == 0.0));
}

#[test]
fn resamples_22050_to_48000() {
    let hz = 441.0;
    let sine = |rate: f32, i: usize| (std::f32::consts::TAU * hz * i as f32 / rate).sin() * 0.5;
    let input: Vec<i16> = (0..22050)
        .map(|i| (sine(22050.0, i) * 32767.0) as i16)
        .collect();
    let out = decode::decode("sine.wav", wav(22050, 1, &input), RATE).unwrap();
    let frames = out.len() / 2;
    assert!(frames.abs_diff(48000) <= 2, "{frames} frames");
    let error = (100..47900)
        .map(|i| (out[i * 2] - sine(48000.0, i)).abs())
        .fold(0.0, f32::max);
    assert!(error < 1e-3, "error {error}");
}

/// Render in small blocks, pausing between them so the music thread keeps
/// up as it would against a real device.
fn render_live(mixer: &mut Mixer, frames: usize) -> Vec<f32> {
    let mut out = Vec::with_capacity(frames);
    while out.len() < frames {
        out.extend(render(mixer, 256.min(frames - out.len())));
        std::thread::sleep(Duration::from_micros(500));
    }
    out
}

#[test]
fn music_streams_and_crossfades() {
    let a = wav(RATE, 2, &vec![8192; 24000]);
    let b = wav(RATE, 2, &vec![16384; 24000]);
    let (mut audio, mut mixer) = Audio::offline(RATE, 1.0);
    audio.play_music("a.wav", a.clone(), 0.0);
    let start = Instant::now();
    while !close(*render_live(&mut mixer, 256).last().unwrap(), 0.25) {
        assert!(
            start.elapsed() < Duration::from_secs(5),
            "music never started"
        );
    }
    // Several loops of the quarter-second track, without a gap.
    let out = render_live(&mut mixer, 48000);
    assert!(out.iter().all(|&s| close(s, 0.25)), "music gapped");

    audio.play_music("b.wav", b.clone(), 0.5);
    let out = render_live(&mut mixer, 48000);
    audio.play_music("b.wav", b, 0.5);
    let out2 = render_live(&mut mixer, 4800);
    assert!(max_step(&out) < 1e-3, "crossfade stepped");
    assert!(out.iter().any(|&s| close(s, 0.375)), "no crossfade");
    assert!(
        out2.iter().all(|&s| close(s, 0.5)),
        "asking again restarted"
    );

    audio.fade_out_music(0.1);
    let out = render_live(&mut mixer, 9600);
    assert!(max_step(&out) < 1e-3, "fade out stepped");
    assert!(out[4800..].iter().all(|&s| s == 0.0));
}
