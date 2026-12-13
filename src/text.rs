//! Text + icon atlases. Text is shaped with harfrust (kerning, ligatures,
//! complex scripts, emoji sequences) after bidi ordering (unicode-bidi), along
//! a fallback chain — the embedded face, system fallbacks (CJK), the colour
//! emoji font — and its glyphs are rasterized with swash at 18 logical px
//! times the current output scale into a shelf-packed R8 atlas (text), or the
//! icon atlas for colour glyphs. Fallback and emoji fonts are found with
//! fontdb (fontconfig's config on Linux, read in pure Rust; the Fonts
//! folder on Windows). Icons are
//! rasterized from SVG with resvg into a separate RGBA atlas (colour-capable,
//! sampled via MODE_ICON) and re-rendered when the scale changes; the
//! procedural busy spinner shares it. Monochrome icons are whitened so the
//! draw-time tint recolours them, colour icons keep their own colours.
//! Measurements are returned in logical pixels and are scale-independent
//! (shaped advances are linear in px size).
//!
//! The icon set is per-app: register each SVG with [`TextSystem::register_icon`]
//! under an [`IconId`] the app picks, then look up its atlas rect with
//! [`TextSystem::icon_uv`] (one raster, [`ICON_RASTER`] px, scaled to fit), or
//! draw it with [`TextSystem::draw_icon`], which rasterizes it at the size it
//! is drawn and puts it on whole pixels: crisp small, and sharp large. The
//! usual app-side shape is a fieldless enum whose discriminant is the id:
//!
//! ```ignore
//! #[derive(Clone, Copy)]
//! pub enum Icon { Home, Close }
//!
//! impl From<Icon> for IconId {
//!     fn from(i: Icon) -> IconId { IconId::new(i as u32) }
//! }
//! ```

use std::collections::HashMap;
#[cfg(unix)]
use std::os::fd::RawFd;
use std::rc::Rc;
use std::sync::{mpsc, Arc};

use ash::vk;
use resvg::{tiny_skia, usvg};

use std::cell::RefCell;

use crate::geom::{Point, Rect};
use crate::gpu::upload::{self, PendingUpload, Texture};
use crate::render2d::{DrawList, Rgba};
use crate::shape::{size_key, Layout, Spacing, EMOJI_SLOT, FONT_BYTES};
pub use crate::shape::{FaceId, Font, Shaper, Weight};

pub const FONT_SIZE: f32 = 18.0; // logical px, matches Pango absolute size 18

const ATLAS_SIZE: u32 = 1024;

/// Text smaller than this, in screen pixels, is placed to a quarter of a
/// pixel (see [`TextSystem::glyph`]). Larger text rounds to whole pixels,
/// where half a pixel is too small against the letters to show.
const SUBPIXEL_BELOW: f32 = 32.0;
/// The steps a pixel is divided into for placing small text.
const SUBPIXEL_STEPS: f32 = 4.0;
const PAD: u32 = 1;

/// Base icon raster size in logical px (multiplied by the output scale).
pub const ICON_RASTER: f32 = 48.0;
/// [`TextSystem::draw_icon`] rasterizes at every whole pixel size up to this
/// (physical px), so small icons are sampled 1:1; above it, sizes go up in
/// steps of [`SIZED_STEP`], so an icon easing through sizes makes a few
/// rasters, each shrunk by less than a step.
const SIZED_EXACT: u32 = 48;
const SIZED_STEP: f32 = 1.125;

/// Handle for an icon in the shared icon atlas. Apps choose their own ids
/// (typically an enum discriminant); the only reserved value is [`IconId::BUSY`].
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub struct IconId(u32);

impl IconId {
    /// The procedural busy spinner, registered by every [`TextSystem`]. Reserved
    /// — app ids must not collide with it.
    pub const BUSY: IconId = IconId(u32::MAX);

    pub const fn new(id: u32) -> IconId {
        IconId(id)
    }
}

#[derive(Clone, Copy)]
struct GlyphInfo {
    /// uv rect in the atlas (normalized). For a colour glyph this indexes the
    /// RGBA **icon** atlas, not the R8 text atlas.
    uv: [f32; 4],
    /// bitmap size in physical px
    w: f32,
    h: f32,
    /// offset from pen position (baseline, physical px, y-down)
    xmin: f32,
    ytop: f32,
    /// Colour (emoji) glyph: premultiplied RGBA in the icon atlas, drawn via
    /// MODE_ICON with a white tint so it keeps its own colours.
    color: bool,
}

struct Shelf {
    y: u32,
    h: u32,
    x: u32,
}

struct Packer {
    shelves: Vec<Shelf>,
    next_y: u32,
}

impl Packer {
    fn new() -> Packer {
        Packer {
            shelves: Vec::new(),
            next_y: PAD,
        }
    }

    fn pack(&mut self, w: u32, h: u32) -> Option<(u32, u32)> {
        if w + 2 * PAD > ATLAS_SIZE {
            return None;
        }
        for shelf in &mut self.shelves {
            if h <= shelf.h && h + 8 >= shelf.h && shelf.x + w + PAD <= ATLAS_SIZE {
                let pos = (shelf.x, shelf.y);
                shelf.x += w + PAD;
                return Some(pos);
            }
        }
        if self.next_y + h + PAD > ATLAS_SIZE {
            return None;
        }
        let shelf = Shelf {
            y: self.next_y,
            h,
            x: PAD + w + PAD,
        };
        self.next_y += h + PAD;
        let pos = (PAD, shelf.y);
        self.shelves.push(shelf);
        Some(pos)
    }
}

/// A registered icon. `svg` is `None` for the procedural spinner. The bytes are
/// kept so the icon can be re-rasterized when the output scale changes.
struct IconDef {
    id: IconId,
    svg: Option<&'static [u8]>,
    /// Whiten the raster so the draw-time tint recolours it.
    mono: bool,
}

struct IconSource {
    id: IconId,
    w: u32,
    h: u32,
    /// Premultiplied RGBA (whitened for monochrome icons).
    rgba: Vec<u8>,
}

pub struct TextSystem {
    /// Fonts and shaped text, shared with the app's [`crate::Stage`] so it
    /// measures text as it draws.
    shaper: Rc<RefCell<Shaper>>,
    /// R8 atlas for text glyphs.
    pub texture: Texture,
    /// RGBA atlas for (colour-capable) icons, sampled via MODE_ICON.
    pub icon_texture: Texture,
    packer: Packer,
    icon_packer: Packer,
    /// Keyed by font slot, glyph id and size (quantized to quarter-pixels —
    /// see [`size_key`]).
    /// By font slot, glyph, size and quarter-pixel shift.
    glyphs: HashMap<(u16, u32, u16, u8), Option<GlyphInfo>>,
    icon_defs: Vec<IconDef>,
    icon_uvs: HashMap<IconId, [f32; 4]>,
    /// Icons rasterized at a drawn size ([`TextSystem::draw_icon`]), by
    /// physical px; `None` for one that cannot be (too large, unparsable).
    icon_sized: HashMap<(IconId, u32), Option<[f32; 4]>>,
    /// Icon atlas resets this frame (bounds atlas-full thrashing).
    icon_resets: u32,
    pub pending: Vec<PendingUpload>,
    /// logical -> physical scale glyphs are currently rasterized at
    scale: f32,
    /// resets performed this frame (bounds atlas-full thrashing)
    resets: u32,
    /// Zoomed text rasterizes at its zoomed size instead of stretching the
    /// 1:1 glyphs; see [`set_crisp_zoom`](Self::set_crisp_zoom).
    crisp_zoom: bool,
}

impl TextSystem {
    pub fn new(
        device: &ash::Device,
        mem_props: &vk::PhysicalDeviceMemoryProperties,
        scale: f32,
    ) -> Result<TextSystem, String> {
        Self::with_shaper(device, mem_props, scale, Rc::default())
    }

    /// [`new`](Self::new), shaping with `shaper`: one shared with whatever
    /// else measures text.
    pub fn with_shaper(
        device: &ash::Device,
        mem_props: &vk::PhysicalDeviceMemoryProperties,
        scale: f32,
        shaper: Rc<RefCell<Shaper>>,
    ) -> Result<TextSystem, String> {
        // Fallback (CJK) fonts are large and slow to find and read, so they
        // are loaded on a background thread and folded in via `add_fallback`.
        let texture = upload::create_texture(
            device,
            mem_props,
            ATLAS_SIZE,
            ATLAS_SIZE,
            vk::Format::R8_UNORM,
        )?;
        let icon_texture = upload::create_texture(
            device,
            mem_props,
            ATLAS_SIZE,
            ATLAS_SIZE,
            vk::Format::R8G8B8A8_UNORM,
        )?;

        let mut ts = TextSystem {
            shaper,
            texture,
            icon_texture,
            packer: Packer::new(),
            icon_packer: Packer::new(),
            glyphs: HashMap::new(),
            icon_defs: Vec::new(),
            icon_uvs: HashMap::new(),
            icon_sized: HashMap::new(),
            icon_resets: 0,
            pending: Vec::new(),
            scale,
            resets: 0,
            crisp_zoom: false,
        };
        // The first upload of each atlas must cover the whole texture so the
        // image leaves UNDEFINED layout: zero both, then pack the icons.
        ts.prime_atlases();
        // The spinner is always available; app icons are registered on top.
        ts.push_icon(IconDef {
            id: IconId::BUSY,
            svg: None,
            mono: true,
        });
        Ok(ts)
    }

    /// Register an SVG icon under `id`, rasterizing and packing it now. `mono`
    /// whitens the icon so the draw-time tint recolours it; a colour icon passes
    /// `false` and keeps its own colours. The bytes are retained so the icon can
    /// be re-rasterized when the output scale changes.
    ///
    /// Registering the same `id` twice packs it twice; register each once at
    /// startup.
    /// Queue a full-atlas zero fill for both textures.
    ///
    /// Load-bearing, not cosmetic: a freshly created image is in
    /// `UNDEFINED` layout, and the upload barrier is the only thing that moves
    /// it to `SHADER_READ_ONLY_OPTIMAL`. Without a first upload naming each
    /// image, the first frame samples an `UNDEFINED` atlas. Glyphs alone are
    /// not enough — a frame that draws no new glyph queues nothing for the text
    /// atlas — and the icon atlas would be primed only by whatever icons happen
    /// to be registered.
    ///
    /// Must be the *first* entry queued for each image: the barrier takes each
    /// image's `initialized` from its first upload.
    fn prime_atlases(&mut self) {
        self.pending.push(PendingUpload {
            texture_image: self.texture.image,
            bytes: vec![0u8; (ATLAS_SIZE * ATLAS_SIZE) as usize],
            x: 0,
            y: 0,
            width: ATLAS_SIZE,
            height: ATLAS_SIZE,
            initialized: false,
        });
        self.pending.push(PendingUpload {
            texture_image: self.icon_texture.image,
            bytes: vec![0u8; (ATLAS_SIZE * ATLAS_SIZE * 4) as usize],
            x: 0,
            y: 0,
            width: ATLAS_SIZE,
            height: ATLAS_SIZE,
            initialized: false,
        });
    }

    /// Destroy the two atlas textures, against the device that owns them.
    ///
    /// Pairs with [`rebuild_atlases`](Self::rebuild_atlases) to move a
    /// `TextSystem` onto a new device without losing anything CPU-side — the
    /// parsed fonts, the fallbacks and emoji folded in at runtime, and the icon
    /// registrations all stay. Rebuilding the whole `TextSystem` instead would
    /// drop the fallback and emoji fonts, which arrive once over a channel and
    /// cannot be asked for again.
    ///
    /// After this the struct must not be drawn with until `rebuild_atlases`
    /// succeeds: its texture handles are dangling.
    pub fn destroy_atlases(&mut self, device: &ash::Device) {
        unsafe {
            upload::destroy_texture(device, &self.texture);
            upload::destroy_texture(device, &self.icon_texture);
        }
    }

    /// Create fresh atlases on `device` and re-fill them.
    ///
    /// The glyph cache and both packers are cleared — their contents described
    /// the old atlases — and the registered icons are re-rasterized into the
    /// new one. Glyphs come back lazily as they are next drawn.
    pub fn rebuild_atlases(
        &mut self,
        device: &ash::Device,
        mem_props: &vk::PhysicalDeviceMemoryProperties,
    ) -> Result<(), String> {
        self.texture = upload::create_texture(
            device,
            mem_props,
            ATLAS_SIZE,
            ATLAS_SIZE,
            vk::Format::R8_UNORM,
        )?;
        self.icon_texture = upload::create_texture(
            device,
            mem_props,
            ATLAS_SIZE,
            ATLAS_SIZE,
            vk::Format::R8G8B8A8_UNORM,
        )?;
        // Queued uploads name the *old* images. Dropping them before the
        // refill below is what keeps a stale handle from being written to on
        // the first frame after the swap.
        self.pending.clear();
        // Same reason as in `new`, and the reason a rebuild cannot skip it:
        // the new images start `UNDEFINED` exactly as the originals did.
        self.prime_atlases();
        self.reset();
        self.reset_icons();
        Ok(())
    }

    pub fn register_icon(&mut self, id: IconId, svg: &'static [u8], mono: bool) {
        self.push_icon(IconDef {
            id,
            svg: Some(svg),
            mono,
        });
    }

    /// Add a definition and immediately rasterize + pack it at the current scale.
    fn push_icon(&mut self, def: IconDef) {
        if let Some(src) = rasterize_icon(&def, self.scale) {
            self.pack_icon(&src);
        }
        self.icon_defs.push(def);
    }

    /// Re-rasterize everything at a new output scale (window moved to a
    /// differently-scaled display). Glyphs re-rasterize lazily; icons are
    /// re-rendered from SVG now so they stay crisp.
    pub fn set_scale(&mut self, scale: f32) {
        if (scale - self.scale).abs() < 1e-3 {
            return;
        }
        self.scale = scale;
        self.reset();
        self.reset_icons();
    }

    pub fn begin_frame(&mut self) {
        self.resets = 0;
        self.icon_resets = 0;
    }

    /// Whether the glyph atlas filled up and was cleared during this frame.
    /// Glyphs drawn before the clear point at texels the clear's newcomers
    /// overwrite, so such a frame is wrong in places: draw another. That one
    /// re-rasterizes into the fresh atlas and is right.
    pub fn atlas_reset_this_frame(&self) -> bool {
        self.resets > 0
    }

    /// Rasterize zoomed text (a `zoom` ≠ 1 passed to
    /// [`draw_clipped`](Self::draw_clipped)) at its zoomed size — rounded to
    /// a whole pixel — rather than drawing the 1:1 glyphs stretched, so it
    /// stays sharp at any zoom. Each new zoom rasterizes a new set of glyphs,
    /// so turn this off while a zoom animates (stretched glyphs, still on one
    /// baseline) and on once it settles.
    pub fn set_crisp_zoom(&mut self, on: bool) {
        self.crisp_zoom = on;
    }

    /// Add a fallback font (e.g. Noto Sans CJK) once its background load
    /// finishes. Clears the glyph cache so any characters that were rendered as
    /// tofu re-rasterize using the new font.
    pub fn add_fallback(&mut self, font: Font) {
        self.shaper.borrow_mut().add_fallback(font);
        self.reset();
    }

    /// The shaper this draws with.
    pub fn shaper(&self) -> &Rc<RefCell<Shaper>> {
        &self.shaper
    }

    /// Add a face to draw with, read from a font file by the app:
    ///
    /// ```ignore
    /// let font = Font::from_bytes(std::fs::read("04B_25.ttf")?, 0).ok_or("not a font")?;
    /// let pixel = ts.add_face(font);
    /// ts.draw_baseline_sized(&mut list, baseline, "GAME OVER", color, pixel, 24.0);
    /// ```
    ///
    /// Characters the face lacks come from the embedded Regular face, then
    /// the fallbacks, then the emoji font. Line metrics
    /// ([`line_height_sized`](Self::line_height_sized),
    /// [`ascent_sized`](Self::ascent_sized)) stay the embedded face's.
    pub fn add_face(&mut self, font: Font) -> Weight {
        self.shaper.borrow_mut().add_face(font)
    }

    /// Add the colour-emoji font once its background load finishes; emoji
    /// drawn as tofu so far re-rasterize in colour. Old emoji regions in the
    /// icon atlas are not reclaimed until the next DPI repack — bounded by
    /// how many distinct emoji a session renders, which is small.
    pub fn add_emoji(&mut self, data: Vec<u8>) {
        self.shaper.borrow_mut().add_emoji(data);
        self.reset();
    }

    /// Reset the glyph atlas only (packer + cache); called when it fills or a
    /// fallback font is folded in. Icons live in their own atlas, untouched.
    fn reset(&mut self) {
        self.packer = Packer::new();
        self.glyphs.clear();
    }

    /// Re-rasterize the registered icons at the current scale and re-pack the
    /// icon atlas (on DPI change, so SVGs stay crisp).
    fn reset_icons(&mut self) {
        self.icon_packer = Packer::new();
        self.icon_uvs.clear();
        self.icon_sized.clear();
        let sources: Vec<IconSource> = self
            .icon_defs
            .iter()
            .filter_map(|d| rasterize_icon(d, self.scale))
            .collect();
        for src in &sources {
            self.pack_icon(src);
        }
    }

    fn pack_icon(&mut self, src: &IconSource) {
        if let Some((x, y)) = self.icon_packer.pack(src.w, src.h) {
            self.pending.push(PendingUpload {
                texture_image: self.icon_texture.image,
                bytes: src.rgba.clone(),
                x,
                y,
                width: src.w,
                height: src.h,
                initialized: true,
            });
            self.icon_uvs.insert(src.id, uv_rect(x, y, src.w, src.h));
        }
    }

    /// Draw icon `id` in `r` (logical px), tinted `color`: rasterized from its
    /// SVG at the size it is drawn, square, centred in `r` on whole physical
    /// pixels. Up to [`SIZED_EXACT`] px it is drawn at exactly its raster's
    /// size; larger, at the next size step down to `r`. The spinner, and an
    /// icon that cannot be rasterized so, fall back to [`Self::icon_uv`].
    pub fn draw_icon(&mut self, list: &mut DrawList, r: Rect, id: impl Into<IconId>, color: Rgba) {
        let id = id.into();
        let s = list.scale;
        let want = r.width().min(r.height()) * s;
        if want < 0.5 {
            return;
        }
        let px = sized_px(want);
        let Some(uv) = self.icon_uv_sized(id, px) else {
            list.icon_quad(r, self.icon_uv(id), color, 0.0);
            return;
        };
        let side = if px <= SIZED_EXACT { px as f32 } else { want };
        let c = r.center();
        let x0 = (c.x * s - side * 0.5).round();
        let y0 = (c.y * s - side * 0.5).round();
        list.icon_quad_phys([x0, y0, x0 + side, y0 + side], uv, color);
    }

    /// Atlas rect for icon `id` rasterized at `px` × `px` physical pixels,
    /// made (and kept) the first time it is asked for.
    fn icon_uv_sized(&mut self, id: IconId, px: u32) -> Option<[f32; 4]> {
        if let Some(uv) = self.icon_sized.get(&(id, px)) {
            return *uv;
        }
        let def = self.icon_defs.iter().find(|d| d.id == id)?;
        let (svg, mono) = (def.svg?, def.mono);
        let Some(rgba) = rasterize_svg(svg, px, mono, &usvg::Options::default()) else {
            self.icon_sized.insert((id, px), None);
            return None;
        };
        let pos = match self.icon_packer.pack(px, px) {
            Some(p) => Some(p),
            // Full: start the atlas again, once a frame. The registered
            // icons go back in at once; sizes, and colour emoji, which share
            // it, come back as they are next drawn.
            None if self.icon_resets == 0 => {
                self.icon_resets += 1;
                self.glyphs.retain(|_, g| !g.is_some_and(|g| g.color));
                self.reset_icons();
                self.icon_packer.pack(px, px)
            }
            None => None,
        };
        let Some((x, y)) = pos else {
            self.icon_sized.insert((id, px), None);
            return None;
        };
        self.pending.push(PendingUpload {
            texture_image: self.icon_texture.image,
            bytes: rgba,
            x,
            y,
            width: px,
            height: px,
            initialized: true,
        });
        let uv = uv_rect(x, y, px, px);
        self.icon_sized.insert((id, px), Some(uv));
        Some(uv)
    }

    /// Atlas rect for a registered icon, or a zero rect if it was never
    /// registered (or did not fit).
    pub fn icon_uv(&self, id: impl Into<IconId>) -> [f32; 4] {
        self.icon_uvs.get(&id.into()).copied().unwrap_or([0.0; 4])
    }

    /// Row height in logical px (replaces Pango text_size().y).
    pub fn line_height(&self) -> f32 {
        self.line_height_sized(FONT_SIZE)
    }

    /// [`line_height`](Self::line_height) at a specific size.
    pub fn line_height_sized(&self, size: f32) -> f32 {
        self.shaper
            .borrow()
            .metrics(Weight::Regular, size)
            .line_height
    }

    /// Distance in logical px from the top of a line to its baseline.
    ///
    /// [`draw`](Self::draw) takes the **top** of the line, not the baseline.
    /// Layouts ported from a baseline-based API (cairo, and the C launcher's
    /// `draw_text`) must either subtract this or use
    /// [`draw_baseline`](Self::draw_baseline).
    pub fn ascent(&self) -> f32 {
        self.ascent_sized(FONT_SIZE)
    }

    /// [`ascent`](Self::ascent) at a specific size.
    pub fn ascent_sized(&self, size: f32) -> f32 {
        self.shaper.borrow().metrics(Weight::Regular, size).ascent
    }

    fn layout(&mut self, s: &str, weight: Weight, size: f32) -> Rc<Layout> {
        self.shaper.borrow_mut().layout(s, weight, size)
    }

    /// Rasterize glyph `gid` of font `slot` at `size` logical px into an atlas:
    /// the text atlas for an outline, the icon atlas (premultiplied) for a
    /// colour glyph — a COLR outline or a bitmap strike, scaled to size.
    /// Glyph `gid` of font `slot` at `size`, rasterised once and kept in
    /// the atlas, its outline moved right by `quarter` quarters of a pixel.
    ///
    /// Letters placed on whole pixels each move up to half a pixel, so the
    /// gaps between small letters visibly vary. Drawing a bitmap between
    /// pixels would blur it. So small text is drawn on whole pixels from
    /// copies rasterised a quarter, half and three quarters of a pixel
    /// over, each made the first time it's needed: the letters stay sharp
    /// and land within an eighth of a pixel of where the font puts them.
    fn glyph(&mut self, slot: u16, gid: u32, size: f32, quarter: u8) -> Option<GlyphInfo> {
        let key = (slot, gid, size_key(size), quarter);
        if let Some(g) = self.glyphs.get(&key) {
            return *g;
        }
        let px = size * self.scale;
        let shift = quarter as f32 / SUBPIXEL_STEPS;
        let Some(mut img) = self.render_glyph(slot, gid, px, shift) else {
            self.glyphs.insert(key, None);
            return None;
        };
        let color = img.content == swash::scale::image::Content::Color;
        if color {
            // swash's colour output is straight alpha; the icon atlas holds
            // premultiplied.
            for p in img.data.chunks_exact_mut(4) {
                let a = u16::from(p[3]);
                for c in &mut p[..3] {
                    *c = ((u16::from(*c) * a + 127) / 255) as u8;
                }
            }
        }
        let (w, h) = (img.placement.width, img.placement.height);
        let pos = if w == 0 || h == 0 {
            Some((0, 0))
        } else if color {
            self.icon_packer.pack(w, h)
        } else {
            match self.packer.pack(w, h) {
                Some(p) => Some(p),
                // Atlas full: reset once per frame and retry; glyphs cached
                // by earlier draws re-rasterize on their next use.
                None if self.resets == 0 => {
                    self.resets += 1;
                    self.reset();
                    self.packer.pack(w, h)
                }
                None => None,
            }
        };
        let Some(pos) = pos else {
            self.glyphs.insert(key, None);
            return None;
        };
        if w > 0 && h > 0 {
            self.pending.push(PendingUpload {
                texture_image: if color {
                    self.icon_texture.image
                } else {
                    self.texture.image
                },
                bytes: img.data,
                x: pos.0,
                y: pos.1,
                width: w,
                height: h,
                initialized: true,
            });
        }
        let info = GlyphInfo {
            uv: uv_rect(pos.0, pos.1, w, h),
            w: w as f32,
            h: h as f32,
            xmin: img.placement.left as f32,
            // top of bitmap relative to baseline, y-down screen coords
            ytop: -(img.placement.top as f32),
            color,
        };
        self.glyphs.insert(key, Some(info));
        Some(info)
    }

    /// Measure a string in logical px, in the regular face.
    pub fn measure(&mut self, s: &str) -> Point {
        self.measure_weighted(s, Weight::Regular)
    }

    /// Measure in a given weight. Bold is wider, so centring bold text with
    /// the regular measurement drifts.
    pub fn measure_weighted(&mut self, s: &str, weight: Weight) -> Point {
        self.measure_sized(s, weight, FONT_SIZE)
    }

    /// Measure at a specific size in logical px.
    pub fn measure_sized(&mut self, s: &str, weight: Weight, size: f32) -> Point {
        Point::new(
            self.layout(s, weight, size).width,
            self.line_height_sized(size),
        )
    }

    /// Draw text with its top-left corner at `origin` (logical px), like the
    /// Pango draw_text2 did. Returns the advance width in logical px.
    pub fn draw_weighted(
        &mut self,
        list: &mut DrawList,
        origin: Point,
        s: &str,
        color: Rgba,
        weight: Weight,
    ) -> f32 {
        self.draw_impl(list, origin, s, color, None, 1.0, weight, FONT_SIZE)
    }

    /// Baseline-anchored draw in a given weight.
    pub fn draw_baseline_weighted(
        &mut self,
        list: &mut DrawList,
        baseline: Point,
        s: &str,
        color: Rgba,
        weight: Weight,
    ) -> f32 {
        // Deliberately the regular ascent for every weight: mixed-weight text
        // on one line must share a baseline.
        let top = Point::new(baseline.x, baseline.y - self.ascent());
        self.draw_weighted(list, top, s, color, weight)
    }

    /// Baseline-anchored draw at a specific size in logical px.
    ///
    /// The C launcher picks a font size per text run (`text_font(cr, …, 24)`);
    /// this is the transcription target for those call sites. Glyphs rasterize
    /// at the requested size — no scaled-up 18 px bitmaps.
    pub fn draw_baseline_sized(
        &mut self,
        list: &mut DrawList,
        baseline: Point,
        s: &str,
        color: Rgba,
        weight: Weight,
        size: f32,
    ) -> f32 {
        let top = Point::new(baseline.x, baseline.y - self.ascent_sized(size));
        self.draw_impl(list, top, s, color, None, 1.0, weight, size)
    }

    /// Baseline-anchored, clipped, at a specific size.
    pub fn draw_baseline_clipped_sized(
        &mut self,
        list: &mut DrawList,
        baseline: Point,
        s: &str,
        color: Rgba,
        clip: crate::geom::Rect,
        weight: Weight,
        size: f32,
    ) -> f32 {
        let top = Point::new(baseline.x, baseline.y - self.ascent_sized(size));
        self.draw_impl(list, top, s, color, Some(clip), 1.0, weight, size)
    }

    /// Baseline-anchored, clipped, in a given weight.
    pub fn draw_baseline_clipped_weighted(
        &mut self,
        list: &mut DrawList,
        baseline: Point,
        s: &str,
        color: Rgba,
        clip: crate::geom::Rect,
        weight: Weight,
    ) -> f32 {
        let top = Point::new(baseline.x, baseline.y - self.ascent());
        self.draw_impl(list, top, s, color, Some(clip), 1.0, weight, FONT_SIZE)
    }

    pub fn draw(&mut self, list: &mut DrawList, origin: Point, s: &str, color: Rgba) -> f32 {
        self.draw_impl(
            list,
            origin,
            s,
            color,
            None,
            1.0,
            Weight::Regular,
            FONT_SIZE,
        )
    }

    /// Like `draw`, but glyphs are clipped to `clip` (logical px) and scaled by
    /// `zoom` (canvas zoom): the atlas is rasterized at the base scale and
    /// glyphs are drawn `zoom`× larger, so `origin`/`clip` are the already
    /// zoomed screen positions while sizes come from this factor.
    pub fn draw_clipped(
        &mut self,
        list: &mut DrawList,
        origin: Point,
        s: &str,
        color: Rgba,
        clip: crate::geom::Rect,
        zoom: f32,
    ) -> f32 {
        self.draw_impl(
            list,
            origin,
            s,
            color,
            Some(clip),
            zoom,
            Weight::Regular,
            FONT_SIZE,
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn draw_impl(
        &mut self,
        list: &mut DrawList,
        origin: Point,
        s: &str,
        color: Rgba,
        clip: Option<crate::geom::Rect>,
        zoom: f32,
        weight: Weight,
        size: f32,
    ) -> f32 {
        self.draw_spaced(
            list,
            origin,
            s,
            color,
            clip,
            zoom,
            weight,
            size,
            Spacing::PLAIN,
        )
    }

    /// Baseline-anchored draw at a size, spread by `spacing`: letter
    /// spacing, and glyphs stretched wider or narrower.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn draw_spaced_baseline(
        &mut self,
        list: &mut DrawList,
        baseline: Point,
        s: &str,
        color: Rgba,
        weight: Weight,
        size: f32,
        spacing: Spacing,
    ) -> f32 {
        let top = Point::new(baseline.x, baseline.y - self.ascent_sized(size));
        self.draw_spaced(list, top, s, color, None, 1.0, weight, size, spacing)
    }

    #[allow(clippy::too_many_arguments)]
    fn draw_spaced(
        &mut self,
        list: &mut DrawList,
        origin: Point,
        s: &str,
        color: Rgba,
        clip: Option<crate::geom::Rect>,
        zoom: f32,
        weight: Weight,
        size: f32,
        spacing: Spacing,
    ) -> f32 {
        let scale = self.scale;
        let clip_phys = clip.map(|c| {
            [
                c.min.x * scale,
                c.min.y * scale,
                c.max.x * scale,
                c.max.y * scale,
            ]
        });
        // origin is a screen-logical position (already includes zoom offset);
        // the text block's internal layout scales by `zoom`. The baseline
        // snaps to a pixel once, for the whole run.
        let baseline_y = (origin.y * scale + self.ascent_sized(size) * scale * zoom).round();
        let start_x = origin.x * scale;
        let layout = self.shaper.borrow_mut().shape(s, weight, size, spacing);
        let wide = spacing.stretch;
        // Which size the glyph bitmaps are rasterized at, and how much they
        // are stretched (`stretch`) to reach the zoomed size. Crisp: the
        // zoomed size to the nearest physical pixel, drawn 1:1 — the sliver
        // the rounding left (under half a pixel of glyph) is not worth
        // resampling every glyph for; the pen positions still follow the
        // exact zoom, so the line keeps its measured width. Otherwise: the
        // 1:1 bitmaps, stretched by `zoom`.
        let (raster, stretch) = if self.crisp_zoom && (zoom - 1.0).abs() > 1e-4 {
            let px = (size * zoom * scale).round().max(1.0);
            (px / scale, 1.0)
        } else {
            (size, zoom)
        };
        // Only a glyph drawn at exactly its raster size may snap to the pixel
        // grid on its own. A stretched one must not: its offset from the
        // baseline is fractional, rounding it moves each glyph up or down by
        // a different half-pixel, and the line wobbles.
        let snap = (stretch - 1.0).abs() < 1e-4;
        let subpixel = snap && wide == 1.0 && raster * scale < SUBPIXEL_BELOW;
        for p in &layout.glyphs {
            // The pen is fractional (widths match the shaper).
            let pen_x = start_x + p.x * scale * zoom;
            let pen_y = baseline_y + p.y * scale * zoom;
            // Small text: the pen's whole pixel, and the copy shifted to
            // the nearest quarter past it. Colour glyphs are bitmaps, which
            // can't shift.
            let (pen_x, quarter) = if subpixel && p.font != EMOJI_SLOT {
                let steps = (pen_x * SUBPIXEL_STEPS).round();
                let whole = (steps / SUBPIXEL_STEPS).floor();
                (whole, (steps - whole * SUBPIXEL_STEPS) as u8)
            } else {
                (pen_x, 0)
            };
            let Some(g) = self.glyph(p.font, p.gid, raster, quarter) else {
                continue;
            };
            if g.w > 0.0 && g.h > 0.0 {
                // Glyph metrics are physical px at the raster size.
                let (gw, gh) = (g.w * stretch * wide, g.h * stretch);
                let mut x = pen_x + g.xmin * stretch * wide;
                let mut y = pen_y + g.ytop * stretch;
                if snap {
                    if wide == 1.0 {
                        x = x.round();
                    }
                    y = y.round();
                }
                let mut r = [x, y, x + gw, y + gh];
                let mut uv = g.uv;
                if let Some(c) = clip_phys {
                    if r[0] >= c[2] || r[2] <= c[0] || r[1] >= c[3] || r[3] <= c[1] {
                        continue;
                    }
                    // Trim quad to the clip rect, adjusting uv linearly.
                    let (uw, uh) = (uv[2] - uv[0], uv[3] - uv[1]);
                    if r[0] < c[0] {
                        uv[0] += uw * (c[0] - r[0]) / gw;
                        r[0] = c[0];
                    }
                    if r[2] > c[2] {
                        uv[2] -= uw * (r[2] - c[2]) / gw;
                        r[2] = c[2];
                    }
                    if r[1] < c[1] {
                        uv[1] += uh * (c[1] - r[1]) / gh;
                        r[1] = c[1];
                    }
                    if r[3] > c[3] {
                        uv[3] -= uh * (r[3] - c[3]) / gh;
                        r[3] = c[3];
                    }
                }
                if g.color {
                    // White tint keeps the emoji's own colours; the text
                    // colour contributes only its alpha (and with it the
                    // global fade).
                    list.icon_quad_phys(r, uv, Rgba([255, 255, 255, color.0[3]]));
                } else {
                    list.glyph_quad_phys(r, uv, color);
                }
            }
        }
        layout.width * zoom
    }

    fn render_glyph(
        &mut self,
        slot: u16,
        gid: u32,
        px: f32,
        shift: f32,
    ) -> Option<swash::scale::image::Image> {
        self.shaper.borrow_mut().render_glyph(slot, gid, px, shift)
    }

    /// `s` on one line at `size` logical px, rasterized on the CPU at
    /// `px_scale` physical px per logical px, for pixels that never reach the
    /// atlas (a drag icon, say). Returns `(width, height, coverage)`: one
    /// alpha byte per pixel, the line's ascent-to-descent box. Colour glyphs
    /// (emoji) contribute their alpha. None for an empty line.
    pub fn rasterize_line(
        &mut self,
        s: &str,
        size: f32,
        px_scale: f32,
    ) -> Option<(u32, u32, Vec<u8>)> {
        let layout = self.layout(s, Weight::Regular, size);
        let w = (layout.width * px_scale).ceil() as u32;
        let ascent = self.ascent_sized(size) * px_scale;
        let h = (self.line_height_sized(size) * px_scale).ceil() as u32;
        if w == 0 || h == 0 {
            return None;
        }
        let mut out = vec![0u8; (w * h) as usize];
        for p in &layout.glyphs {
            let Some(img) = self.render_glyph(p.font, p.gid, size * px_scale, 0.0) else {
                continue;
            };
            let (gw, gh) = (img.placement.width as i32, img.placement.height as i32);
            let color = img.content == swash::scale::image::Content::Color;
            let ox = (p.x * px_scale).round() as i32 + img.placement.left;
            let oy = (ascent + p.y * px_scale).round() as i32 - img.placement.top;
            for gy in 0..gh {
                for gx in 0..gw {
                    let (x, y) = (ox + gx, oy + gy);
                    if x < 0 || y < 0 || x >= w as i32 || y >= h as i32 {
                        continue;
                    }
                    let i = (gy * gw + gx) as usize;
                    let a = if color {
                        img.data[i * 4 + 3]
                    } else {
                        img.data[i]
                    };
                    let o = &mut out[(y as u32 * w + x as u32) as usize];
                    *o = (*o).max(a);
                }
            }
        }
        Some((w, h, out))
    }

    /// Draw with `baseline` as the text's **baseline**, not its top.
    ///
    /// [`draw`](Self::draw) anchors to the top of the line, which is the right
    /// default for laying out rows. Every coordinate in a cairo-style layout is
    /// a baseline, though, so porting one through `draw` silently drops all of
    /// its text by one ascent. Use this when transcribing such a layout and the
    /// numbers carry over unchanged.
    pub fn draw_baseline(
        &mut self,
        list: &mut DrawList,
        baseline: Point,
        s: &str,
        color: Rgba,
    ) -> f32 {
        let top = Point::new(baseline.x, baseline.y - self.ascent());
        self.draw(list, top, s, color)
    }

    /// [`draw_baseline`](Self::draw_baseline) with a clip rect.
    pub fn draw_baseline_clipped(
        &mut self,
        list: &mut DrawList,
        baseline: Point,
        s: &str,
        color: Rgba,
        clip: crate::geom::Rect,
    ) -> f32 {
        let top = Point::new(baseline.x, baseline.y - self.ascent());
        self.draw_clipped(list, top, s, color, clip, 1.0)
    }

    /// X offset (logical px) of the caret sitting before byte `index`.
    pub fn caret_x(&mut self, s: &str, index: usize) -> f32 {
        self.caret_x_weighted(s, index, Weight::Regular)
    }

    /// Caret offset in a given weight — must match the weight the field draws
    /// in, or the caret sits away from the character it precedes.
    pub fn caret_x_weighted(&mut self, s: &str, index: usize, weight: Weight) -> f32 {
        self.caret_x_sized(s, index, weight, FONT_SIZE)
    }

    /// Caret offset at a specific size — like the weight, it must match the
    /// size the field draws in.
    pub fn caret_x_sized(&mut self, s: &str, index: usize, weight: Weight, size: f32) -> f32 {
        let l = self.layout(s, weight, size);
        Shaper::caret_x(&l, index)
    }

    /// Byte index of the caret position nearest to `x` (logical px from the
    /// start of the string).
    pub fn caret_index(&mut self, s: &str, x: f32) -> usize {
        self.caret_index_sized(s, x, Weight::Regular, FONT_SIZE)
    }

    /// [`caret_index`](Self::caret_index) for text drawn in `weight` at
    /// `size` — they must match the field's, as with
    /// [`caret_x_sized`](Self::caret_x_sized).
    pub fn caret_index_sized(&mut self, s: &str, x: f32, weight: Weight, size: f32) -> usize {
        let l = self.layout(s, weight, size);
        Shaper::caret_index(&l, s, x)
    }
}

/// Handle for the background fallback-font loader: fonts arrive on `rx`, and
/// on Unix `wake_read` (in the main poll set) becomes readable when one is
/// ready. Elsewhere, poll the channels.
pub struct FallbackLoad {
    pub rx: mpsc::Receiver<Font>,
    /// Colour-emoji font bytes (for [`TextSystem::add_emoji`]), delivered by
    /// the same loader thread and signalled on the same wake pipe.
    pub emoji_rx: mpsc::Receiver<Vec<u8>>,
    #[cfg(unix)]
    pub wake_read: RawFd,
    /// The write end, held open for the life of the handle. It must outlive the
    /// loader thread: a pipe whose only writer has closed reports readable
    /// forever, which turns a blocking `poll` in the caller's event loop into a
    /// spin as soon as the last font lands.
    #[cfg(unix)]
    _wake_write: RawFd,
}

#[cfg(unix)]
impl FallbackLoad {
    /// Drain the wake pipe after poll() saw it readable.
    pub fn drain_wake(&self) {
        let mut buf = [0u8; 64];
        loop {
            let n = unsafe { libc::read(self.wake_read, buf.as_mut_ptr().cast(), buf.len()) };
            if n <= 0 {
                break;
            }
        }
    }
}

/// Spawn a thread that finds and reads the (large) CJK fallback font and the
/// colour-emoji font off the critical path, delivering each over a channel and
/// poking a self-pipe so the GUI loop notices and folds it in. Returns
/// immediately.
pub fn spawn_fallback_loader() -> FallbackLoad {
    #[cfg(unix)]
    let (wake_read, wake_write) = {
        let mut fds = [0i32; 2];
        let ok = unsafe { libc::pipe2(fds.as_mut_ptr(), libc::O_CLOEXEC | libc::O_NONBLOCK) } == 0;
        if ok {
            (fds[0], fds[1])
        } else {
            (-1, -1)
        }
    };
    // Pokes the wake pipe, where there is one.
    let wake = move || {
        #[cfg(unix)]
        if wake_write >= 0 {
            unsafe { libc::write(wake_write, [1u8].as_ptr().cast(), 1) };
        }
    };
    let (tx, rx) = mpsc::channel();
    let (emoji_tx, emoji_rx) = mpsc::channel();
    std::thread::spawn(move || {
        let db = system_fonts();
        load_fallback_fonts(&db, |font| {
            if tx.send(font).is_ok() {
                wake();
            }
        });
        let emoji = load_emoji_font(&db);
        assert!(
            emoji.is_some() || std::env::var_os("STAGE_REQUIRE_FONTS").is_none(),
            "no colour emoji font installed"
        );
        if let Some(bytes) = emoji {
            if emoji_tx.send(bytes).is_ok() {
                wake();
            }
        }
        // Deliberately not closed here — see `FallbackLoad::_wake_write`. Both
        // ends live as long as the process, like the loader's own channel.
    });
    FallbackLoad {
        rx,
        emoji_rx,
        #[cfg(unix)]
        wake_read,
        #[cfg(unix)]
        _wake_write: wake_write,
    }
}

/// The installed fonts: on Linux found the way fontconfig would (its config
/// files, read in pure Rust) — no `fc-match` subprocess; on Windows, the
/// system's and the user's Fonts folders.
fn system_fonts() -> fontdb::Database {
    let mut db = fontdb::Database::new();
    db.load_system_fonts();
    db
}

/// Face `id`'s bytes and index, read in full (a fallback lives for the
/// process, and harfrust and swash both want the whole file).
fn face_bytes(db: &fontdb::Database, id: fontdb::ID) -> Option<(Vec<u8>, u32)> {
    db.with_face_data(id, |data, index| (data.to_vec(), index))
}

/// Faces in preference order: family names containing one of `prefer`, in
/// that order, then everything else; regular weight and upright style first.
fn ranked<'a>(db: &'a fontdb::Database, prefer: &[&str]) -> Vec<&'a fontdb::FaceInfo> {
    let mut faces: Vec<&fontdb::FaceInfo> = db.faces().collect();
    let rank = |f: &fontdb::FaceInfo| {
        let fam = f.families.first().map(|(n, _)| n.as_str()).unwrap_or("");
        let p = prefer
            .iter()
            .position(|w| fam.contains(w))
            .unwrap_or(prefer.len());
        (
            p,
            f.weight.0.abs_diff(400),
            f.style != fontdb::Style::Normal,
        )
    };
    faces.sort_by_key(|f| rank(f));
    faces
}

/// The colour-emoji font's bytes: the first face that maps U+1F600 and
/// carries colour glyphs (a monochrome emoji face does not count).
fn load_emoji_font(db: &fontdb::Database) -> Option<Vec<u8>> {
    for f in ranked(db, &["Noto Color Emoji", "Segoe UI Emoji", "Emoji"]) {
        let Some((bytes, index)) = face_bytes(db, f.id) else {
            continue;
        };
        let Some(font) = Font::from_bytes(bytes.clone(), index) else {
            continue;
        };
        if index == 0 && font.covers('\u{1F600}') && font.has_color() {
            return Some(bytes);
        }
    }
    None
}

/// The fallback fonts and the colour-emoji font, found and read now, on this
/// thread — for a program that renders text on demand rather than in a loop
/// that can fold them in later (a title bar baked once; the first one waits).
pub fn load_fallbacks_now() -> (Vec<Font>, Option<Vec<u8>>) {
    let db = system_fonts();
    let mut fonts = Vec::new();
    load_fallback_fonts(&db, |f| fonts.push(f));
    (fonts, load_emoji_font(&db))
}

/// Representative Han ideograph used to confirm a candidate really covers CJK
/// — a font whose name promises CJK can still lack it.
const CJK_PROBE: char = '漢';

/// One probe character per script the embedded face lacks, with the families
/// to prefer for it. CJK comes first: it is the one most text needs.
const SCRIPTS: &[(char, &[&str])] = &[
    (
        CJK_PROBE,
        &[
            "Noto Sans CJK",
            "Source Han Sans",
            "Noto Sans SC",
            "Noto Sans JP",
            "CJK",
            "WenQuanYi",
            "Droid Sans Fallback",
            // Windows' own.
            "Microsoft YaHei",
            "Yu Gothic",
            "Malgun Gothic",
        ],
    ),
    ('א', &["Noto Sans Hebrew"]),
    ('ا', &["Noto Sans Arabic", "Noto Naskh Arabic"]),
    ('अ', &["Noto Sans Devanagari"]),
    ('অ', &["Noto Sans Bengali"]),
    ('ਗ', &["Noto Sans Gurmukhi"]),
    ('ગ', &["Noto Sans Gujarati"]),
    ('த', &["Noto Sans Tamil"]),
    ('త', &["Noto Sans Telugu"]),
    ('ತ', &["Noto Sans Kannada"]),
    ('മ', &["Noto Sans Malayalam"]),
    ('ස', &["Noto Sans Sinhala"]),
    ('ก', &["Noto Sans Thai"]),
    ('ລ', &["Noto Sans Lao"]),
    ('ក', &["Noto Sans Khmer"]),
    ('က', &["Noto Sans Myanmar"]),
    ('ა', &["Noto Sans Georgian"]),
    ('Ա', &["Noto Sans Armenian"]),
    ('አ', &["Noto Sans Ethiopic"]),
    ('⌘', &["Noto Sans Symbols", "Segoe UI Symbol"]),
    ('⮕', &["Noto Sans Symbols 2", "Segoe UI Symbol"]),
];

/// Fallback fonts for scripts the embedded face lacks, best first (CJK
/// leads): for each script, the most preferred installed face that actually
/// maps its probe character — a name is not a promise — unless a font already
/// chosen covers it.
/// Each is passed to `found` as soon as it is read. Nothing installed for a
/// script: its text renders as tofu, exactly as without a fallback.
fn load_fallback_fonts(db: &fontdb::Database, mut found: impl FnMut(Font)) {
    let embedded = Font::from_shared(Arc::new(FONT_BYTES), 0);
    let mut chosen: Vec<Font> = Vec::new();
    for &(probe, prefer) in SCRIPTS {
        if embedded.as_ref().is_some_and(|f| f.covers(probe))
            || chosen.iter().any(|f| f.covers(probe))
        {
            continue;
        }
        let font = ranked(db, prefer).into_iter().find_map(|f| {
            // Cheap test on the mapped data before copying a 20 MB file.
            let covers = db
                .with_face_data(f.id, |data, index| {
                    swash::FontRef::from_index(data, index as usize)
                        .is_some_and(|r| r.charmap().map(probe) != 0)
                })
                .unwrap_or(false);
            if covers {
                face_bytes(db, f.id).and_then(|(b, i)| Font::from_bytes(b, i))
            } else {
                None
            }
        });
        if let Some(font) = font {
            chosen.push(font.clone());
            found(font);
        }
    }
}

/// The raster size [`TextSystem::draw_icon`] uses for an icon `want`
/// physical px across: that size, to the nearest pixel, up to
/// [`SIZED_EXACT`]; above it the next step up, so it is only ever shrunk.
fn sized_px(want: f32) -> u32 {
    let n = want.round().max(1.0) as u32;
    if n <= SIZED_EXACT {
        return n;
    }
    let mut step = SIZED_EXACT as f32;
    while step < want - 0.01 {
        step *= SIZED_STEP;
    }
    step.ceil() as u32
}

fn uv_rect(x: u32, y: u32, w: u32, h: u32) -> [f32; 4] {
    let s = ATLAS_SIZE as f32;
    [
        x as f32 / s,
        y as f32 / s,
        (x + w) as f32 / s,
        (y + h) as f32 / s,
    ]
}

/// Rasterize one registered icon at the given output scale into a
/// premultiplied-RGBA buffer.
fn rasterize_icon(def: &IconDef, scale: f32) -> Option<IconSource> {
    let Some(svg) = def.svg else {
        return Some(spinner_source(def.id));
    };
    let px = (ICON_RASTER * scale).round().max(1.0) as u32;
    let opt = usvg::Options::default();
    let rgba = rasterize_svg(svg, px, def.mono, &opt)?;
    Some(IconSource {
        id: def.id,
        w: px,
        h: px,
        rgba,
    })
}

/// An SVG rasterized to `px`×`px` premultiplied RGBA, scaled to fit — for
/// pixels an app composes itself (a drag icon). None if it doesn't parse.
pub fn rasterize_svg_rgba(bytes: &[u8], px: u32) -> Option<Vec<u8>> {
    rasterize_svg(bytes, px, false, &usvg::Options::default())
}

/// Rasterize one SVG to a `px`×`px` premultiplied-RGBA buffer, scaled to fit.
/// `mono` whitens the result (keeps only the shape's coverage) so the draw-time
/// tint recolours it.
fn rasterize_svg(bytes: &[u8], px: u32, mono: bool, opt: &usvg::Options) -> Option<Vec<u8>> {
    let tree = usvg::Tree::from_data(bytes, opt).ok()?;
    let mut pixmap = tiny_skia::Pixmap::new(px, px)?;
    let size = tree.size();
    let sx = px as f32 / size.width();
    let sy = px as f32 / size.height();
    resvg::render(
        &tree,
        tiny_skia::Transform::from_scale(sx, sy),
        &mut pixmap.as_mut(),
    );
    let mut rgba = pixmap.take(); // premultiplied RGBA
    if mono {
        for p in rgba.chunks_exact_mut(4) {
            let a = p[3];
            (p[0], p[1], p[2]) = (a, a, a);
        }
    }
    Some(rgba)
}

/// Procedural busy spinner: a ring with an angular alpha fade and a gap.
/// Whitened premultiplied RGBA so it tints like the monochrome icons. Drawn
/// procedurally rather than from an SVG so every app gets one for free.
fn spinner_source(id: IconId) -> IconSource {
    const S: u32 = 64;
    let mut rgba = vec![0u8; (S * S * 4) as usize];
    let c = S as f32 / 2.0;
    let outer = 28.0;
    let inner = 20.0;
    for y in 0..S {
        for x in 0..S {
            let dx = x as f32 + 0.5 - c;
            let dy = y as f32 + 0.5 - c;
            let r = (dx * dx + dy * dy).sqrt();
            // 1px soft edge on both radii
            let ring = (outer - r).clamp(0.0, 1.0) * (r - inner).clamp(0.0, 1.0);
            if ring <= 0.0 {
                continue;
            }
            // angle 0..1, fading tail with a gap at the head
            let angle = dy.atan2(dx) / (2.0 * std::f32::consts::PI) + 0.5;
            let fade = (angle * 1.15).min(1.0) * if angle > 0.95 { 0.0 } else { 1.0 };
            let a = (ring * fade * 255.0) as u8;
            let idx = ((y * S + x) * 4) as usize;
            rgba[idx..idx + 4].copy_from_slice(&[a, a, a, a]);
        }
    }
    IconSource {
        id,
        w: S,
        h: S,
        rgba,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::shape::{BOLD_BYTES, EXTRA_BOLD_BYTES, FACES, FACE_SLOT_BASE};

    /// A TextSystem on a headless device, or None without a GPU (skipped).
    fn ts() -> Option<(crate::Gfx, TextSystem)> {
        let g = match crate::Gfx::headless("text-test") {
            Ok(g) => g,
            Err(e) => {
                // STAGE_REQUIRE_GPU=1 turns the skip into a failure.
                assert!(
                    std::env::var_os("STAGE_REQUIRE_GPU").is_none(),
                    "no headless device: {e}"
                );
                return None;
            }
        };
        let t = TextSystem::new(&g.device, &g.mem_props, 1.0).ok()?;
        Some((g, t))
    }

    #[test]
    fn metrics_match_the_fontdue_era() {
        let Some((g, mut t)) = ts() else { return };
        // fontdue's horizontal_line_metrics for NotoSans at 18 px.
        assert!((t.line_height() - 24.516).abs() < 1e-3);
        assert!((t.ascent() - 19.242).abs() < 1e-3);
        t.destroy_atlases(&g.device);
    }

    #[test]
    fn an_added_face_shapes_and_rasterizes() {
        let Some((g, mut t)) = ts() else { return };
        // The embedded ExtraBold bytes, added as if read from a file.
        let face = t.add_face(Font::from_bytes(EXTRA_BOLD_BYTES.to_vec(), 0).expect("a font"));
        let added = t.layout("Hello", face, 24.0);
        let embedded = t.layout("Hello", Weight::ExtraBold, 24.0);
        assert_eq!(added.width, embedded.width, "same face, same advances");
        assert!(
            added.glyphs.iter().all(|g| g.font == FACE_SLOT_BASE),
            "drawn from the added face"
        );
        let first = added.glyphs[0];
        assert!(
            t.glyph(first.font, first.gid, 24.0, 0).is_some(),
            "rasterizes from its slot"
        );
        t.destroy_atlases(&g.device);
    }

    #[test]
    fn an_added_face_falls_back_for_missing_characters() {
        let Some((g, mut t)) = ts() else { return };
        let mut fallbacks = Vec::new();
        load_fallback_fonts(&system_fonts(), |f| fallbacks.push(f));
        let Some(cjk) = (!fallbacks.is_empty()).then(|| fallbacks.remove(0)) else {
            assert!(
                std::env::var_os("STAGE_REQUIRE_FONTS").is_none(),
                "no CJK fallback installed"
            );
            return t.destroy_atlases(&g.device);
        };
        t.add_fallback(cjk);
        // A face with no CJK: the character comes from the fallback after it.
        let face = t.add_face(Font::from_bytes(BOLD_BYTES.to_vec(), 0).expect("a font"));
        let l = t.layout("A漢", face, FONT_SIZE);
        assert_eq!(
            l.glyphs[0].font, FACE_SLOT_BASE,
            "Latin from the added face"
        );
        assert_eq!(l.glyphs[1].font as usize, FACES, "CJK from the fallback");
        t.destroy_atlases(&g.device);
    }

    #[test]
    fn shaping_kerns_and_ligates() {
        let Some((g, mut t)) = ts() else { return };
        let av = t.measure("AV").x;
        let (a, v) = (t.measure("A").x, t.measure("V").x);
        assert!(av < a + v - 0.3, "AV {av} vs A+V {}", a + v);
        assert!(
            t.layout("office", Weight::Regular, FONT_SIZE).glyphs.len() < 6,
            "ff/fi ligatures"
        );
        t.destroy_atlases(&g.device);
    }

    #[test]
    fn carets_round_trip_and_rtl_reverses() {
        let Some((g, mut t)) = ts() else { return };
        let s = "Hello world";
        for i in [0, 1, 5, 6, s.len()] {
            let x = t.caret_x(s, i);
            assert_eq!(t.caret_index(s, x + 0.01), i, "index {i} at x {x}");
            let x = t.caret_x_sized(s, i, Weight::Bold, 22.0);
            assert_eq!(
                t.caret_index_sized(s, x + 0.01, Weight::Bold, 22.0),
                i,
                "bold 22: index {i} at x {x}"
            );
        }
        // Hebrew is in Noto Sans: one RTL run, visually reversed.
        let l = t.layout("שלום", Weight::Regular, FONT_SIZE);
        assert!(l.glyphs.iter().all(|g| g.rtl));
        assert!(l.glyphs.first().unwrap().cluster > l.glyphs.last().unwrap().cluster);
        assert_eq!(
            t.caret_x("שלום", 0),
            l.width,
            "an RTL caret starts at the right"
        );
        t.destroy_atlases(&g.device);
    }

    #[test]
    fn system_fallbacks_cover_cjk_and_fuse_emoji() {
        let Some((g, mut t)) = ts() else { return };
        let db = system_fonts();
        let mut fallbacks = Vec::new();
        load_fallback_fonts(&db, |f| fallbacks.push(f));
        let cjk = (!fallbacks.is_empty()).then(|| fallbacks.remove(0));
        assert!(
            cjk.is_some() || std::env::var_os("STAGE_REQUIRE_FONTS").is_none(),
            "no CJK fallback installed"
        );
        if let Some(cjk) = cjk {
            assert!(cjk.covers(CJK_PROBE));
            t.add_fallback(cjk);
            let l = t.layout("漢字", Weight::Regular, FONT_SIZE);
            assert!(
                l.glyphs.iter().all(|g| g.font as usize == FACES),
                "CJK from the fallback"
            );
            assert!(t
                .glyph(l.glyphs[0].font, l.glyphs[0].gid, FONT_SIZE, 0)
                .is_some_and(|g| g.w > 0.0));
            // Latin after CJK returns to the asked-for weight; the CJK
            // punctuation and the space before it stay in the fallback.
            let runs = t.shaper.borrow().font_runs("漢字。 Bold 12", 1);
            let slots: Vec<u16> = runs.iter().map(|(f, _)| *f).collect();
            assert_eq!(slots, vec![FACES as u16, 1], "{runs:?}");
            assert_eq!(&"漢字。 Bold 12"[runs[1].1.clone()], "Bold 12");
        }
        for f in fallbacks {
            t.add_fallback(f);
        }
        if std::env::var_os("STAGE_REQUIRE_FONTS").is_some() {
            for probe in ['א', 'ا', 'अ', 'ก'] {
                let l = t.layout(&probe.to_string(), Weight::Regular, FONT_SIZE);
                assert!(
                    l.glyphs[0].font >= 2 && l.glyphs[0].gid != 0,
                    "{probe} from a script fallback"
                );
            }
        }
        let emoji = load_emoji_font(&db);
        assert!(
            emoji.is_some() || std::env::var_os("STAGE_REQUIRE_FONTS").is_none(),
            "no colour emoji font installed"
        );
        if let Some(bytes) = emoji {
            t.add_emoji(bytes);
            let family = t.layout("a👨\u{200d}👩\u{200d}👧b", Weight::Regular, FONT_SIZE);
            // Every part of the sequence comes from the colour font, even
            // where a symbol fallback has its own copies. Noto Color Emoji
            // draws one family; Segoe UI Emoji its members side by side.
            let inner = &family.glyphs[1..family.glyphs.len() - 1];
            let fonts: Vec<u16> = family.glyphs.iter().map(|g| g.font).collect();
            assert!(!inner.is_empty(), "{fonts:?}");
            assert!(inner.iter().all(|g| g.font == EMOJI_SLOT), "{fonts:?}");
            assert_ne!(family.glyphs[0].font, EMOJI_SLOT, "a stays text");
            if !cfg!(windows) {
                assert_eq!(family.glyphs.len(), 3, "a, one fused family, b");
            }
            let gi = t
                .glyph(EMOJI_SLOT, family.glyphs[1].gid, FONT_SIZE, 0)
                .expect("emoji rasterizes");
            assert!(gi.color);
            assert_eq!(
                t.layout("👍🏽", Weight::Regular, FONT_SIZE).glyphs.len(),
                1,
                "skin tone fuses"
            );
        }
        t.destroy_atlases(&g.device);
    }

    #[test]
    fn small_icons_raster_at_their_size_and_large_ones_in_steps() {
        assert_eq!(sized_px(14.0), 14);
        assert_eq!(sized_px(13.6), 14);
        assert_eq!(sized_px(0.2), 1);
        assert_eq!(sized_px(48.0), 48);
        // Above the exact range: a step at or above, never below.
        assert_eq!(sized_px(49.0), 54);
        assert_eq!(sized_px(54.0), 54);
        assert_eq!(sized_px(55.0), 61);
        for w in [49.0f32, 60.0, 72.0, 100.0, 300.0] {
            let px = sized_px(w) as f32;
            assert!(px >= w && px < w * SIZED_STEP + 1.0, "{w} -> {px}");
        }
    }
}
