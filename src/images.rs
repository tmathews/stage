//! Images: read through the app's file system, decoded, and handed to the
//! window to upload. Once the GPU has an image, its decoded pixels are let
//! go: a game's art would otherwise sit in memory twice.
//!
//! [`Images::load`] decodes on the spot, and the window uploads it before
//! the frame draws, which suits a small game. A larger one calls
//! [`Images::preload`] for a level's images and draws a loading screen from
//! [`Images::progress`]. Worker threads read and decode those, and the
//! window uploads them a few per frame without waiting on the GPU, so art
//! streams in during play without a hitch. Decoded pixels not yet uploaded
//! are capped by a memory budget, so queueing a thousand images doesn't
//! decode them all into memory at once.
//!
//! An image exported already premultiplied (such as a Spine atlas page with
//! `pma: true`) loads as [`Alpha::Premultiplied`], so its pixels aren't
//! multiplied a second time and drawn with dark fringes.
//!
//! An app that makes its own pixels, such as one reading a format Stage
//! doesn't decode, hands them over with [`Images::insert`].
//! [`Images::replace`] swaps an image's pixels and keeps its handle, so a
//! file edited while the app runs draws anew wherever the image is used.
//!
//! A KTX2 file of BC7 blocks loads as it is: no decoding, and a quarter of
//! the memory and upload of RGBA. Its colour must be stored premultiplied,
//! and its mip levels are the ones it holds.

use std::collections::HashMap;
use std::ops::Range;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc;
use std::sync::{Arc, Condvar, Mutex};
use std::time::Instant;

use crate::app::Filter;
use crate::vfs::Vfs;

/// An image the app asked for, by the order it asked.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Image(pub usize);

/// How an image file stores its colour.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum Alpha {
    /// Colour as painted; premultiplied on load. Most files.
    #[default]
    Straight,
    /// Colour already multiplied by alpha; loaded as it is.
    Premultiplied,
}

/// How to load an image. The default suits most art: straight alpha, no
/// mipmaps, and the app's filter.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct ImageOptions {
    pub alpha: Alpha,
    /// Build smaller copies of the image, so it stays smooth drawn well
    /// below its size (a Spine page from a large atlas, say). Costs a third
    /// more GPU memory.
    pub mipmaps: bool,
    /// Sample it this way rather than with the app's filter.
    pub filter: Option<Filter>,
    /// Keep its alpha at this size on its long side, for tracing its
    /// outline or testing a point against its shape after its pixels are
    /// let go. 0 keeps none.
    pub mask: u32,
}

/// An image's alpha, reduced: each value the average of the pixels it
/// covers, row by row.
#[derive(Clone, Debug, PartialEq)]
pub struct AlphaMask {
    pub width: u32,
    pub height: u32,
    pub alpha: Vec<u8>,
}

impl AlphaMask {
    /// The alpha at `u` and `v`, each 0 to 1 across the image; 0 outside.
    pub fn at(&self, u: f32, v: f32) -> u8 {
        if !(0.0..=1.0).contains(&u) || !(0.0..=1.0).contains(&v) {
            return 0;
        }
        let x = ((u * self.width as f32) as u32).min(self.width - 1);
        let y = ((v * self.height as f32) as u32).min(self.height - 1);
        self.alpha[(y * self.width + x) as usize]
    }

    /// `rgba`'s alpha averaged down to `long` on its long side, or left at
    /// its size if that is smaller.
    fn reduce(rgba: &[u8], width: u32, height: u32, long: u32) -> AlphaMask {
        let k = (long as f32 / width.max(height) as f32).min(1.0);
        let mw = ((width as f32 * k).round() as u32).max(1);
        let mh = ((height as f32 * k).round() as u32).max(1);
        let mut sum = vec![0u32; (mw * mh) as usize];
        let mut count = vec![0u32; (mw * mh) as usize];
        for y in 0..height {
            let my = (y as u64 * mh as u64 / height as u64) as u32;
            for x in 0..width {
                let mx = (x as u64 * mw as u64 / width as u64) as u32;
                let i = (my * mw + mx) as usize;
                sum[i] += rgba[((y * width + x) * 4 + 3) as usize] as u32;
                count[i] += 1;
            }
        }
        let alpha = sum
            .iter()
            .zip(&count)
            .map(|(s, c)| (s + c / 2).checked_div(*c).unwrap_or(0) as u8)
            .collect();
        AlphaMask {
            width: mw,
            height: mh,
            alpha,
        }
    }
}

/// Running totals of image loading, in milliseconds. Take one before a
/// loading screen and [`since`](Self::since) it after.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct ImageStats {
    /// Images read and decoded in the background.
    pub images: usize,
    pub read_ms: f64,
    pub decode_ms: f64,
    /// Creating textures and copying pixels into upload memory, off the
    /// main thread for background images.
    pub upload_ms: f64,
    /// Decoding held back by the memory budget: uploads falling behind.
    pub stalled_ms: f64,
}

impl ImageStats {
    /// What happened between `earlier` and this.
    pub fn since(&self, earlier: &ImageStats) -> ImageStats {
        ImageStats {
            images: self.images - earlier.images,
            read_ms: self.read_ms - earlier.read_ms,
            decode_ms: self.decode_ms - earlier.decode_ms,
            upload_ms: self.upload_ms - earlier.upload_ms,
            stalled_ms: self.stalled_ms - earlier.stalled_ms,
        }
    }
}

/// Decoded pixels, as they upload.
pub(crate) enum Pixels {
    /// Premultiplied RGBA, row by row.
    Rgba(Vec<u8>),
    /// A KTX2 file's bytes and where each BC7 mip level sits in them,
    /// largest first.
    Bc7 {
        file: Vec<u8>,
        levels: Vec<Range<usize>>,
    },
    /// Samples that aren't colour, row by row, sampled as they are.
    Plane {
        format: PlaneFormat,
        bytes: Arc<[u8]>,
    },
}

/// What each pixel of a plane holds: one or two channels of 8 or 16 bits.
/// Video keeps brightness and colour in planes like these, and a material
/// turns them into colour.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum PlaneFormat {
    R8,
    Rg8,
    /// Native-endian 16-bit samples.
    R16,
    Rg16,
}

impl PlaneFormat {
    pub fn bytes_per_pixel(self) -> usize {
        match self {
            PlaneFormat::R8 => 1,
            PlaneFormat::Rg8 | PlaneFormat::R16 => 2,
            PlaneFormat::Rg16 => 4,
        }
    }
}

/// An image's pixels.
pub struct Bitmap {
    pub width: u32,
    pub height: u32,
    pub(crate) pixels: Pixels,
    /// Kept apart from the pixels once decoded: it outlives them.
    mask: Option<AlphaMask>,
}

impl Bitmap {
    /// RGBA pixels the app made, row by row, `width * height * 4` bytes.
    /// Straight alpha is premultiplied here, as a file's would be.
    pub fn rgba(
        width: u32,
        height: u32,
        mut pixels: Vec<u8>,
        alpha: Alpha,
    ) -> Result<Bitmap, String> {
        if pixels.len() != width as usize * height as usize * 4 {
            return Err(format!(
                "{} bytes of pixels for a {width}x{height} image",
                pixels.len()
            ));
        }
        if alpha == Alpha::Straight {
            premultiply(&mut pixels);
        }
        Ok(Bitmap {
            width,
            height,
            pixels: Pixels::Rgba(pixels),
            mask: None,
        })
    }

    /// A plane of samples the app made, row by row with no padding: one
    /// of a video picture's, say. A plane samples as it is, with no alpha
    /// to premultiply, and a channel it lacks reads as 0.
    pub fn plane(
        width: u32,
        height: u32,
        format: PlaneFormat,
        bytes: Vec<u8>,
    ) -> Result<Bitmap, String> {
        if bytes.len() != width as usize * height as usize * format.bytes_per_pixel() {
            return Err(format!(
                "{} bytes for a {width}x{height} plane of {format:?}",
                bytes.len()
            ));
        }
        Ok(Bitmap {
            width,
            height,
            pixels: Pixels::Plane {
                format,
                bytes: bytes.into(),
            },
            mask: None,
        })
    }

    /// Bytes held: what counts against the memory budget.
    pub fn bytes(&self) -> usize {
        match &self.pixels {
            Pixels::Rgba(p) => p.len(),
            Pixels::Bc7 { file, .. } => file.len(),
            Pixels::Plane { bytes, .. } => bytes.len(),
        }
    }

    /// The largest level as RGBA, for a device that can't sample BC7.
    pub(crate) fn to_rgba(&self) -> Vec<u8> {
        match &self.pixels {
            Pixels::Rgba(p) => p.clone(),
            Pixels::Bc7 { file, levels } => {
                bc7_to_rgba(&file[levels[0].clone()], self.width, self.height)
            }
            Pixels::Plane { bytes, .. } => bytes.to_vec(),
        }
    }
}

/// Decode a level of BC7 blocks to RGBA.
fn bc7_to_rgba(blocks: &[u8], width: u32, height: u32) -> Vec<u8> {
    let (w, h) = (width as usize, height as usize);
    let mut out = vec![0u8; w * h * 4];
    let mut texels = [0u8; 4 * 4 * 4];
    for (i, block) in blocks.chunks_exact(16).enumerate() {
        let (bx, by) = (i % w.div_ceil(4), i / w.div_ceil(4));
        bcdec_rs::bc7(block, &mut texels, 4 * 4);
        // A block past the right or bottom edge holds texels outside the
        // image.
        for y in 0..4.min(h.saturating_sub(by * 4)) {
            let cols = 4.min(w - bx * 4);
            let at = ((by * 4 + y) * w + bx * 4) * 4;
            out[at..at + cols * 4].copy_from_slice(&texels[y * 16..y * 16 + cols * 4]);
        }
    }
    out
}

enum Slot {
    /// Waiting for or on a worker; `cancel` drops it there once freed.
    Queued {
        cancel: Arc<AtomicBool>,
    },
    /// Decoded, waiting for the window to take it.
    Decoded(Bitmap),
    /// The window has the pixels and is uploading them.
    Uploading {
        width: u32,
        height: u32,
    },
    Ready {
        width: u32,
        height: u32,
    },
    Failed,
    Freed,
}

struct Entry {
    slot: Slot,
    name: String,
    opts: ImageOptions,
    /// The alpha mask asked for in the options, once decoded.
    mask: Option<Arc<AlphaMask>>,
    /// Loaded with [`Images::load`]: the window uploads it before the next
    /// frame draws, rather than in the background.
    now: bool,
    /// Bytes counted against the budget until the upload lets them go.
    budgeted: usize,
    /// A copy of pixels the app made, premultiplied, for a window that
    /// loses its textures: there is no file to read them from again.
    made: Option<Made>,
}

/// Pixels an app made, kept: width, height, the plane's format or `None`
/// for RGBA, and the bytes.
type Made = (u32, u32, Option<PlaneFormat>, Arc<[u8]>);

/// Decoded bytes the workers may hold before waiting for uploads.
const BUDGET: usize = 64 << 20;

struct Budget {
    used: Mutex<usize>,
    freed: Condvar,
}

impl Budget {
    fn give_back(&self, bytes: usize) {
        if bytes == 0 {
            return;
        }
        let mut used = self.used.lock().unwrap_or_else(|p| p.into_inner());
        *used = used.saturating_sub(bytes);
        self.freed.notify_all();
    }
}

struct Job {
    id: usize,
    path: String,
    opts: ImageOptions,
    cancel: Arc<AtomicBool>,
}

/// A worker's result, with what it cost.
struct Done {
    id: usize,
    result: Result<Bitmap, String>,
    read_ms: f64,
    decode_ms: f64,
    stalled_ms: f64,
}

/// Worker threads decoding queued images.
struct Loader {
    jobs: mpsc::Sender<Job>,
    done: mpsc::Receiver<Done>,
    budget: Arc<Budget>,
}

impl Loader {
    fn new(vfs: Arc<Vfs>) -> Loader {
        let (jobs, rx) = mpsc::channel::<Job>();
        let rx = Arc::new(Mutex::new(rx));
        let (tx, done) = mpsc::channel();
        let budget = Arc::new(Budget {
            used: Mutex::new(0),
            freed: Condvar::new(),
        });
        let workers = std::thread::available_parallelism()
            .map_or(2, |n| n.get().saturating_sub(1))
            .clamp(1, 4);
        for i in 0..workers {
            let (rx, tx, vfs, budget) = (rx.clone(), tx.clone(), vfs.clone(), budget.clone());
            let _ = std::thread::Builder::new()
                .name(format!("image-{i}"))
                .spawn(move || loop {
                    let Ok(job) = rx.lock().unwrap_or_else(|p| p.into_inner()).recv() else {
                        return;
                    };
                    let mut done = Done {
                        id: job.id,
                        result: Err(String::new()),
                        read_ms: 0.0,
                        decode_ms: 0.0,
                        stalled_ms: 0.0,
                    };
                    {
                        let parked = Instant::now();
                        let mut used = budget.used.lock().unwrap_or_else(|p| p.into_inner());
                        // An image larger than the whole budget still gets
                        // through once the rest have uploaded.
                        while *used >= BUDGET && !job.cancel.load(Ordering::Relaxed) {
                            used = budget.freed.wait(used).unwrap_or_else(|p| p.into_inner());
                        }
                        done.stalled_ms = ms(parked);
                    }
                    if !job.cancel.load(Ordering::Relaxed) {
                        let started = Instant::now();
                        let bytes = vfs.read(&job.path);
                        done.read_ms = ms(started);
                        let started = Instant::now();
                        done.result = bytes.and_then(|b| decode(&job.path, b, job.opts));
                        done.decode_ms = ms(started);
                        if let Ok(b) = &done.result {
                            *budget.used.lock().unwrap_or_else(|p| p.into_inner()) += b.bytes();
                        }
                    }
                    if tx.send(done).is_err() {
                        return;
                    }
                });
        }
        Loader { jobs, done, budget }
    }
}

fn ms(since: Instant) -> f64 {
    since.elapsed().as_secs_f64() * 1000.0
}

const KTX2_ID: [u8; 12] = [
    0xAB, b'K', b'T', b'X', b' ', b'2', b'0', 0xBB, b'\r', b'\n', 0x1A, b'\n',
];
const VK_FORMAT_BC7_UNORM_BLOCK: u32 = 145;

fn decode(name: &str, bytes: Vec<u8>, opts: ImageOptions) -> Result<Bitmap, String> {
    Ok(with_mask(decode_pixels(name, bytes, opts.alpha)?, opts))
}

/// Keep the alpha mask the options ask for.
fn with_mask(mut bitmap: Bitmap, opts: ImageOptions) -> Bitmap {
    if opts.mask > 0 {
        bitmap.mask = Some(match &bitmap.pixels {
            // A plane has no alpha to keep.
            Pixels::Plane { .. } => return bitmap,
            Pixels::Rgba(p) => AlphaMask::reduce(p, bitmap.width, bitmap.height, opts.mask),
            // The smallest level still at least the mask's size, decoded.
            Pixels::Bc7 { file, levels } => {
                let long = bitmap.width.max(bitmap.height);
                let level = (0..levels.len())
                    .rev()
                    .find(|&i| (long >> i).max(1) >= opts.mask)
                    .unwrap_or(0);
                let (w, h) = (
                    (bitmap.width >> level).max(1),
                    (bitmap.height >> level).max(1),
                );
                let rgba = bc7_to_rgba(&file[levels[level].clone()], w, h);
                AlphaMask::reduce(&rgba, w, h, opts.mask)
            }
        });
    }
    bitmap
}

fn decode_pixels(name: &str, bytes: Vec<u8>, alpha: Alpha) -> Result<Bitmap, String> {
    if bytes.starts_with(&KTX2_ID) {
        return read_ktx2(name, bytes);
    }
    let decoded = image::load_from_memory(&bytes)
        .map_err(|e| format!("can't decode {name}: {e}"))?
        .into_rgba8();
    let (width, height) = decoded.dimensions();
    // The renderer blends premultiplied colour.
    Bitmap::rgba(width, height, decoded.into_raw(), alpha)
}

fn premultiply(pixels: &mut [u8]) {
    for px in pixels.chunks_exact_mut(4) {
        let a = px[3] as u16;
        for c in &mut px[..3] {
            *c = ((*c as u16 * a + 127) / 255) as u8;
        }
    }
}

/// A KTX2 file holding one 2D BC7 image and its mip levels, uncompressed
/// beyond BC7 itself.
fn read_ktx2(name: &str, file: Vec<u8>) -> Result<Bitmap, String> {
    let u32_at = |at: usize| -> u32 {
        file.get(at..at + 4)
            .map_or(0, |b| u32::from_le_bytes(b.try_into().unwrap()))
    };
    let u64_at = |at: usize| -> u64 {
        file.get(at..at + 8)
            .map_or(0, |b| u64::from_le_bytes(b.try_into().unwrap()))
    };
    let (width, height, count) = (u32_at(20), u32_at(24), u32_at(40) as usize);
    let simple = u32_at(28) == 0 && u32_at(32) == 0 && u32_at(36) == 1 && u32_at(44) == 0;
    if u32_at(12) != VK_FORMAT_BC7_UNORM_BLOCK || !simple || count == 0 || width == 0 || height == 0
    {
        return Err(format!(
            "{name}: only KTX2 files of one plain BC7 image load"
        ));
    }
    if file.len() < 80 + count * 24 {
        return Err(format!("{name}: KTX2 file cut short"));
    }
    let mut levels = Vec::with_capacity(count);
    for i in 0..count {
        let (at, len) = (u64_at(80 + i * 24) as usize, u64_at(88 + i * 24) as usize);
        let (w, h) = ((width >> i).max(1), (height >> i).max(1));
        let want = w.div_ceil(4) as usize * h.div_ceil(4) as usize * 16;
        if len != want || at.checked_add(len).is_none_or(|end| end > file.len()) {
            return Err(format!("{name}: mip level {i} is damaged"));
        }
        levels.push(at..at + len);
    }
    Ok(Bitmap {
        width,
        height,
        pixels: Pixels::Bc7 { file, levels },
        mask: None,
    })
}

/// An image to upload, taken from [`Images::take_decoded`].
pub(crate) struct Upload {
    pub image: Image,
    pub bitmap: Bitmap,
    pub opts: ImageOptions,
}

pub struct Images {
    vfs: Arc<Vfs>,
    /// The folder image names are relative to.
    dir: String,
    list: Vec<Entry>,
    by_name: HashMap<(String, ImageOptions), usize>,
    loader: Option<Loader>,
    /// Images on or waiting for a worker.
    queued: usize,
    /// Images asked for and not yet ready or failed.
    waiting: usize,
    /// Images freed: no longer counted in progress.
    freed: usize,
    /// Freed since the window last asked, for it to drop their textures.
    freed_ids: Vec<Image>,
    /// Given new pixels since the window last asked, for it to drop their
    /// old textures.
    replaced_ids: Vec<Image>,
    stats: ImageStats,
}

impl Images {
    pub fn new(vfs: Arc<Vfs>, dir: &str) -> Images {
        Images {
            vfs,
            dir: dir.trim_matches('/').to_string(),
            list: Vec::new(),
            by_name: HashMap::new(),
            loader: None,
            queued: 0,
            waiting: 0,
            freed: 0,
            freed_ids: Vec::new(),
            replaced_ids: Vec::new(),
            stats: ImageStats::default(),
        }
    }

    fn path(&self, name: &str) -> String {
        if self.dir.is_empty() {
            name.to_string()
        } else {
            format!("{}/{name}", self.dir)
        }
    }

    /// An image's width and height in pixels, once it can draw. One that
    /// uploads before the next frame draws has its size from the moment it
    /// has pixels, so an image given new pixels every frame always has one.
    pub fn size(&self, id: Image) -> Option<(u32, u32)> {
        let entry = self.list.get(id.0)?;
        match &entry.slot {
            &Slot::Ready { width, height } => Some((width, height)),
            Slot::Decoded(b) if entry.now => Some((b.width, b.height)),
            _ => None,
        }
    }

    /// An image's size once decoded, whether or not it has uploaded yet.
    pub(crate) fn dims(&self, id: Image) -> Option<(u32, u32)> {
        match self.list.get(id.0).map(|e| &e.slot) {
            Some(Slot::Decoded(b)) => Some((b.width, b.height)),
            Some(&Slot::Uploading { width, height } | &Slot::Ready { width, height }) => {
                Some((width, height))
            }
            _ => None,
        }
    }

    /// The alpha mask an image was loaded to keep, once it has decoded.
    pub fn mask(&self, id: Image) -> Option<Arc<AlphaMask>> {
        let entry = self.list.get(id.0)?;
        if matches!(entry.slot, Slot::Freed) {
            return None;
        }
        entry.mask.clone()
    }

    /// How many images were asked for; their ids run from 0.
    pub fn len(&self) -> usize {
        self.list.len()
    }

    pub fn is_empty(&self) -> bool {
        self.list.is_empty()
    }

    /// Load an image now, once per name. An image already queued by
    /// [`preload`](Self::preload) is waited for.
    pub fn load(&mut self, name: &str) -> Result<Image, String> {
        self.load_with(name, ImageOptions::default())
    }

    /// [`load`](Self::load) with options. Once per name and options:
    /// loading one file two ways gives two images.
    pub fn load_with(&mut self, name: &str, opts: ImageOptions) -> Result<Image, String> {
        let key = (name.to_string(), opts);
        if let Some(&id) = self.by_name.get(&key) {
            while matches!(self.list[id].slot, Slot::Queued { .. }) {
                self.collect(true);
            }
            let entry = &mut self.list[id];
            return match entry.slot {
                Slot::Failed => Err(format!("{name} failed to load")),
                // Waited for, so it draws as soon as one loaded now would.
                _ => {
                    entry.now = true;
                    Ok(Image(id))
                }
            };
        }
        let path = self.path(name);
        let mut bitmap = decode(&path, self.vfs.read(&path)?, opts)?;
        let id = self.list.len();
        self.list.push(Entry {
            mask: bitmap.mask.take().map(Arc::new),
            slot: Slot::Decoded(bitmap),
            name: name.to_string(),
            opts,
            now: true,
            budgeted: 0,
            made: None,
        });
        self.waiting += 1;
        self.by_name.insert(key, id);
        Ok(Image(id))
    }

    /// Queue an image to load in the background, once per name. It draws
    /// as nothing until it's ready.
    pub fn preload(&mut self, name: &str) -> Image {
        self.preload_with(name, ImageOptions::default())
    }

    /// [`preload`](Self::preload) with options.
    pub fn preload_with(&mut self, name: &str, opts: ImageOptions) -> Image {
        let key = (name.to_string(), opts);
        if let Some(&id) = self.by_name.get(&key) {
            return Image(id);
        }
        let id = self.list.len();
        self.list.push(Entry {
            mask: None,
            slot: Slot::Failed,
            name: name.to_string(),
            opts,
            now: false,
            budgeted: 0,
            made: None,
        });
        self.waiting += 1;
        self.queue(id);
        self.by_name.insert(key, id);
        Image(id)
    }

    /// Hand an entry to the workers.
    fn queue(&mut self, id: usize) {
        let cancel = Arc::new(AtomicBool::new(false));
        let job = Job {
            id,
            path: self.path(&self.list[id].name),
            opts: self.list[id].opts,
            cancel: cancel.clone(),
        };
        let vfs = self.vfs.clone();
        let loader = self.loader.get_or_insert_with(|| Loader::new(vfs));
        let _ = loader.jobs.send(job);
        self.list[id].slot = Slot::Queued { cancel };
        self.queued += 1;
    }

    /// Let an image go. One still loading is dropped wherever it has got
    /// to, and its id draws as nothing from now on. Loading the same name
    /// again gives a new image.
    pub fn free(&mut self, id: Image) {
        let Some(entry) = self.list.get_mut(id.0) else {
            return;
        };
        let slot = std::mem::replace(&mut entry.slot, Slot::Freed);
        match slot {
            Slot::Freed => return,
            Slot::Queued { cancel } => {
                cancel.store(true, Ordering::Relaxed);
                // A worker parked on the budget wakes to see it.
                if let Some(l) = &self.loader {
                    l.budget.freed.notify_all();
                }
                self.waiting -= 1;
            }
            Slot::Decoded(_) | Slot::Uploading { .. } => self.waiting -= 1,
            Slot::Ready { .. } | Slot::Failed => {}
        }
        entry.mask = None;
        entry.made = None;
        let budgeted = std::mem::take(&mut entry.budgeted);
        if let Some(l) = &self.loader {
            l.budget.give_back(budgeted);
        }
        let key = (entry.name.clone(), entry.opts);
        if self.by_name.get(&key) == Some(&id.0) {
            self.by_name.remove(&key);
        }
        self.freed += 1;
        self.freed_ids.push(id);
    }

    /// Add an image from pixels the app made, under a name that
    /// [`load`](Self::load) then finds. It uploads before the next frame
    /// draws. A name already in use gets the new pixels, as with
    /// [`replace`](Self::replace), and keeps its handle.
    pub fn insert(&mut self, name: &str, bitmap: Bitmap, opts: ImageOptions) -> Image {
        let key = (name.to_string(), opts);
        if let Some(&id) = self.by_name.get(&key) {
            self.replace(Image(id), bitmap);
            return Image(id);
        }
        let id = self.list.len();
        self.list.push(Entry {
            mask: None,
            slot: Slot::Failed,
            name: name.to_string(),
            opts,
            now: true,
            budgeted: 0,
            made: None,
        });
        self.waiting += 1;
        self.set_pixels(id, bitmap);
        self.by_name.insert(key, id);
        Image(id)
    }

    /// Give an image new pixels, which may be another size. Its handle
    /// stays the same, and it draws its old pixels until the new ones
    /// upload before the next frame. A freed image stays freed.
    pub fn replace(&mut self, id: Image, bitmap: Bitmap) {
        let Some(entry) = self.list.get_mut(id.0) else {
            return;
        };
        match &entry.slot {
            Slot::Freed => return,
            // The worker's result is dropped when it comes.
            Slot::Queued { cancel } => cancel.store(true, Ordering::Relaxed),
            Slot::Decoded(_) | Slot::Uploading { .. } => {}
            Slot::Ready { .. } | Slot::Failed => {
                self.waiting += 1;
                self.replaced_ids.push(id);
            }
        }
        let budgeted = std::mem::take(&mut entry.budgeted);
        if let Some(l) = &self.loader {
            l.budget.give_back(budgeted);
        }
        entry.now = true;
        self.set_pixels(id.0, bitmap);
    }

    fn set_pixels(&mut self, id: usize, bitmap: Bitmap) {
        let mut bitmap = with_mask(bitmap, self.list[id].opts);
        let entry = &mut self.list[id];
        entry.made = match &bitmap.pixels {
            Pixels::Rgba(p) => Some((bitmap.width, bitmap.height, None, p.as_slice().into())),
            // Shared, not copied: a video's planes are replaced every frame.
            Pixels::Plane { format, bytes } => {
                Some((bitmap.width, bitmap.height, Some(*format), bytes.clone()))
            }
            Pixels::Bc7 { .. } => None,
        };
        entry.mask = bitmap.mask.take().map(Arc::new);
        entry.slot = Slot::Decoded(bitmap);
    }

    /// Images ready and asked for, for a loading bar. Ready means drawable:
    /// on the GPU, not only decoded. Freed images don't count.
    pub fn progress(&self) -> (usize, usize) {
        let total = self.list.len() - self.freed;
        (total - self.waiting, total)
    }

    /// Loading's running totals.
    pub fn stats(&self) -> ImageStats {
        self.stats
    }

    /// Take in what the workers have decoded. With `wait`, block for at
    /// least one if any are on the workers.
    pub fn collect(&mut self, wait: bool) {
        let Some(loader) = &self.loader else {
            return;
        };
        let mut first = wait && self.queued > 0;
        loop {
            let next = if first {
                first = false;
                loader.done.recv().ok()
            } else {
                loader.done.try_recv().ok()
            };
            let Some(done) = next else {
                break;
            };
            self.queued -= 1;
            let entry = &mut self.list[done.id];
            // Freed, or given new pixels, while it was on a worker.
            if !matches!(entry.slot, Slot::Queued { .. }) {
                if let Ok(b) = &done.result {
                    loader.budget.give_back(b.bytes());
                }
                continue;
            }
            self.stats.images += 1;
            self.stats.read_ms += done.read_ms;
            self.stats.decode_ms += done.decode_ms;
            self.stats.stalled_ms += done.stalled_ms;
            entry.slot = match done.result {
                Ok(mut b) => {
                    entry.budgeted = b.bytes();
                    if let Some(mask) = b.mask.take() {
                        entry.mask = Some(Arc::new(mask));
                    }
                    Slot::Decoded(b)
                }
                Err(e) => {
                    crate::log_w!("Images", "{e}");
                    self.waiting -= 1;
                    Slot::Failed
                }
            };
        }
    }

    /// Images loaded with [`load`](Self::load) and not yet uploaded, for
    /// the window to upload before it draws.
    pub(crate) fn decoded_now(&self) -> impl Iterator<Item = (Image, &Bitmap, ImageOptions)> {
        self.list
            .iter()
            .enumerate()
            .filter_map(|(id, e)| match &e.slot {
                Slot::Decoded(b) if e.now => Some((Image(id), b, e.opts)),
                _ => None,
            })
    }

    /// Take every decoded image's pixels to upload.
    pub(crate) fn take_decoded(&mut self) -> Vec<Upload> {
        let mut out = Vec::new();
        for (id, entry) in self.list.iter_mut().enumerate() {
            let Slot::Decoded(b) = &entry.slot else {
                continue;
            };
            let (width, height) = (b.width, b.height);
            let Slot::Decoded(bitmap) =
                std::mem::replace(&mut entry.slot, Slot::Uploading { width, height })
            else {
                unreachable!()
            };
            out.push(Upload {
                image: Image(id),
                bitmap,
                opts: entry.opts,
            });
        }
        out
    }

    /// The window finished with an image taken from
    /// [`take_decoded`](Self::take_decoded): it draws from now on, or
    /// failed. False when the image was freed meanwhile, so the window
    /// drops what it made.
    pub(crate) fn uploaded(&mut self, id: Image, ok: bool, upload_ms: f64) -> bool {
        let Some(entry) = self.list.get_mut(id.0) else {
            return false;
        };
        let Slot::Uploading { width, height } = entry.slot else {
            return false;
        };
        entry.slot = if ok {
            Slot::Ready { width, height }
        } else {
            crate::log_w!("Images", "{} failed to upload", entry.name);
            Slot::Failed
        };
        self.waiting -= 1;
        self.stats.upload_ms += upload_ms;
        let budgeted = std::mem::take(&mut entry.budgeted);
        if let Some(l) = &self.loader {
            l.budget.give_back(budgeted);
        }
        true
    }

    /// Images freed since the last call.
    pub(crate) fn take_freed(&mut self) -> Vec<Image> {
        std::mem::take(&mut self.freed_ids)
    }

    /// Images given new pixels since the last call, whose old textures go.
    pub(crate) fn take_replaced(&mut self) -> Vec<Image> {
        std::mem::take(&mut self.replaced_ids)
    }

    /// Load every image again from its file, for a window that lost its
    /// textures moving to another GPU. They stream in the background, even
    /// those first loaded with [`load`](Self::load), rather than all
    /// uploading in one frame.
    pub(crate) fn reload(&mut self) {
        for id in 0..self.list.len() {
            if matches!(
                self.list[id].slot,
                Slot::Ready { .. } | Slot::Uploading { .. }
            ) {
                self.list[id].now = false;
            }
            match self.list[id].slot {
                Slot::Ready { .. } | Slot::Uploading { .. } if self.list[id].made.is_some() => {
                    if matches!(self.list[id].slot, Slot::Ready { .. }) {
                        self.waiting += 1;
                    }
                    let (width, height, format, bytes) =
                        self.list[id].made.clone().expect("matched");
                    let pixels = match format {
                        Some(format) => Pixels::Plane { format, bytes },
                        None => Pixels::Rgba(bytes.to_vec()),
                    };
                    self.list[id].slot = Slot::Decoded(Bitmap {
                        width,
                        height,
                        pixels,
                        mask: None,
                    });
                }
                Slot::Ready { .. } => {
                    self.waiting += 1;
                    self.queue(id);
                }
                // Its pixels went with the old GPU's uploads.
                Slot::Uploading { .. } => {
                    let budgeted = std::mem::take(&mut self.list[id].budgeted);
                    if let Some(l) = &self.loader {
                        l.budget.give_back(budgeted);
                    }
                    self.queue(id);
                }
                _ => {}
            }
        }
    }

    #[cfg(test)]
    fn rgba(&self, id: Image) -> Option<&[u8]> {
        match &self.list.get(id.0)?.slot {
            Slot::Decoded(Bitmap {
                pixels: Pixels::Rgba(p),
                ..
            }) => Some(p),
            _ => None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn png(w: u32, h: u32) -> Vec<u8> {
        let img = image::RgbaImage::from_pixel(w, h, image::Rgba([255, 0, 0, 128]));
        let mut out = std::io::Cursor::new(Vec::new());
        img.write_to(&mut out, image::ImageFormat::Png).unwrap();
        out.into_inner()
    }

    /// A KTX2 file of `levels` BC7 levels for a `w`x`h` image, every block
    /// a solid colour.
    fn ktx2(w: u32, h: u32, levels: u32) -> Vec<u8> {
        // Mode 6 with every endpoint and index zero: transparent black.
        let block = {
            let mut b = [0u8; 16];
            b[0] = 0x40;
            b
        };
        let mut data = Vec::new();
        let mut index = Vec::new();
        let start = 80 + levels as usize * 24;
        for i in 0..levels {
            let (lw, lh) = ((w >> i).max(1), (h >> i).max(1));
            let n = (lw.div_ceil(4) * lh.div_ceil(4)) as usize;
            index.push(((start + data.len()) as u64, (n * 16) as u64));
            for _ in 0..n {
                data.extend_from_slice(&block);
            }
        }
        let mut f = KTX2_ID.to_vec();
        for v in [VK_FORMAT_BC7_UNORM_BLOCK, 1, w, h, 0, 0, 1, levels, 0] {
            f.extend_from_slice(&v.to_le_bytes());
        }
        f.resize(80, 0);
        for (at, len) in index {
            f.extend_from_slice(&at.to_le_bytes());
            f.extend_from_slice(&len.to_le_bytes());
            f.extend_from_slice(&len.to_le_bytes());
        }
        f.extend_from_slice(&data);
        f
    }

    /// Test files in a folder of the test's own: tests run in parallel, and
    /// one rewriting a shared file could be read half written.
    fn vfs(test: &str) -> Arc<Vfs> {
        let dir = std::env::temp_dir().join(format!("stage-images-{}-{test}", std::process::id()));
        std::fs::create_dir_all(dir.join("img")).unwrap();
        for i in 0..8 {
            std::fs::write(dir.join(format!("img/{i}.png")), png(4 + i, 4)).unwrap();
        }
        std::fs::write(dir.join("img/tex.ktx2"), ktx2(10, 6, 4)).unwrap();
        Arc::new(Vfs::dir(dir))
    }

    /// What a window does: take the decoded images and say they uploaded.
    fn upload_all(images: &mut Images) -> Vec<Upload> {
        let ups = images.take_decoded();
        for u in &ups {
            images.uploaded(u.image, true, 0.0);
        }
        ups
    }

    fn settle(images: &mut Images) {
        while images.queued > 0 {
            images.collect(true);
        }
        upload_all(images);
    }

    #[test]
    fn load_premultiplies() {
        let mut images = Images::new(vfs("load_premultiplies"), "img");
        let id = images.load("0.png").unwrap();
        assert_eq!(images.dims(id), Some((4, 4)));
        assert_eq!(&images.rgba(id).unwrap()[..4], &[128, 0, 0, 128]);
        assert_eq!(images.load("0.png").unwrap(), id);
        assert!(images.load("missing.png").is_err());
    }

    #[test]
    fn a_plane_is_kept_as_it_is() {
        assert!(Bitmap::plane(4, 2, PlaneFormat::Rg16, vec![0; 31]).is_err());
        let mut images = Images::new(vfs("a_plane_is_kept_as_it_is"), "img");
        let bytes: Vec<u8> = (0..8).collect();
        let plane = Bitmap::plane(4, 2, PlaneFormat::R8, bytes.clone()).unwrap();
        let mask = ImageOptions {
            mask: 4,
            ..ImageOptions::default()
        };
        let id = images.insert("luma", plane, mask);
        assert_eq!(images.dims(id), Some((4, 2)));
        assert!(images.mask(id).is_none());
        // Kept for a window that loses its textures, and given back whole.
        images.reload();
        let Some(Slot::Decoded(b)) = images.list.get(id.0).map(|e| &e.slot) else {
            panic!("not decoded");
        };
        assert!(
            matches!(&b.pixels, Pixels::Plane { format: PlaneFormat::R8, bytes: p } if **p == *bytes)
        );
    }

    #[test]
    fn premultiplied_loads_as_it_is() {
        let mut images = Images::new(vfs("premultiplied_loads_as_it_is"), "img");
        let pma = ImageOptions {
            alpha: Alpha::Premultiplied,
            ..ImageOptions::default()
        };
        let straight = images.load("0.png").unwrap();
        let loaded = images.load_with("0.png", pma).unwrap();
        assert_ne!(straight, loaded);
        assert_eq!(&images.rgba(loaded).unwrap()[..4], &[255, 0, 0, 128]);
        assert_eq!(images.load_with("0.png", pma).unwrap(), loaded);

        let queued = images.preload_with("1.png", pma);
        while images.queued > 0 {
            images.collect(true);
        }
        assert_eq!(&images.rgba(queued).unwrap()[..4], &[255, 0, 0, 128]);
    }

    #[test]
    fn masks_outlive_the_pixels() {
        let mut images = Images::new(vfs("masks_outlive_the_pixels"), "img");
        let opts = ImageOptions {
            mask: 2,
            ..ImageOptions::default()
        };
        // 7x4 halves to 2x1, every pixel half see-through.
        let id = images.preload_with("3.png", opts);
        let tex = images.preload_with("tex.ktx2", opts);
        assert_eq!(images.mask(id), None);
        settle(&mut images);
        let mask = images.mask(id).unwrap();
        assert_eq!((mask.width, mask.height), (2, 1));
        assert_eq!(mask.alpha, vec![128, 128]);
        assert_eq!(mask.at(0.9, 0.5), 128);
        assert_eq!(mask.at(1.5, 0.5), 0);
        // BC7 from the smallest level at least that size: transparent.
        let mask = images.mask(tex).unwrap();
        assert_eq!((mask.width, mask.height), (2, 1));
        assert_eq!(mask.alpha, vec![0, 0]);
        // No mask unless asked; none once freed.
        let plain = images.load("0.png").unwrap();
        assert_eq!(images.mask(plain), None);
        images.free(id);
        assert_eq!(images.mask(id), None);
    }

    #[test]
    fn reduce_averages_what_each_value_covers() {
        // 4x2: left half opaque, right half clear, reduced to 2x1.
        let mut rgba = vec![0u8; 4 * 2 * 4];
        for y in 0..2 {
            for x in 0..2 {
                rgba[(y * 4 + x) * 4 + 3] = 255;
            }
        }
        let m = AlphaMask::reduce(&rgba, 4, 2, 2);
        assert_eq!((m.width, m.height, m.alpha), (2, 1, vec![255, 0]));
        // Never larger than the image.
        assert_eq!(AlphaMask::reduce(&rgba, 4, 2, 64).width, 4);
    }

    #[test]
    fn preload_decodes_in_the_background() {
        let mut images = Images::new(vfs("preload_decodes_in_the_background"), "img");
        let ids: Vec<_> = (0..8)
            .map(|i| images.preload(&format!("{i}.png")))
            .collect();
        assert_eq!(images.progress(), (0, 8));
        // Waiting on one by name works while the rest stream in.
        assert_eq!(images.load("7.png").unwrap(), ids[7]);
        settle(&mut images);
        assert_eq!(images.progress(), (8, 8));
        assert_eq!(images.size(ids[3]), Some((7, 4)));
        assert!(images.stats().images == 8);
    }

    #[test]
    fn ready_means_uploaded() {
        let mut images = Images::new(vfs("ready_means_uploaded"), "img");
        let id = images.preload("2.png");
        while images.queued > 0 {
            images.collect(true);
        }
        // Decoded but not on the GPU: not ready, and no size yet.
        assert_eq!(images.progress(), (0, 1));
        assert_eq!(images.size(id), None);
        let ups = images.take_decoded();
        assert_eq!(ups.len(), 1);
        assert_eq!(images.progress(), (0, 1));
        assert!(images.uploaded(id, true, 1.5));
        assert_eq!(images.progress(), (1, 1));
        assert_eq!(images.size(id), Some((6, 4)));
        assert_eq!(images.stats().upload_ms, 1.5);
    }

    #[test]
    fn uploads_give_the_budget_back() {
        let mut images = Images::new(vfs("uploads_give_the_budget_back"), "img");
        images.preload("3.png");
        while images.queued > 0 {
            images.collect(true);
        }
        let used = || *images.loader.as_ref().unwrap().budget.used.lock().unwrap();
        assert_eq!(used(), 7 * 4 * 4);
        upload_all(&mut images);
        let used = *images.loader.as_ref().unwrap().budget.used.lock().unwrap();
        assert_eq!(used, 0);
    }

    #[test]
    fn freeing_at_any_stage() {
        let mut images = Images::new(vfs("freeing_at_any_stage"), "img");
        let queued = images.preload("0.png");
        images.free(queued);
        let decoded = images.preload("1.png");
        while images.queued > 0 {
            images.collect(true);
        }
        images.free(decoded);
        let uploading = images.preload("2.png");
        while images.queued > 0 {
            images.collect(true);
        }
        let ups = images.take_decoded();
        images.free(uploading);
        // The window learns it was freed and drops its texture.
        assert!(!images.uploaded(ups[0].image, true, 0.0));
        let ready = images.load("3.png").unwrap();
        upload_all(&mut images);
        images.free(ready);

        assert_eq!(images.progress(), (0, 0));
        assert_eq!(images.take_freed(), vec![queued, decoded, uploading, ready]);
        assert_eq!(images.size(ready), None);
        let used = *images.loader.as_ref().unwrap().budget.used.lock().unwrap();
        assert_eq!(used, 0);
        // The name loads afresh.
        assert_ne!(images.load("3.png").unwrap(), ready);
    }

    #[test]
    fn reload_after_a_gpu_move() {
        let mut images = Images::new(vfs("reload_after_a_gpu_move"), "img");
        let ids = [images.load("4.png").unwrap(), images.preload("5.png")];
        settle(&mut images);
        assert_eq!(images.progress(), (2, 2));
        images.reload();
        assert_eq!(images.progress(), (0, 2));
        settle(&mut images);
        assert_eq!(images.progress(), (2, 2));
        assert_eq!(images.size(ids[0]), Some((8, 4)));
    }

    #[test]
    fn ktx2_bc7_loads_as_it_is() {
        let mut images = Images::new(vfs("ktx2_bc7_loads_as_it_is"), "img");
        let id = images.load("tex.ktx2").unwrap();
        let ups = images.take_decoded();
        let b = &ups[0].bitmap;
        assert_eq!((b.width, b.height), (10, 6));
        let Pixels::Bc7 { levels, .. } = &b.pixels else {
            panic!("not BC7");
        };
        // 3x2 blocks, then 2x1, 1x1 and 1x1.
        let sizes: Vec<_> = levels.iter().map(|l| l.len()).collect();
        assert_eq!(sizes, [96, 32, 16, 16]);
        let rgba = b.to_rgba();
        assert_eq!(rgba.len(), 10 * 6 * 4);
        assert!(rgba.iter().all(|&c| c == 0));
        assert!(images.uploaded(id, true, 0.0));
    }

    #[test]
    fn damaged_ktx2_fails() {
        let mut file = ktx2(8, 8, 1);
        file.truncate(file.len() - 1);
        assert!(read_ktx2("x", file).is_err());
        let mut file = ktx2(8, 8, 1);
        file[12] = 0;
        assert!(read_ktx2("x", file).is_err());
    }

    fn red(w: u32, h: u32) -> Bitmap {
        Bitmap::rgba(
            w,
            h,
            [255, 0, 0, 128].repeat((w * h) as usize),
            Alpha::Straight,
        )
        .unwrap()
    }

    #[test]
    fn pixels_the_app_made_load_by_name() {
        let mut images = Images::new(vfs("pixels_the_app_made_load_by_name"), "img");
        let id = images.insert("hero.aseprite", red(3, 2), ImageOptions::default());
        // Premultiplied, as a file's pixels would be.
        assert_eq!(&images.rgba(id).unwrap()[..4], &[128, 0, 0, 128]);
        assert_eq!(images.load("hero.aseprite"), Ok(id));
        assert_eq!(images.progress(), (0, 1));
        upload_all(&mut images);
        assert_eq!(images.size(id), Some((3, 2)));
        assert!(Bitmap::rgba(3, 2, vec![0; 4], Alpha::Straight).is_err());
    }

    #[test]
    fn replacing_keeps_the_handle_and_drops_the_old_texture() {
        let mut images = Images::new(vfs("replacing_keeps_the_handle"), "img");
        let id = images.insert("a", red(3, 2), ImageOptions::default());
        upload_all(&mut images);
        images.replace(id, red(5, 5));
        // It draws at its new size on the frame that uploads it.
        assert_eq!(images.size(id), Some((5, 5)));
        assert_eq!(images.take_replaced(), vec![id]);
        assert_eq!(images.progress(), (0, 1));
        assert_eq!(images.insert("a", red(4, 4), ImageOptions::default()), id);
        // Still waiting on its first upload: no old texture to drop.
        assert_eq!(images.take_replaced(), vec![]);
        upload_all(&mut images);
        assert_eq!(images.size(id), Some((4, 4)));
        assert_eq!(images.progress(), (1, 1));
    }

    #[test]
    fn a_worker_result_after_a_replace_is_dropped() {
        let mut images = Images::new(vfs("a_worker_result_after_a_replace"), "img");
        let id = images.preload("2.png");
        images.replace(id, red(9, 9));
        settle(&mut images);
        assert_eq!(images.size(id), Some((9, 9)));
        assert_eq!(images.progress(), (1, 1));
    }

    #[test]
    fn made_pixels_come_back_after_losing_the_gpu() {
        let mut images = Images::new(vfs("made_pixels_come_back"), "img");
        let id = images.insert("a", red(3, 2), ImageOptions::default());
        upload_all(&mut images);
        images.reload();
        assert_eq!(images.progress(), (0, 1));
        assert_eq!(&images.rgba(id).unwrap()[..4], &[128, 0, 0, 128]);
        upload_all(&mut images);
        assert_eq!(images.size(id), Some((3, 2)));
        images.free(id);
        assert!(images.list[id.0].made.is_none());
    }
}
