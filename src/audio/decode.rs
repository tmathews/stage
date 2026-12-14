//! Decoding to stereo f32 at the output rate, off the frame path: whole
//! sounds on the worker thread, and music streamed by a thread per track.

use std::io::Cursor;
use std::sync::Arc;
use std::time::Duration;

use rtrb::Producer;
use symphonia::core::codecs::audio::{AudioDecoder, AudioDecoderOptions};
use symphonia::core::errors::Error;
use symphonia::core::formats::probe::Hint;
use symphonia::core::formats::{FormatOptions, FormatReader, TrackType};
use symphonia::core::io::MediaSourceStream;
use symphonia::core::meta::MetadataOptions;

/// Reads one file's packets and yields stereo frames at its own rate.
struct Decoder {
    format: Box<dyn FormatReader>,
    decoder: Box<dyn AudioDecoder>,
    track: u32,
    rate: u32,
    /// The last packet's samples, interleaved in the file's channels.
    samples: Vec<f32>,
}

impl Decoder {
    /// `name` is only a hint at the format, from its extension.
    fn open(name: &str, bytes: Arc<[u8]>) -> Result<Decoder, String> {
        let mut hint = Hint::new();
        if let Some((_, ext)) = name.rsplit_once('.') {
            hint.with_extension(ext);
        }
        let source = MediaSourceStream::new(Box::new(Cursor::new(bytes)), Default::default());
        let format = symphonia::default::get_probe()
            .probe(
                &hint,
                source,
                FormatOptions::default(),
                MetadataOptions::default(),
            )
            .map_err(|e| format!("{name}: {e}"))?;
        let track = format
            .default_track(TrackType::Audio)
            .ok_or_else(|| format!("{name}: no audio track"))?;
        let params = track
            .codec_params
            .as_ref()
            .and_then(|p| p.audio())
            .ok_or_else(|| format!("{name}: no audio track"))?;
        let rate = params
            .sample_rate
            .ok_or_else(|| format!("{name}: unknown sample rate"))?;
        let decoder = symphonia::default::get_codecs()
            .make_audio_decoder(params, &AudioDecoderOptions::default())
            .map_err(|e| format!("{name}: {e}"))?;
        Ok(Decoder {
            track: track.id,
            format,
            decoder,
            rate,
            samples: Vec::new(),
        })
    }

    /// Append the next packet's frames to `out`; false at the end.
    fn next(&mut self, out: &mut Vec<[f32; 2]>) -> Result<bool, String> {
        loop {
            let packet = match self.format.next_packet() {
                Ok(Some(p)) => p,
                Ok(None) => return Ok(false),
                Err(Error::IoError(e)) if e.kind() == std::io::ErrorKind::UnexpectedEof => {
                    return Ok(false)
                }
                Err(e) => return Err(e.to_string()),
            };
            if packet.track_id != self.track {
                continue;
            }
            let buf = match self.decoder.decode(&packet) {
                Ok(buf) => buf,
                // A damaged packet is skipped rather than ending the file.
                Err(Error::DecodeError(_)) => continue,
                Err(e) => return Err(e.to_string()),
            };
            let channels = buf.spec().channels().count();
            if channels == 0 || buf.frames() == 0 {
                continue;
            }
            buf.copy_to_vec_interleaved(&mut self.samples);
            out.extend(self.samples.chunks_exact(channels).map(|f| match f {
                [mono] => [*mono, *mono],
                [l, r, ..] => [*l, *r],
                [] => unreachable!(),
            }));
            return Ok(true);
        }
    }
}

/// Converts stereo frames between rates as they arrive, by cubic Hermite
/// interpolation: cheap, and smoother than linear.
pub(super) struct Resampler {
    /// Input frames per output frame.
    ratio: f64,
    /// Position in `held`, which keeps one frame before it for the curve.
    pos: f64,
    held: Vec<[f32; 2]>,
}

impl Resampler {
    pub(super) fn new(from: u32, to: u32) -> Resampler {
        Resampler {
            ratio: from as f64 / to as f64,
            pos: 1.0,
            held: Vec::new(),
        }
    }

    /// Resample `input`, appending interleaved samples to `out`.
    pub(super) fn push(&mut self, input: &[[f32; 2]], out: &mut Vec<f32>) {
        if self.ratio == 1.0 {
            out.extend(input.iter().flatten());
            return;
        }
        if self.held.is_empty() {
            let Some(first) = input.first() else { return };
            self.held.push(*first);
        }
        self.held.extend_from_slice(input);
        while (self.pos as usize) + 2 < self.held.len() {
            let i = self.pos as usize;
            let t = (self.pos - i as f64) as f32;
            for c in 0..2 {
                let p = [
                    self.held[i - 1][c],
                    self.held[i][c],
                    self.held[i + 1][c],
                    self.held[i + 2][c],
                ];
                out.push(hermite(p, t));
            }
            self.pos += self.ratio;
        }
        let used = (self.pos as usize).saturating_sub(1).min(self.held.len());
        self.held.drain(..used);
        self.pos -= used as f64;
    }

    /// Flush the frames held back for the curve at the end of the input.
    pub(super) fn finish(&mut self, out: &mut Vec<f32>) {
        if let Some(&last) = self.held.last() {
            self.push(&[last, last], out);
        }
    }
}

fn hermite([a, b, c, d]: [f32; 4], t: f32) -> f32 {
    let c1 = 0.5 * (c - a);
    let c2 = a - 2.5 * b + 2.0 * c - 0.5 * d;
    let c3 = 0.5 * (d - a) + 1.5 * (b - c);
    ((c3 * t + c2) * t + c1) * t + b
}

/// Samples an app made, as interleaved stereo at `to`: one channel is put
/// in both ears, and channels past the second are dropped.
pub(super) fn from_samples(samples: &[f32], channels: u16, from: u32, to: u32) -> Box<[f32]> {
    let frames: Vec<[f32; 2]> = match channels {
        0 => Vec::new(),
        1 => samples.iter().map(|&s| [s, s]).collect(),
        n => samples
            .chunks_exact(n as usize)
            .map(|f| [f[0], f[1]])
            .collect(),
    };
    let mut resampler = Resampler::new(from, to);
    let mut out = Vec::new();
    resampler.push(&frames, &mut out);
    resampler.finish(&mut out);
    out.into_boxed_slice()
}

/// Decode a whole sound to interleaved stereo at `rate`.
pub(super) fn decode(name: &str, bytes: Arc<[u8]>, rate: u32) -> Result<Box<[f32]>, String> {
    let mut decoder = Decoder::open(name, bytes)?;
    let mut resampler = Resampler::new(decoder.rate, rate);
    let mut frames = Vec::new();
    let mut out = Vec::new();
    while decoder.next(&mut frames)? {
        resampler.push(&frames, &mut out);
        frames.clear();
    }
    resampler.finish(&mut out);
    Ok(out.into_boxed_slice())
}

/// Stream a track into `ring` at `rate`, looping, until the mixer drops the
/// other end. Looping restarts the decoder but keeps the resampler, so the
/// seam has no gap.
pub(super) fn stream(name: &str, bytes: Arc<[u8]>, rate: u32, mut ring: Producer<f32>) {
    let mut decoder = match Decoder::open(name, bytes.clone()) {
        Ok(d) => d,
        Err(e) => return crate::log_w!("Audio", "{e}"),
    };
    let mut resampler = Resampler::new(decoder.rate, rate);
    let mut frames = Vec::new();
    let mut out = Vec::new();
    let mut produced = false;
    while !ring.is_abandoned() {
        match decoder.next(&mut frames) {
            Ok(true) => produced = true,
            Ok(false) if produced => {
                produced = false;
                match Decoder::open(name, bytes.clone()) {
                    Ok(d) => decoder = d,
                    Err(e) => return crate::log_w!("Audio", "{e}"),
                }
                continue;
            }
            // An empty file would spin forever.
            Ok(false) => return,
            Err(e) => return crate::log_w!("Audio", "{name}: {e}"),
        }
        resampler.push(&frames, &mut out);
        frames.clear();
        let mut rest = &out[..];
        while !rest.is_empty() {
            let (_, left) = ring.push_partial_slice(rest);
            rest = left;
            if !rest.is_empty() {
                if ring.is_abandoned() {
                    return;
                }
                std::thread::sleep(Duration::from_millis(5));
            }
        }
        out.clear();
    }
}
