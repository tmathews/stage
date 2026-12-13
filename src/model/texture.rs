//! Decoded model textures: RGBA8 pixels plus how to sample them.

use image::imageops::FilterType;

/// How texture coordinates outside 0..1 are treated.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Wrap {
    #[default]
    Repeat,
    MirroredRepeat,
    ClampToEdge,
}

/// Texel filtering.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Filter {
    Nearest,
    #[default]
    Linear,
}

/// Sampler state a texture asks for.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Sampler {
    pub wrap_u: Wrap,
    pub wrap_v: Wrap,
    pub mag: Filter,
    pub min: Filter,
    /// Whether the asset wants mipmaps; most do.
    pub mipmaps: bool,
}

/// An image decoded to tightly packed RGBA8 rows, top row first.
#[derive(Clone, Debug, PartialEq)]
pub struct Texture {
    pub name: String,
    pub width: u32,
    pub height: u32,
    pub pixels: Vec<u8>,
    /// Colour data stored with the sRGB curve (base colour). Data such as
    /// normal maps is linear, and decoding it as sRGB bends the vectors.
    pub srgb: bool,
    /// Every pixel has alpha 255.
    pub opaque: bool,
    pub sampler: Sampler,
}

impl Texture {
    /// Decodes PNG or JPEG bytes, downscaling so neither side exceeds
    /// `max_size` when given.
    pub fn decode(
        name: impl Into<String>,
        bytes: &[u8],
        srgb: bool,
        max_size: Option<u32>,
    ) -> Result<Self, String> {
        let name = name.into();
        let img = image::load_from_memory(bytes).map_err(|e| format!("texture {name:?}: {e}"))?;
        Ok(Self::from_rgba8(name, img.to_rgba8(), srgb, max_size))
    }

    pub(crate) fn from_rgba8(
        name: String,
        mut img: image::RgbaImage,
        srgb: bool,
        max_size: Option<u32>,
    ) -> Self {
        if let Some(max) = max_size.filter(|&m| m > 0) {
            let (w, h) = img.dimensions();
            if w.max(h) > max {
                let scale = max as f32 / w.max(h) as f32;
                let nw = ((w as f32 * scale).round() as u32).max(1);
                let nh = ((h as f32 * scale).round() as u32).max(1);
                img = image::imageops::resize(&img, nw, nh, FilterType::Triangle);
            }
        }
        let (width, height) = img.dimensions();
        let pixels = img.into_raw();
        let opaque = pixels.chunks_exact(4).all(|p| p[3] == 255);
        Self {
            name,
            width,
            height,
            pixels,
            srgb,
            opaque,
            sampler: Sampler {
                mipmaps: true,
                ..Sampler::default()
            },
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn png(w: u32, h: u32, alpha: u8) -> Vec<u8> {
        let img = image::RgbaImage::from_pixel(w, h, image::Rgba([10, 20, 30, alpha]));
        let mut out = std::io::Cursor::new(Vec::new());
        img.write_to(&mut out, image::ImageFormat::Png).unwrap();
        out.into_inner()
    }

    #[test]
    fn decodes_and_downscales() {
        let t = Texture::decode("t", &png(64, 16, 255), true, Some(32)).unwrap();
        assert_eq!((t.width, t.height), (32, 8));
        assert_eq!(t.pixels.len(), 32 * 8 * 4);
        assert!(t.opaque && t.srgb);
        let t = Texture::decode("t", &png(8, 8, 128), false, Some(32)).unwrap();
        assert_eq!((t.width, t.height), (8, 8));
        assert!(!t.opaque);
    }
}
