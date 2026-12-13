//! Images: decoded on load and kept in memory as premultiplied RGBA. The
//! window uploads each to the GPU before the frame that first needs it.

use std::collections::HashMap;
use std::path::PathBuf;

/// An image loaded from the app's images directory.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Image(pub usize);

/// An image's pixels.
pub struct Bitmap {
    pub width: u32,
    pub height: u32,
    /// Premultiplied RGBA.
    pub(crate) pixels: Vec<u8>,
}

pub struct Images {
    dir: PathBuf,
    list: Vec<Bitmap>,
    by_name: HashMap<String, usize>,
}

impl Images {
    pub fn new(dir: PathBuf) -> Images {
        Images {
            dir,
            list: Vec::new(),
            by_name: HashMap::new(),
        }
    }

    pub fn get(&self, id: Image) -> &Bitmap {
        &self.list[id.0]
    }

    /// How many images are loaded; their ids run from 0.
    pub fn len(&self) -> usize {
        self.list.len()
    }

    pub fn is_empty(&self) -> bool {
        self.list.is_empty()
    }

    pub fn load(&mut self, name: &str) -> Result<Image, String> {
        if let Some(&id) = self.by_name.get(name) {
            return Ok(Image(id));
        }
        let path = self.dir.join(name);
        let decoded = image::open(&path)
            .map_err(|e| format!("can't load {}: {e}", path.display()))?
            .into_rgba8();
        let (width, height) = decoded.dimensions();
        // The renderer blends premultiplied colour.
        let mut pixels = decoded.into_raw();
        for px in pixels.chunks_exact_mut(4) {
            let a = px[3] as u16;
            for c in &mut px[..3] {
                *c = ((*c as u16 * a + 127) / 255) as u8;
            }
        }
        let id = self.list.len();
        self.list.push(Bitmap {
            width,
            height,
            pixels,
        });
        self.by_name.insert(name.to_string(), id);
        Ok(Image(id))
    }
}
