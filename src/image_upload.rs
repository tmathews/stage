//! Moving decoded images onto the GPU without holding up a frame.
//!
//! Making a texture and filling its upload memory costs about as much as
//! decoding a large image, so a thread of its own does both. The main
//! thread only records the copies and submits them without waiting: the
//! queue runs them before any later frame samples the image, so it draws
//! once its copy is submitted.
//!
//! The GPU copies upload memory at a few GB a second, so a whole 4K image
//! in one frame costs that frame 10 to 20 ms of GPU time, which shows up
//! as a late present. Copies go in bands of rows instead, at most
//! [`FRAME_BUDGET`] bytes a frame, and an image draws once its last band
//! is in.
//!
//! Upload memory comes from one ring made with the uploader, never per
//! image. Allocating a large block takes some drivers (NVIDIA's) 5 to 13 ms
//! under a lock that the main thread's next submit then waits on, which
//! would bring the hitch back from another thread.

use std::borrow::Cow;
use std::collections::VecDeque;
use std::sync::{mpsc, Arc, Condvar, Mutex};
use std::thread::JoinHandle;
use std::time::Instant;

use ash::vk;

use crate::gpu::upload::{self, Buffer, LevelCopy, Texture, TextureDesc};
use crate::gpu::{Gfx, Submission};
use crate::images::{Bitmap, Image, ImageOptions, Pixels, PlaneFormat, Upload};

/// Upload bytes copied per frame, past the first band: a few milliseconds
/// of GPU time. A 4K RGBA page takes a handful of frames, a BC7 one a
/// couple.
const FRAME_BUDGET: u64 = 8 << 20;

/// The size a copy is split into bands of, so the budget can be kept.
const BAND_BYTES: u64 = 2 << 20;

/// The staging ring: room for two large pages in flight at once, so one
/// fills while the GPU copies the other.
const RING_BYTES: u64 = 128 << 20;

/// What the device can do with images.
#[derive(Clone, Copy)]
struct Caps {
    bc7: bool,
    mip_blit: bool,
}

/// Upload memory the staging thread fills and copies read from, carved
/// into regions in order and given back as the GPU finishes with them.
struct Ring {
    buffer: Buffer,
    state: Mutex<RingState>,
    freed: Condvar,
}

#[derive(Default)]
struct RingState {
    /// Where the next region starts.
    head: u64,
    /// Regions in use, oldest first: start, length, and whether the GPU
    /// is done with it.
    used: VecDeque<(u64, u64, bool)>,
    /// Set when the uploader closes, so a wait for room ends.
    closed: bool,
}

// SAFETY: each region of the mapping is written by whoever reserved it, and
// read by the GPU only after; regions never overlap while in use.
unsafe impl Send for Ring {}
unsafe impl Sync for Ring {}

impl RingState {
    /// The start of a free run of `len` bytes, if there is one.
    fn fit(&mut self, len: u64, size: u64) -> Option<u64> {
        let Some(&(tail, _, _)) = self.used.front() else {
            self.head = 0;
            return (len <= size).then_some(0);
        };
        if self.head > tail {
            if size - self.head >= len {
                return Some(self.head);
            }
            // Wrap to the start, before the oldest region.
            return (tail >= len).then_some(0);
        }
        (tail - self.head >= len).then_some(self.head)
    }
}

impl Ring {
    /// Room for `len` bytes, waiting for the GPU to free some when `wait`.
    fn reserve(&self, len: u64, wait: bool) -> Option<u64> {
        let size = self.buffer.size;
        let mut s = self.state.lock().unwrap_or_else(|p| p.into_inner());
        loop {
            if s.closed {
                return None;
            }
            if let Some(at) = s.fit(len, size) {
                s.used.push_back((at, len, false));
                s.head = at + len;
                return Some(at);
            }
            if !wait || len > size {
                return None;
            }
            s = self.freed.wait(s).unwrap_or_else(|p| p.into_inner());
        }
    }

    /// The GPU is done with the region at `at`.
    fn release(&self, at: u64) {
        let mut s = self.state.lock().unwrap_or_else(|p| p.into_inner());
        if let Some(r) = s.used.iter_mut().find(|r| r.0 == at && !r.2) {
            r.2 = true;
        }
        while s.used.front().is_some_and(|r| r.2) {
            s.used.pop_front();
        }
        self.freed.notify_all();
    }

    fn close(&self) {
        self.state.lock().unwrap_or_else(|p| p.into_inner()).closed = true;
        self.freed.notify_all();
    }
}

/// Where an image's upload bytes sit.
enum Staging {
    Ring {
        at: u64,
    },
    /// An image larger than the ring, in a buffer of its own.
    Own(Buffer),
}

impl Staging {
    fn buffer(&self, ring: vk::Buffer) -> vk::Buffer {
        match self {
            Staging::Ring { .. } => ring,
            Staging::Own(b) => b.buf,
        }
    }
}

/// A texture made and its pixels staged, waiting for its copy.
pub(crate) struct Staged {
    pub image: Image,
    pub opts: ImageOptions,
    texture: Texture,
    staging: Staging,
    /// The copy in bands, with each band's bytes.
    bands: Vec<(LevelCopy, u64)>,
    /// Bands already submitted.
    next: usize,
    /// Level 0's size, for building mips after the last band.
    size: (u32, u32),
    generate: bool,
    ms: f64,
}

// SAFETY: a buffer of its own is written before being handed over, and from
// then on only copied from and destroyed.
unsafe impl Send for Staged {}

/// A texture whose copy is submitted: drawable from the next frame.
pub(crate) struct Made {
    pub image: Image,
    pub opts: ImageOptions,
    pub texture: Texture,
    /// Time spent making and staging it.
    pub ms: f64,
}

type Outcome = Result<Staged, (Image, String)>;

/// Work for the staging thread.
enum Work {
    Stage(Upload),
    /// Buffers of their own whose copies the GPU has finished.
    Free(Vec<Buffer>),
}

// SAFETY: as for `Staged`; buffers sent to be freed are no longer used.
unsafe impl Send for Work {}

/// What one image uploads: its texture's shape and the bytes of each level.
struct Plan<'a> {
    desc: TextureDesc,
    chunks: Vec<Cow<'a, [u8]>>,
    levels: Vec<LevelCopy>,
    generate: bool,
}

/// Split whole levels into bands of about [`BAND_BYTES`]. Rows of `block`
/// pixels (4 for BC7) stay whole, as compressed copies require.
fn bands(levels: &[LevelCopy], block: u32, block_bytes: u64) -> Vec<(LevelCopy, u64)> {
    let mut out = Vec::new();
    for l in levels {
        let row_bytes = l.width.div_ceil(block) as u64 * block_bytes;
        let rows = l.height.div_ceil(block);
        let per = (BAND_BYTES / row_bytes.max(1)).max(1) as u32;
        let mut r = 0;
        while r < rows {
            let n = per.min(rows - r);
            let y = r * block;
            let band = LevelCopy {
                offset: l.offset + r as u64 * row_bytes,
                level: l.level,
                y,
                width: l.width,
                height: (n * block).min(l.height - y),
            };
            out.push((band, n as u64 * row_bytes));
            r += n;
        }
    }
    out
}

fn plan(caps: Caps, bitmap: &Bitmap, opts: ImageOptions) -> Plan<'_> {
    let (w, h) = (bitmap.width, bitmap.height);
    match &bitmap.pixels {
        Pixels::Bc7 { file, levels } if caps.bc7 => {
            let mut desc = TextureDesc::color(w, h, vk::Format::BC7_UNORM_BLOCK);
            desc.mip_levels = levels.len() as u32;
            let mut offset = 0;
            let copies = (0..levels.len())
                .map(|i| {
                    let copy = LevelCopy {
                        offset,
                        level: i as u32,
                        y: 0,
                        width: (w >> i).max(1),
                        height: (h >> i).max(1),
                    };
                    offset += levels[i].len() as u64;
                    copy
                })
                .collect();
            Plan {
                desc,
                chunks: levels
                    .iter()
                    .map(|l| Cow::Borrowed(&file[l.clone()]))
                    .collect(),
                levels: copies,
                generate: false,
            }
        }
        Pixels::Plane { format, bytes } => Plan {
            desc: TextureDesc::color(
                w,
                h,
                match format {
                    PlaneFormat::R8 => vk::Format::R8_UNORM,
                    PlaneFormat::Rg8 => vk::Format::R8G8_UNORM,
                    PlaneFormat::R16 => vk::Format::R16_UNORM,
                    PlaneFormat::Rg16 => vk::Format::R16G16_UNORM,
                },
            ),
            chunks: vec![Cow::Borrowed(bytes)],
            levels: vec![LevelCopy {
                offset: 0,
                level: 0,
                y: 0,
                width: w,
                height: h,
            }],
            generate: false,
        },
        pixels => {
            // A device without BC7 gets the largest level decoded here and
            // builds the rest, as it would for a PNG.
            let (rgba, had_mips) = match pixels {
                Pixels::Rgba(p) => (Cow::Borrowed(p.as_slice()), false),
                Pixels::Bc7 { levels, .. } => (Cow::Owned(bitmap.to_rgba()), levels.len() > 1),
                Pixels::Plane { .. } => unreachable!("planes are planned above"),
            };
            let mut desc = TextureDesc::color(w, h, vk::Format::R8G8B8A8_UNORM);
            if (opts.mipmaps || had_mips) && caps.mip_blit {
                desc = desc.with_mips();
            }
            let level = LevelCopy {
                offset: 0,
                level: 0,
                y: 0,
                width: w,
                height: h,
            };
            Plan {
                desc,
                chunks: vec![rgba],
                levels: vec![level],
                generate: desc.mip_levels > 1,
            }
        }
    }
}

/// The device and ring an image stages with.
#[derive(Clone)]
struct Stager {
    device: ash::Device,
    mem_props: vk::PhysicalDeviceMemoryProperties,
    ring: Arc<Ring>,
    caps: Caps,
}

impl Stager {
    /// Make `bitmap`'s texture and stage its bytes: in the ring, waiting
    /// for room when `wait`, or else in a buffer of its own.
    fn stage(
        &self,
        wait: bool,
        image: Image,
        bitmap: &Bitmap,
        opts: ImageOptions,
    ) -> Result<Staged, String> {
        let started = Instant::now();
        let device = &self.device;
        let Plan {
            desc,
            chunks,
            mut levels,
            generate,
        } = plan(self.caps, bitmap, opts);
        let bytes: usize = chunks.iter().map(|c| c.len()).sum();
        let bc7 = desc.format == vk::Format::BC7_UNORM_BLOCK;
        let texture = upload::create_texture_with(device, &self.mem_props, desc)?;
        let staging = match self.ring.reserve(bytes.max(1) as u64, wait) {
            Some(at) => Staging::Ring { at },
            None => {
                let own = upload::create_host_buffer(
                    device,
                    &self.mem_props,
                    bytes.max(1) as u64,
                    vk::BufferUsageFlags::TRANSFER_SRC,
                );
                match own {
                    Ok(b) => Staging::Own(b),
                    Err(e) => {
                        unsafe { upload::destroy_texture(device, &texture) };
                        return Err(e);
                    }
                }
            }
        };
        let (buffer, base) = match &staging {
            Staging::Ring { at } => (&self.ring.buffer, *at),
            Staging::Own(b) => (b, 0),
        };
        let mut at = base;
        let written = chunks.iter().try_for_each(|c| {
            buffer.write_at(at, c)?;
            at += c.len() as u64;
            Ok::<(), String>(())
        });
        if let Err(e) = written {
            match staging {
                Staging::Ring { at } => self.ring.release(at),
                Staging::Own(b) => unsafe { upload::destroy_buffer(device, &b) },
            }
            unsafe { upload::destroy_texture(device, &texture) };
            return Err(e);
        }
        for l in &mut levels {
            l.offset += base;
        }
        let size = (levels[0].width, levels[0].height);
        let bands = match bc7 {
            true => bands(&levels, 4, 16),
            false => {
                let texel = upload::bytes_per_pixel(desc.format).unwrap_or(4);
                bands(&levels, 1, u64::from(texel))
            }
        };
        Ok(Staged {
            image,
            opts,
            texture,
            staging,
            bands,
            next: 0,
            size,
            generate,
            ms: started.elapsed().as_secs_f64() * 1000.0,
        })
    }
}

/// Uploads images through a staging thread, for one GPU.
pub(crate) struct Uploader {
    jobs: Option<mpsc::Sender<Work>>,
    done: mpsc::Receiver<Outcome>,
    thread: Option<JoinHandle<()>>,
    stager: Stager,
    /// Staged, waiting for a frame with room in its budget.
    ready: VecDeque<Staged>,
    /// Copies the GPU may still be running, with the staging they read.
    in_flight: Vec<(Submission, Vec<Staging>)>,
    /// Images whose copy couldn't be submitted, for the next poll.
    failed: Vec<(Image, String)>,
}

impl Uploader {
    pub fn new(gfx: &Gfx) -> Result<Uploader, String> {
        let caps = Caps {
            bc7: gfx.features().texture_compression_bc && {
                let props = unsafe {
                    gfx.instance.get_physical_device_format_properties(
                        gfx.phys,
                        vk::Format::BC7_UNORM_BLOCK,
                    )
                };
                props
                    .optimal_tiling_features
                    .contains(vk::FormatFeatureFlags::SAMPLED_IMAGE)
            },
            mip_blit: gfx.supports_mip_blit(vk::Format::R8G8B8A8_UNORM),
        };
        let buffer = upload::create_host_buffer(
            &gfx.device,
            &gfx.mem_props,
            RING_BYTES,
            vk::BufferUsageFlags::TRANSFER_SRC,
        )?;
        crate::gpu::ledger::relabel(gfx.device.handle(), buffer.mem, "image staging");
        let stager = Stager {
            device: gfx.device.clone(),
            mem_props: gfx.mem_props,
            ring: Arc::new(Ring {
                buffer,
                state: Mutex::new(RingState::default()),
                freed: Condvar::new(),
            }),
            caps,
        };
        let (jobs, jobs_rx) = mpsc::channel::<Work>();
        let (done_tx, done) = mpsc::channel();
        let worker = stager.clone();
        let thread = std::thread::Builder::new()
            .name("image-upload".into())
            .spawn(move || {
                for work in jobs_rx {
                    let up = match work {
                        Work::Stage(up) => up,
                        Work::Free(buffers) => {
                            for b in buffers {
                                unsafe { upload::destroy_buffer(&worker.device, &b) };
                            }
                            continue;
                        }
                    };
                    let staged = worker.stage(true, up.image, &up.bitmap, up.opts);
                    // The pixels go here, off the main thread.
                    drop(up.bitmap);
                    if done_tx.send(staged.map_err(|e| (up.image, e))).is_err() {
                        return;
                    }
                }
            });
        let thread = match thread {
            Ok(t) => Some(t),
            Err(e) => {
                crate::log_w!("Images", "no upload thread: {e}");
                None
            }
        };
        Ok(Uploader {
            jobs: thread.as_ref().map(|_| jobs),
            done,
            thread,
            stager,
            ready: VecDeque::new(),
            in_flight: Vec::new(),
            failed: Vec::new(),
        })
    }

    /// Stage an image in the background.
    pub fn send(&mut self, up: Upload) {
        let up = match &self.jobs {
            Some(jobs) => match jobs.send(Work::Stage(up)) {
                Ok(()) => return,
                Err(mpsc::SendError(Work::Stage(up))) => up,
                Err(_) => unreachable!(),
            },
            None => up,
        };
        // No thread: stage it here rather than lose it.
        match self.stage_now(up.image, &up.bitmap, up.opts) {
            Ok(s) => self.ready.push_back(s),
            Err(e) => self.failed.push((up.image, e)),
        }
    }

    /// Stage an image on this thread, for one wanted this frame. It never
    /// waits for room in the ring, which only this thread gives back.
    pub fn stage_now(
        &self,
        image: Image,
        bitmap: &Bitmap,
        opts: ImageOptions,
    ) -> Result<Staged, String> {
        self.stager.stage(false, image, bitmap, opts)
    }

    /// Take in staged images, and give back the staging of copies the GPU
    /// has finished. Returns the images that failed to stage or submit.
    pub fn poll(&mut self, gfx: &Gfx) -> Vec<(Image, String)> {
        let mut failed = std::mem::take(&mut self.failed);
        while let Ok(outcome) = self.done.try_recv() {
            match outcome {
                Ok(s) => self.ready.push_back(s),
                Err(f) => failed.push(f),
            }
        }
        let mut i = 0;
        while i < self.in_flight.len() {
            if !gfx.is_done(&self.in_flight[i].0) {
                i += 1;
                continue;
            }
            let (sub, staging) = self.in_flight.swap_remove(i);
            gfx.release(sub);
            self.give_back(staging);
        }
        failed
    }

    /// Return staging the GPU is done with: ring regions at once, buffers
    /// of their own to the thread, since freeing one takes a while.
    fn give_back(&self, staging: Vec<Staging>) {
        let mut own = Vec::new();
        for s in staging {
            match s {
                Staging::Ring { at } => self.stager.ring.release(at),
                Staging::Own(b) => own.push(b),
            }
        }
        if own.is_empty() {
            return;
        }
        let own = match &self.jobs {
            Some(jobs) => match jobs.send(Work::Free(own)) {
                Ok(()) => return,
                Err(mpsc::SendError(Work::Free(b))) => b,
                Err(_) => unreachable!(),
            },
            None => own,
        };
        for b in own {
            unsafe { upload::destroy_buffer(&self.stager.device, &b) };
        }
    }

    /// Submit as many bands as fit this frame's budget, oldest image
    /// first, without waiting for the GPU. Returns the images whose last
    /// band went in.
    pub fn submit(&mut self, gfx: &Gfx) -> Result<Vec<Made>, String> {
        // Which bands of which images go this frame.
        let mut work = Vec::new();
        let mut bytes = 0;
        for (i, s) in self.ready.iter().enumerate() {
            let mut end = s.next;
            while let Some((_, b)) = s.bands.get(end) {
                if bytes > 0 && bytes + b > FRAME_BUDGET {
                    break;
                }
                bytes += b;
                end += 1;
            }
            if end > s.next {
                work.push((i, s.next..end));
            }
            if end < s.bands.len() {
                break;
            }
        }
        if work.is_empty() {
            return Ok(Vec::new());
        }
        let ring = self.stager.ring.buffer.buf;
        let ready = &self.ready;
        let submitted = gfx.submit_later(|device, cmd| {
            for (i, range) in &work {
                let s = &ready[*i];
                let src = s.staging.buffer(ring);
                if range.start == 0 {
                    upload::record_upload_start(device, cmd, &s.texture);
                }
                let bands: Vec<_> = s.bands[range.clone()].iter().map(|b| b.0).collect();
                upload::record_upload_copies(device, cmd, &s.texture, src, &bands);
                if range.end == s.bands.len() {
                    let (w, h) = s.size;
                    upload::record_upload_finish(device, cmd, &s.texture, w, h, s.generate);
                }
            }
        });
        let sub = match submitted {
            Ok(sub) => sub,
            Err(e) => {
                for _ in 0..work.len() {
                    if let Some(s) = self.ready.pop_front() {
                        self.fail(s, &e);
                    }
                }
                return Err(e);
            }
        };
        for (i, range) in &work {
            self.ready[*i].next = range.end;
        }
        let mut made = Vec::new();
        let mut staging = Vec::new();
        while self.ready.front().is_some_and(|s| s.next == s.bands.len()) {
            let s = self.ready.pop_front().expect("checked");
            staging.push(s.staging);
            made.push(Made {
                image: s.image,
                opts: s.opts,
                texture: s.texture,
                ms: s.ms,
            });
        }
        // Earlier bands' submissions finish before this one, so its fence
        // covers an image's staging once its last band is in.
        self.in_flight.push((sub, staging));
        Ok(made)
    }

    /// Submit the whole copies of `batch`, whatever the budget, for images
    /// wanted this frame. Images that can't be submitted fail at the next
    /// [`poll`](Self::poll).
    pub fn submit_only(&mut self, gfx: &Gfx, batch: Vec<Staged>) -> Result<Vec<Made>, String> {
        if batch.is_empty() {
            return Ok(Vec::new());
        }
        let ring = self.stager.ring.buffer.buf;
        let submitted = gfx.submit_later(|device, cmd| {
            for s in &batch {
                let bands: Vec<_> = s.bands.iter().map(|b| b.0).collect();
                let src = s.staging.buffer(ring);
                upload::record_upload_start(device, cmd, &s.texture);
                upload::record_upload_copies(device, cmd, &s.texture, src, &bands);
                let (w, h) = s.size;
                upload::record_upload_finish(device, cmd, &s.texture, w, h, s.generate);
            }
        });
        let sub = match submitted {
            Ok(sub) => sub,
            Err(e) => {
                for s in batch {
                    self.fail(s, &e);
                }
                return Err(e);
            }
        };
        let mut made = Vec::with_capacity(batch.len());
        let mut staging = Vec::with_capacity(batch.len());
        for s in batch {
            staging.push(s.staging);
            made.push(Made {
                image: s.image,
                opts: s.opts,
                texture: s.texture,
                ms: s.ms,
            });
        }
        self.in_flight.push((sub, staging));
        Ok(made)
    }

    /// Drop a staged image whose copy couldn't be submitted. Earlier bands
    /// may still be copying, so the device must be idle or the texture
    /// unsubmitted; a failed submit means a lost device either way.
    fn fail(&mut self, s: Staged, e: &str) {
        self.failed.push((s.image, e.to_string()));
        unsafe { upload::destroy_texture(&self.stager.device, &s.texture) };
        self.give_back(vec![s.staging]);
    }

    /// Stop the thread and free everything. The device must be idle.
    pub fn destroy(&mut self, gfx: &Gfx) {
        // Nothing is in flight on an idle device: give it all back, so a
        // thread waiting on the ring can finish.
        for (sub, staging) in std::mem::take(&mut self.in_flight) {
            gfx.release(sub);
            self.give_back(staging);
        }
        self.stager.ring.close();
        self.jobs = None;
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
        let device = &self.stager.device;
        while let Ok(outcome) = self.done.try_recv() {
            if let Ok(s) = outcome {
                self.ready.push_back(s);
            }
        }
        for s in std::mem::take(&mut self.ready) {
            unsafe { upload::destroy_texture(device, &s.texture) };
            if let Staging::Own(b) = s.staging {
                unsafe { upload::destroy_buffer(device, &b) };
            }
        }
        unsafe { upload::destroy_buffer(device, &self.stager.ring.buffer) };
    }
}

#[cfg(test)]
mod tests {
    use super::{bands, LevelCopy, RingState, BAND_BYTES};

    fn level(level: u32, offset: u64, width: u32, height: u32) -> LevelCopy {
        LevelCopy {
            offset,
            level,
            y: 0,
            width,
            height,
        }
    }

    #[test]
    fn bands_cover_each_level_once() {
        // 4096 RGBA rows of 16 KB: 128 rows to a 2 MB band.
        let b = bands(&[level(0, 100, 4096, 300)], 1, 4);
        let rows: Vec<_> = b.iter().map(|(c, _)| (c.y, c.height)).collect();
        assert_eq!(rows, [(0, 128), (128, 128), (256, 44)]);
        assert_eq!(b[1].0.offset, 100 + 128 * 4096 * 4);
        assert_eq!(b.iter().map(|x| x.1).sum::<u64>(), 4096 * 300 * 4);
        assert!(b.iter().all(|x| x.1 <= BAND_BYTES));
    }

    #[test]
    fn compressed_bands_keep_whole_blocks() {
        // 10 rows of BC7 is three block rows; the last band reaches the
        // edge at row 10, not 12.
        let b = bands(&[level(0, 0, 8, 10), level(1, 96, 4, 5)], 4, 16);
        assert_eq!(b.len(), 2);
        assert_eq!((b[0].0.y, b[0].0.height, b[0].1), (0, 10, 96));
        assert_eq!((b[1].0.level, b[1].0.offset, b[1].0.height), (1, 96, 5));
        // A tall BC7 level splits on block rows.
        let tall = bands(&[level(0, 0, 4096, 4096)], 4, 16);
        assert!(tall.iter().all(|(c, _)| c.y % 4 == 0));
        assert_eq!(tall.iter().map(|(c, _)| c.height).sum::<u32>(), 4096);
    }

    fn take(s: &mut RingState, len: u64) -> Option<u64> {
        let at = s.fit(len, 100)?;
        s.used.push_back((at, len, false));
        s.head = at + len;
        Some(at)
    }

    fn done(s: &mut RingState, at: u64) {
        s.used.iter_mut().find(|r| r.0 == at).unwrap().2 = true;
        while s.used.front().is_some_and(|r| r.2) {
            s.used.pop_front();
        }
    }

    #[test]
    fn regions_wrap_and_never_overlap() {
        let mut s = RingState::default();
        assert_eq!(take(&mut s, 60), Some(0));
        assert_eq!(take(&mut s, 30), Some(60));
        // Neither the end nor the start has room until the first is done.
        assert_eq!(take(&mut s, 20), None);
        done(&mut s, 0);
        assert_eq!(take(&mut s, 20), Some(0));
        assert_eq!(take(&mut s, 40), Some(20));
        // Wrapped behind the oldest region, at 60: no more room.
        assert_eq!(take(&mut s, 1), None);
        // Finished out of order: the space frees once the oldest is done.
        done(&mut s, 20);
        assert_eq!(take(&mut s, 1), None);
        done(&mut s, 60);
        assert_eq!(take(&mut s, 40), Some(60));
    }

    #[test]
    fn too_large_never_fits() {
        let mut s = RingState::default();
        assert_eq!(take(&mut s, 101), None);
        assert_eq!(take(&mut s, 100), Some(0));
    }
}
