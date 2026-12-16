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

/// Render `frames` frames, returning the left and right channels.
fn render_stereo(mixer: &mut Mixer, frames: usize) -> (Vec<f32>, Vec<f32>) {
    let mut out = vec![0.0; frames * 2];
    COUNTING.with(|c| c.set(true));
    let before = ALLOCATIONS.load(Ordering::Relaxed);
    mixer.process(&mut out);
    let after = ALLOCATIONS.load(Ordering::Relaxed);
    COUNTING.with(|c| c.set(false));
    assert_eq!(before, after, "the mixer allocated or freed");
    out.chunks_exact(2).map(|f| (f[0], f[1])).unzip()
}

/// A looping level to place and move.
fn looping(value: f32) -> (Audio, Mixer, Arc<[u8]>, Play) {
    let a = level(value, 4800);
    let (audio, mixer) = loaded(&[("a.wav", a.clone())]);
    let looped = Play {
        looped: true,
        ..Play::default()
    };
    (audio, mixer, a, looped)
}

#[test]
fn a_pan_change_glides_without_a_step() {
    let (mut audio, mut mixer, a, looped) = looping(0.5);
    let sound = audio.play("a.wav", a, looped);
    let (l, r) = render_stereo(&mut mixer, 480);
    assert!(close(l[479], 0.5) && close(r[479], 0.5));
    audio.set_sound_pan(sound, 1.0, 0.1);
    let (l, r) = render_stereo(&mut mixer, 9600);
    assert!(max_step(&l) < 1e-3, "the pan stepped");
    assert!(close(l[2400], 0.25), "halfway there: {}", l[2400]);
    assert_eq!(l[9599], 0.0);
    assert!(r.iter().all(|&s| close(s, 0.5)), "the near ear changed");
    // Asked for at once, it still takes the moment that keeps it quiet.
    audio.set_sound_pan(sound, -1.0, 0.0);
    let (l, r) = render_stereo(&mut mixer, 4800);
    assert!(max_step(&l) < 0.01 && max_step(&r) < 0.01);
    assert!(close(l[4799], 0.5) && r[4799] == 0.0);
}

#[test]
fn a_rate_change_glides_to_the_new_pitch() {
    // A rising line: how fast its samples climb is how fast it plays.
    let ramp: Vec<i16> = (0..24000).map(|i| i as i16).collect();
    let a = wav(RATE, 1, &ramp);
    let (mut audio, mut mixer) = loaded(&[("a.wav", a.clone())]);
    let sound = audio.play("a.wav", a, Play::default());
    let out = render(&mut mixer, 480);
    let climb = out[400] - out[399];
    audio.set_sound_rate(sound, 2.0, 0.05);
    let out = render(&mut mixer, 4800);
    let twice = (out[4700] - out[4699]) / climb;
    assert!((twice - 2.0).abs() < 0.02, "not twice as fast: {twice}");
    let mid = (out[1200] - out[1199]) / climb;
    assert!(mid > 1.2 && mid < 1.8, "no glide: {mid}");
}

#[test]
fn a_placed_sound_is_in_the_ear_it_is_beside_and_follows_as_it_moves() {
    let (mut audio, mut mixer, a, looped) = looping(0.5);
    let right = Emitter::at(Vec3::new(1.0, 0.0, 0.0));
    let sound = audio.play_at("a.wav", a, looped, right);
    let (l, r) = render_stereo(&mut mixer, 480);
    assert!(l.iter().all(|&s| s == 0.0), "it began in the middle");
    assert!(close(r[479], 0.5));
    // Across to the other side, and twice as far off.
    audio.move_sound(sound, Vec3::new(-2.0, 0.0, 0.0), Vec3::ZERO);
    audio.update(0.05);
    let (l, r) = render_stereo(&mut mixer, 4800);
    assert!(max_step(&l) < 1e-3 && max_step(&r) < 1e-3, "it jumped");
    assert!(r[4799] == 0.0, "{}", r[4799]);
    let reach = (50.0 - 2.0) / 49.0;
    assert!(close(l[4799], 0.5 * 0.5 * reach), "{}", l[4799]);
    // Its place decides its balance; a pan asked for is ignored.
    audio.set_sound_pan(sound, 1.0, 0.0);
    let (_, r) = render_stereo(&mut mixer, 2400);
    assert!(r.iter().all(|&s| s == 0.0));
    // Turn the listener round, and it is on the right again.
    audio.listen(Listener {
        forward: Vec3::Z,
        ..Listener::default()
    });
    audio.update(0.0);
    let (l, r) = render_stereo(&mut mixer, 2400);
    assert!(l[2399] == 0.0 && r[2399] > 0.2);
}

#[test]
fn a_sound_coming_closer_plays_higher() {
    let ramp: Vec<i16> = (0..24000).map(|i| i as i16).collect();
    let a = wav(RATE, 1, &ramp);
    let (mut audio, mut mixer) = loaded(&[("a.wav", a.clone())]);
    // Near enough to be at full volume either way.
    let ahead = Emitter {
        near: 100.0,
        far: 1000.0,
        ..Emitter::at(Vec3::new(0.0, 0.0, -10.0))
    };
    let still = audio.play_at("a.wav", a.clone(), Play::default(), ahead);
    let out = render(&mut mixer, 480);
    let climb = out[400] - out[399];
    audio.stop(still, 0.0);
    render(&mut mixer, 4800);
    // Towards the listener at a tenth of the speed of sound.
    let closing = Emitter {
        velocity: Vec3::new(0.0, 0.0, SPEED_OF_SOUND / 10.0),
        ..ahead
    };
    audio.play_at("a.wav", a, Play::default(), closing);
    let out = render(&mut mixer, 480);
    let faster = (out[400] - out[399]) / climb;
    assert!((faster - 1.0 / 0.9).abs() < 0.02, "{faster}");
}

#[test]
fn a_placed_sound_that_ends_is_forgotten() {
    let a = level(0.5, 480);
    let (mut audio, mut mixer) = loaded(&[("a.wav", a.clone())]);
    let place = Emitter::at(Vec3::ZERO);
    audio.play_at("a.wav", a.clone(), Play::default(), place);
    let stopped = audio.play_at("a.wav", a, Play::default(), place);
    audio.update(0.0);
    assert_eq!(audio.placed.len(), 2);
    audio.stop(stopped, 0.0);
    render(&mut mixer, 4800);
    audio.update(0.0);
    assert!(audio.placed.is_empty(), "ended sounds were still placed");
}

#[test]
fn a_fed_stream_plays_what_it_is_given_and_is_silent_when_starved() {
    let (mut audio, mut mixer) = Audio::offline(RATE, 1.0);
    assert_eq!(audio.rate(), Some(RATE));
    let (sound, mut writer) = audio.stream(Bus::Effects, RATE, 2);
    let (l, _) = render_stereo(&mut mixer, 240);
    assert!(l.iter().all(|&s| s == 0.0), "nothing fed, yet it sounded");
    // A hundred frames, the left ear only; an odd sample is left over.
    let frames: Vec<f32> = (0..201).map(|i| [0.25, 0.0][i % 2]).collect();
    assert_eq!(writer.write(&frames), 200);
    let (l, r) = render_stereo(&mut mixer, 240);
    assert!(l[..100].iter().all(|&s| close(s, 0.25)));
    assert!(
        l[100..].iter().all(|&s| s == 0.0),
        "starved, yet it sounded"
    );
    assert!(r.iter().all(|&s| s == 0.0), "the channels swapped");
    // Its volume is a sound's volume, and stopping it lets go of it.
    audio.set_sound_volume(sound, 0.5, 0.0);
    render(&mut mixer, 4800);
    writer.write(&frames[..200]);
    let (l, _) = render_stereo(&mut mixer, 100);
    assert!(close(l[50], 0.125), "{}", l[50]);
    audio.stop(sound, 0.0);
    render(&mut mixer, 4800);
    audio.update(0.0);
    assert!(writer.ended());
    // Its place is free for another.
    for _ in 0..mixer::FEEDS {
        let (_, mut w) = audio.stream(Bus::Master, RATE, 2);
        assert_eq!(w.write(&[0.5, 0.5]), 2);
        let (l, _) = render_stereo(&mut mixer, 4);
        assert!(close(l[0], 0.5));
    }
}

#[test]
fn samples_an_app_made_play_like_a_file() {
    let (mut audio, mut mixer) = Audio::offline(RATE, 1.0);
    // A tenth of a second at half the output's rate, one channel.
    audio.load_samples("made", RATE / 2, 1, &vec![0.5; 2400]);
    wait_loaded(&audio, "made");
    audio.play("made", Vec::new(), Play::default());
    let (l, r) = render_stereo(&mut mixer, 9600);
    assert!(l[100..4700].iter().all(|&s| close(s, 0.5)), "not resampled");
    assert!(close(r[2400], 0.5), "one channel reaches both ears");
    assert!(l[4900..].iter().all(|&s| s == 0.0), "it ran on");
}

#[test]
fn a_stream_at_its_own_rate_plays_at_the_right_speed() {
    let (mut audio, mut mixer) = Audio::offline(RATE, 1.0);
    // One channel at half the output's rate: a line climbing a step a frame.
    let (_, mut writer) = audio.stream(Bus::Effects, RATE / 2, 1);
    let line: Vec<f32> = (0..1000).map(|i| i as f32 / 1000.0).collect();
    // Written in uneven pieces, as a network would deliver them.
    let mut at = 0;
    for piece in [1, 7, 300, 692] {
        assert_eq!(writer.write(&line[at..at + piece]), piece);
        at += piece;
    }
    let (l, r) = render_stereo(&mut mixer, 2400);
    // Two output frames to each of the app's, on the line between them.
    assert!(close(l[1000], 0.5), "{}", l[1000]);
    assert!(close(l[1001], 0.5005), "{}", l[1001]);
    assert!(
        max_step(&l[..1990]) < 0.00051,
        "a join between writes shows"
    );
    assert_eq!(l[..1990], r[..1990], "one channel reaches both ears");
    assert!(l[2000..].iter().all(|&s| s == 0.0), "it ran on");
}

#[test]
fn a_full_stream_takes_what_fits_and_the_rest_later() {
    let (mut audio, mut mixer) = Audio::offline(RATE, 1.0);
    // Three times the output's rate, so the queue fills on the output side.
    let (_, mut writer) = audio.stream(Bus::Effects, RATE * 3, 2);
    let room = writer.space();
    assert!(room > 0 && room % 2 == 0);
    let sound = vec![0.25; room + 4000];
    let first = writer.write(&sound);
    assert!(first >= room && first < sound.len(), "{first} of {room}");
    assert!(writer.space() <= 6);
    render_stereo(&mut mixer, 4800);
    let more = writer.write(&sound[first..]);
    assert!(more > 0, "nothing more fitted once some had played");
    let (l, _) = render_stereo(&mut mixer, 4800);
    assert!(l.iter().all(|&s| close(s, 0.25)), "the join was heard");
}

/// The wall clock: the app's can be made virtual by another test.
fn wall() -> Duration {
    static START: std::sync::OnceLock<std::time::Instant> = std::sync::OnceLock::new();
    START.get_or_init(std::time::Instant::now).elapsed()
}

#[test]
fn a_silent_stream_takes_sound_at_the_pace_it_would_play() {
    let mut writer = SoundWriter::silent_by(1000, 2, wall);
    assert!(!writer.ended());
    // A second's worth is held, and no more.
    assert_eq!(writer.write(&vec![0.0; 5001]), 2000);
    assert!(writer.space() < 100);
    std::thread::sleep(Duration::from_millis(60));
    let room = writer.space();
    assert!((80..1000).contains(&room), "{room}");
    assert_eq!(writer.write(&[0.0; 40]), 40);
}

#[test]
fn a_stream_tells_how_much_of_it_has_played() {
    let (mut audio, mut mixer) = Audio::offline(RATE, 1.0);
    // Half the output's rate, so a second written is a second played.
    let from = RATE / 2;
    let (_, mut writer) = audio.stream(Bus::Effects, from, 1);
    assert_eq!((writer.played(), writer.queued()), (0.0, 0.0));
    let half_second = vec![0.25; from as usize / 2];
    assert_eq!(writer.write(&half_second), half_second.len());
    assert!(writer.played() < 0.001, "{}", writer.played());
    assert!((writer.queued() - 0.5).abs() < 0.001, "{}", writer.queued());
    // A fifth of a second plays.
    render_stereo(&mut mixer, RATE as usize / 5);
    assert!((writer.played() - 0.2).abs() < 0.001, "{}", writer.played());
    assert!((writer.queued() - 0.3).abs() < 0.001, "{}", writer.queued());
    // Starved, the clock stops at what was written.
    render_stereo(&mut mixer, RATE as usize);
    assert!((writer.played() - 0.5).abs() < 0.001, "{}", writer.played());
    assert_eq!(writer.queued(), 0.0);
}

#[test]
fn a_silent_stream_plays_by_the_clock() {
    let mut writer = SoundWriter::silent_by(1000, 2, wall);
    assert_eq!(writer.write(&[0.0; 400]), 400);
    assert!(writer.played() < 0.1, "{}", writer.played());
    std::thread::sleep(Duration::from_millis(60));
    let played = writer.played();
    assert!((0.06..0.2).contains(&played), "{played}");
    assert!((writer.queued() + played - 0.2).abs() < 0.02);
    // Starved, it stops at what was written.
    std::thread::sleep(Duration::from_millis(160));
    assert_eq!((writer.played(), writer.queued()), (0.2, 0.0));
}

#[test]
fn a_held_stream_stays_where_it_is() {
    let (mut audio, mut mixer) = Audio::offline(RATE, 1.0);
    let (sound, mut writer) = audio.stream(Bus::Effects, RATE, 2);
    assert_eq!(
        writer.write(&vec![0.25; RATE as usize * 2]),
        RATE as usize * 2
    );
    render_stereo(&mut mixer, RATE as usize / 10);
    writer.set_paused(true);
    assert!(writer.paused());
    // It fades rather than stopping dead, then is silent and keeps its place.
    let (l, _) = render_stereo(&mut mixer, RATE as usize / 10);
    assert!(close(l[0], 0.25) && l[l.len() - 1] == 0.0);
    assert!(l.windows(2).all(|w| w[1] <= w[0]), "the fade was not even");
    let at = writer.played();
    assert!((0.1..0.12).contains(&at), "{at}");
    let (l, _) = render_stereo(&mut mixer, RATE as usize);
    assert!(l.iter().all(|&s| s == 0.0), "held, yet it sounded");
    assert_eq!(writer.played(), at);
    // It carries on from there, and still takes sound meanwhile.
    assert_eq!(writer.write(&[0.25; 2]), 2);
    writer.set_paused(false);
    let (l, _) = render_stereo(&mut mixer, RATE as usize / 10);
    assert!(close(l[l.len() - 1], 0.25));
    assert!(writer.played() > at + 0.09);
    // Stopped while held, it still ends.
    writer.set_paused(true);
    render_stereo(&mut mixer, RATE as usize / 10);
    audio.stop(sound, 0.0);
    render(&mut mixer, 4800);
    audio.update(0.0);
    assert!(writer.ended());
}

#[test]
fn a_silent_stream_held_stops_its_clock() {
    let mut writer = SoundWriter::silent_by(1000, 2, wall);
    assert_eq!(writer.write(&[0.0; 400]), 400);
    std::thread::sleep(Duration::from_millis(30));
    writer.set_paused(true);
    let at = writer.played();
    std::thread::sleep(Duration::from_millis(60));
    assert_eq!(writer.played(), at);
    assert_eq!(writer.write(&[0.0; 40]), 40);
    assert_eq!(writer.played(), at);
    writer.set_paused(false);
    std::thread::sleep(Duration::from_millis(30));
    let later = writer.played();
    assert!((at + 0.03..at + 0.1).contains(&later), "{at} {later}");
}
