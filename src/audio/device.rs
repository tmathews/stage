//! The output device through cpal, on a thread of its own: opening it can be
//! a server round trip, and some platforms need the stream kept on the thread
//! that made it. The thread also frees what the mixer sends back.

use std::sync::mpsc::{Receiver, RecvTimeoutError};
use std::time::Duration;

use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use cpal::{FromSample, SampleFormat, SizedSample, StreamConfig};
use rtrb::Consumer;

use super::mixer::{Cmd, Garbage, Mixer};
use super::Rate;

/// The rate sounds decode to when no device opens, so waiting work ends.
const FALLBACK_RATE: u32 = 48000;

/// Open the default output and run the mixer on it until `quit` closes.
pub(super) fn spawn(
    volume: f32,
    cmds: Consumer<Cmd>,
    garbage: (rtrb::Producer<Garbage>, Consumer<Garbage>),
    ended: rtrb::Producer<u64>,
    rate: Rate,
    quit: Receiver<()>,
) {
    let spawned = std::thread::Builder::new()
        .name("audio-device".into())
        .spawn(move || {
            let (garbage_in, mut garbage_out) = garbage;
            let stream = match open(volume, cmds, garbage_in, ended, &rate) {
                Ok(s) => s,
                Err(e) => {
                    crate::log_w!("Audio", "no output: {e}");
                    rate.set(FALLBACK_RATE);
                    return;
                }
            };
            loop {
                while garbage_out.pop().is_ok() {}
                match quit.recv_timeout(Duration::from_millis(50)) {
                    Err(RecvTimeoutError::Timeout) => {}
                    _ => break,
                }
            }
            drop(stream);
        });
    if let Err(e) = spawned {
        crate::log_w!("Audio", "no output thread: {e}");
    }
}

fn open(
    volume: f32,
    cmds: Consumer<Cmd>,
    garbage: rtrb::Producer<Garbage>,
    ended: rtrb::Producer<u64>,
    rate: &Rate,
) -> Result<cpal::Stream, String> {
    let device = cpal::default_host()
        .default_output_device()
        .ok_or("no output device")?;
    let supported = device.default_output_config().map_err(|e| e.to_string())?;
    let config = supported.config();
    let mixer = Mixer::new(config.sample_rate, volume, cmds, garbage, ended);
    let stream = match supported.sample_format() {
        SampleFormat::F32 => build::<f32>(&device, &config, mixer),
        SampleFormat::I16 => build::<i16>(&device, &config, mixer),
        SampleFormat::U16 => build::<u16>(&device, &config, mixer),
        SampleFormat::I32 => build::<i32>(&device, &config, mixer),
        SampleFormat::F64 => build::<f64>(&device, &config, mixer),
        other => return Err(format!("unsupported sample format {other}")),
    }?;
    stream.play().map_err(|e| e.to_string())?;
    rate.set(config.sample_rate);
    Ok(stream)
}

/// Frames mixed per pass in the callback; the scratch buffer is this big.
const CHUNK: usize = 1024;

fn build<T>(
    device: &cpal::Device,
    config: &StreamConfig,
    mut mixer: Mixer,
) -> Result<cpal::Stream, String>
where
    T: SizedSample + FromSample<f32>,
{
    let channels = config.channels as usize;
    let mut scratch = vec![0.0f32; CHUNK * 2];
    device
        .build_output_stream(
            config,
            move |out: &mut [T], _| {
                for chunk in out.chunks_mut(CHUNK * channels) {
                    let frames = chunk.len() / channels;
                    let mix = &mut scratch[..frames * 2];
                    mixer.process(mix);
                    for (dst, src) in chunk.chunks_exact_mut(channels).zip(mix.chunks_exact(2)) {
                        if channels == 1 {
                            dst[0] = T::from_sample(0.5 * (src[0] + src[1]));
                            continue;
                        }
                        dst[0] = T::from_sample(src[0]);
                        dst[1] = T::from_sample(src[1]);
                        for d in &mut dst[2..] {
                            *d = T::EQUILIBRIUM;
                        }
                    }
                }
            },
            |e| crate::log_w!("Audio", "output: {e}"),
            None,
        )
        .map_err(|e| e.to_string())
}
