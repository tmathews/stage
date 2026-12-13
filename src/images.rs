//! Images: read through the app's file system, decoded to premultiplied
//! RGBA, and kept in memory. The window uploads each to the GPU before the
//! frame that first needs it.
//!
//! [`Images::load`] decodes on the spot, which suits a small game. A larger
//! one calls [`Images::preload`] for a level's images, draws a loading screen
//! from [`Images::progress`], and lets worker threads decode them. Decoded
//! pixels waiting to be collected are capped by a memory budget, so queueing
//! a thousand images doesn't decode them all into memory at once.
//!
//! An image exported already premultiplied (such as a Spine atlas page with
//! `pma: true`) loads as [`Alpha::Premultiplied`], so its pixels aren't
//! multiplied a second time and drawn with dark fringes.

use std::collections::HashMap;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::mpsc;
use std::sync::{Arc, Condvar, Mutex};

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

/// An image's pixels.
pub struct Bitmap {
    pub width: u32,
    pub height: u32,
    /// Premultiplied RGBA.
    pub(crate) pixels: Vec<u8>,
}

enum Slot {
    Pending,
    Ready(Bitmap),
    Failed,
}

/// Decoded bytes a worker may hold before waiting for them to be collected.
const BUDGET: usize = 64 << 20;

struct Budget {
    used: Mutex<usize>,
    freed: Condvar,
}

/// Worker threads decoding queued images.
struct Loader {
    jobs: mpsc::Sender<(usize, String, Alpha)>,
    done: mpsc::Receiver<(usize, Result<Bitmap, String>)>,
    budget: Arc<Budget>,
}

impl Loader {
    fn new(vfs: Arc<Vfs>) -> Loader {
        let (jobs, rx) = mpsc::channel::<(usize, String, Alpha)>();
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
                    let Ok((id, name, alpha)) = rx.lock().unwrap_or_else(|p| p.into_inner()).recv()
                    else {
                        return;
                    };
                    {
                        let mut used = budget.used.lock().unwrap_or_else(|p| p.into_inner());
                        while *used >= BUDGET {
                            used = budget.freed.wait(used).unwrap_or_else(|p| p.into_inner());
                        }
                    }
                    let result = decode(&vfs, &name, alpha);
                    if let Ok(b) = &result {
                        *budget.used.lock().unwrap_or_else(|p| p.into_inner()) += b.pixels.len();
                    }
                    if tx.send((id, result)).is_err() {
                        return;
                    }
                });
        }
        Loader { jobs, done, budget }
    }
}

fn decode(vfs: &Vfs, name: &str, alpha: Alpha) -> Result<Bitmap, String> {
    let bytes = vfs.read(name)?;
    let decoded = image::load_from_memory(&bytes)
        .map_err(|e| format!("can't decode {name}: {e}"))?
        .into_rgba8();
    let (width, height) = decoded.dimensions();
    // The renderer blends premultiplied colour.
    let mut pixels = decoded.into_raw();
    if alpha == Alpha::Premultiplied {
        return Ok(Bitmap {
            width,
            height,
            pixels,
        });
    }
    for px in pixels.chunks_exact_mut(4) {
        let a = px[3] as u16;
        for c in &mut px[..3] {
            *c = ((*c as u16 * a + 127) / 255) as u8;
        }
    }
    Ok(Bitmap {
        width,
        height,
        pixels,
    })
}

pub struct Images {
    vfs: Arc<Vfs>,
    /// The folder image names are relative to.
    dir: String,
    list: Vec<Slot>,
    by_name: HashMap<(String, Alpha), usize>,
    loader: Option<Loader>,
    pending: AtomicUsize,
}

impl Images {
    pub fn new(vfs: Arc<Vfs>, dir: &str) -> Images {
        Images {
            vfs,
            dir: dir.trim_matches('/').to_string(),
            list: Vec::new(),
            by_name: HashMap::new(),
            loader: None,
            pending: AtomicUsize::new(0),
        }
    }

    fn path(&self, name: &str) -> String {
        if self.dir.is_empty() {
            name.to_string()
        } else {
            format!("{}/{name}", self.dir)
        }
    }

    /// An image's pixels, once decoded.
    pub fn get(&self, id: Image) -> Option<&Bitmap> {
        match self.list.get(id.0) {
            Some(Slot::Ready(b)) => Some(b),
            _ => None,
        }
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
        self.load_as(name, Alpha::Straight)
    }

    /// [`load`](Self::load) for a file whose colour is stored as `alpha`.
    /// Once per name and alpha: loading both ways gives two images.
    pub fn load_as(&mut self, name: &str, alpha: Alpha) -> Result<Image, String> {
        let key = (name.to_string(), alpha);
        if let Some(&id) = self.by_name.get(&key) {
            while matches!(self.list[id], Slot::Pending) {
                self.collect(true);
            }
            return match self.list[id] {
                Slot::Ready(_) => Ok(Image(id)),
                _ => Err(format!("{name} failed to load")),
            };
        }
        let bitmap = decode(&self.vfs, &self.path(name), alpha)?;
        let id = self.list.len();
        self.list.push(Slot::Ready(bitmap));
        self.by_name.insert(key, id);
        Ok(Image(id))
    }

    /// Queue an image to decode in the background, once per name. It draws
    /// as nothing until it's ready.
    pub fn preload(&mut self, name: &str) -> Image {
        self.preload_as(name, Alpha::Straight)
    }

    /// [`preload`](Self::preload) for a file whose colour is stored as
    /// `alpha`.
    pub fn preload_as(&mut self, name: &str, alpha: Alpha) -> Image {
        let key = (name.to_string(), alpha);
        if let Some(&id) = self.by_name.get(&key) {
            return Image(id);
        }
        let (vfs, path) = (self.vfs.clone(), self.path(name));
        let loader = self.loader.get_or_insert_with(|| Loader::new(vfs));
        let id = self.list.len();
        let _ = loader.jobs.send((id, path, alpha));
        self.list.push(Slot::Pending);
        self.by_name.insert(key, id);
        self.pending.fetch_add(1, Ordering::Relaxed);
        Image(id)
    }

    /// Images ready and asked for, for a loading bar.
    pub fn progress(&self) -> (usize, usize) {
        let total = self.list.len();
        (total - self.pending.load(Ordering::Relaxed), total)
    }

    /// Take in what the workers have decoded. With `wait`, block for at
    /// least one if any are pending.
    pub fn collect(&mut self, wait: bool) {
        let Some(loader) = &self.loader else {
            return;
        };
        let mut first = wait && self.pending.load(Ordering::Relaxed) > 0;
        loop {
            let next = if first {
                first = false;
                loader.done.recv().ok()
            } else {
                loader.done.try_recv().ok()
            };
            let Some((id, result)) = next else {
                break;
            };
            self.pending.fetch_sub(1, Ordering::Relaxed);
            self.list[id] = match result {
                Ok(b) => {
                    let mut used = loader.budget.used.lock().unwrap_or_else(|p| p.into_inner());
                    *used = used.saturating_sub(b.pixels.len());
                    loader.budget.freed.notify_all();
                    Slot::Ready(b)
                }
                Err(e) => {
                    crate::log_w!("Images", "{e}");
                    Slot::Failed
                }
            };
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

    fn vfs() -> Arc<Vfs> {
        let dir = std::env::temp_dir().join(format!("stage-images-{}", std::process::id()));
        std::fs::create_dir_all(dir.join("img")).unwrap();
        for i in 0..8 {
            std::fs::write(dir.join(format!("img/{i}.png")), png(4 + i, 4)).unwrap();
        }
        Arc::new(Vfs::dir(dir))
    }

    #[test]
    fn load_premultiplies() {
        let mut images = Images::new(vfs(), "img");
        let id = images.load("0.png").unwrap();
        let b = images.get(id).unwrap();
        assert_eq!((b.width, b.height), (4, 4));
        assert_eq!(&b.pixels[..4], &[128, 0, 0, 128]);
        assert_eq!(images.load("0.png").unwrap(), id);
        assert!(images.load("missing.png").is_err());
    }

    #[test]
    fn premultiplied_loads_as_it_is() {
        let mut images = Images::new(vfs(), "img");
        let straight = images.load("0.png").unwrap();
        let pma = images.load_as("0.png", Alpha::Premultiplied).unwrap();
        assert_ne!(straight, pma);
        assert_eq!(&images.get(pma).unwrap().pixels[..4], &[255, 0, 0, 128]);
        assert_eq!(images.load_as("0.png", Alpha::Premultiplied).unwrap(), pma);

        let queued = images.preload_as("1.png", Alpha::Premultiplied);
        while images.progress().0 < images.len() {
            images.collect(true);
        }
        assert_eq!(&images.get(queued).unwrap().pixels[..4], &[255, 0, 0, 128]);
    }

    #[test]
    fn preload_decodes_in_the_background() {
        let mut images = Images::new(vfs(), "img");
        let ids: Vec<_> = (0..8)
            .map(|i| images.preload(&format!("{i}.png")))
            .collect();
        assert_eq!(images.progress().1, 8);
        // Waiting on one by name works while the rest stream in.
        assert_eq!(images.load("7.png").unwrap(), ids[7]);
        while images.progress().0 < 8 {
            images.collect(true);
        }
        assert_eq!(images.get(ids[3]).unwrap().width, 7);
    }
}
