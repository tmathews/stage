//! Shaping and laying out text, apart from drawing it. Text is shaped with
//! harfrust (kerning, ligatures, complex scripts, emoji sequences) after
//! bidi ordering (unicode-bidi), along a fallback chain: the face asked
//! for, the embedded face, system fallbacks (CJK), then the colour emoji
//! font.
//!
//! The app's [`Stage`](crate::Stage) owns the shaper and the window's text
//! system shares it, so a label measures exactly as it draws, and measures
//! before a window opens or in a test without one.

use std::collections::HashMap;
use std::ops::Range;
use std::rc::Rc;
use std::sync::Arc;

use crate::app::{Align, Label};

/// The primary font is embedded, while the CJK fallback is loaded from the
/// system. That asymmetry is deliberate:
///
/// - **Bootstrap.** Something has to draw the first frame. The embedded font is
///   available synchronously — no fontconfig, no `fc-match` subprocess, no file
///   I/O. The CJK font can be asynchronous precisely because it is an
///   *enhancement*: text renders immediately in Latin and CJK folds in later via
///   [`Shaper::add_fallback`]. A system-loaded primary would have to block
///   startup on a subprocess, a read and a parse, or leave nothing to draw with.
/// - **Size.** This file is ~600 KB; Noto Sans CJK is ~19 MB, over 30× larger.
///   Embedding that in every binary would cost far more than the scripts most
///   sessions render.
/// - **Stable metrics.** Layout is measured, not fixed. Pinning the primary
///   font pins that geometry. A fallback perturbs far less, since it only
///   supplies glyphs the primary lacks.
///
/// The cost is that on a normally-provisioned desktop this duplicates a font
/// already installed system-wide. That is judged worth a guaranteed first frame,
/// especially for apps that may run before a session is fully up.
pub(crate) static FONT_BYTES: &[u8] = include_bytes!("../assets/NotoSans-Regular.ttf");
/// Bold face, embedded alongside the regular one.
///
/// Synthesising bold (drawing the same glyphs offset) looks visibly wrong at UI
/// sizes, and resolving a system face would reintroduce the fontconfig lookup
/// the regular face is embedded to avoid. ~630 KB is the honest cost.
pub(crate) static BOLD_BYTES: &[u8] = include_bytes!("../assets/NotoSans-Bold.ttf");
/// Medium and ExtraBold, for the same reasons (~620 KB each): the weights
/// a heading or a label between regular and bold is drawn in.
static MEDIUM_BYTES: &[u8] = include_bytes!("../assets/NotoSans-Medium.ttf");
pub(crate) static EXTRA_BOLD_BYTES: &[u8] = include_bytes!("../assets/NotoSans-ExtraBold.ttf");
/// The embedded faces' slots in `fonts`, one per [`Weight`]; fallbacks
/// follow.
pub(crate) const FACES: usize = 4;

/// A font face — shared bytes and a face index — ready to shape (harfrust)
/// and rasterize (swash). Cheap to clone.
#[derive(Clone)]
pub struct Font {
    shaper: harfrust::Font,
    data: Arc<dyn AsRef<[u8]> + Send + Sync>,
    index: u32,
}

impl Font {
    /// Face `index` of a font file's bytes; `None` if it isn't a font.
    pub fn from_bytes(data: Vec<u8>, index: u32) -> Option<Font> {
        Self::from_shared(Arc::new(data), index)
    }

    pub(crate) fn from_shared(
        data: Arc<dyn AsRef<[u8]> + Send + Sync>,
        index: u32,
    ) -> Option<Font> {
        swash::FontRef::from_index((*data).as_ref(), index as usize)?;
        let shaper = harfrust::Font::new(data.clone(), index)?;
        Some(Font {
            shaper,
            data,
            index,
        })
    }

    pub(crate) fn swash(&self) -> swash::FontRef<'_> {
        swash::FontRef::from_index((*self.data).as_ref(), self.index as usize)
            .expect("validated in from_shared")
    }

    pub(crate) fn covers(&self, ch: char) -> bool {
        self.swash().charmap().map(ch) != 0
    }

    /// Carries colour glyphs: bitmap strikes (CBDT, sbix) or COLR layers.
    pub(crate) fn has_color(&self) -> bool {
        let f = self.swash();
        [b"CBDT", b"sbix", b"COLR"]
            .iter()
            .any(|t| f.table(swash::tag_from_bytes(t)).is_some())
    }
}

/// The emoji font's slot in glyph keys and layouts (the others index `fonts`).
pub(crate) const EMOJI_SLOT: u16 = u16::MAX;
/// Faces from [`Shaper::add_face`] take the slots from here up, so adding
/// one never moves a fallback's slot.
pub(crate) const FACE_SLOT_BASE: u16 = 0x8000;

/// One shaped glyph, in logical px at the size it was laid out for, in visual
/// order. `pen` is where the pen stood; `x`/`y` add the glyph's offset.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Placed {
    pub font: u16,
    pub gid: u32,
    pub pen: f32,
    pub x: f32,
    pub y: f32,
    pub adv: f32,
    /// Byte index of the cluster's first character in the laid-out string.
    pub cluster: u32,
    pub rtl: bool,
}

pub(crate) struct Layout {
    pub glyphs: Vec<Placed>,
    pub width: f32,
}

/// How glyphs spread along a line: `tracking` adds that fraction of the size
/// between characters, and `stretch` widens (above 1) or narrows them.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct Spacing {
    pub tracking: f32,
    pub stretch: f32,
}

impl Spacing {
    pub const PLAIN: Spacing = Spacing {
        tracking: 0.0,
        stretch: 1.0,
    };
}

/// Characters that belong to the run before them, whatever covers them:
/// joiners, variation selectors, skin tones, tags, the keycap, and the common
/// combining-mark blocks. Splitting a sequence across fonts would break it.
fn joins_previous(ch: char) -> bool {
    matches!(ch as u32,
        0x200C | 0x200D | 0x20E3 | 0xFE00..=0xFE0F | 0x1F3FB..=0x1F3FF | 0xE0020..=0xE007F
        | 0x0300..=0x036F | 0x0483..=0x0489 | 0x0591..=0x05BD | 0x064B..=0x065F | 0x0670
        | 0x0900..=0x0903 | 0x093A..=0x094F | 0x1AB0..=0x1AFF | 0x1DC0..=0x1DFF | 0x20D0..=0x20FF
        | 0xFE20..=0xFE2F)
}

/// Characters drawn as emoji by default: the blocks of pictographs,
/// emoticons, transport, the further pictographs, coloured shapes, and the
/// regional indicators that pair into flags. A symbol font may carry
/// monochrome copies of them (Windows' Segoe UI Symbol does), which must not
/// win over the colour font.
fn emoji_presentation(ch: char) -> bool {
    matches!(ch as u32,
        0x1F1E6..=0x1F1FF | 0x1F300..=0x1F64F | 0x1F680..=0x1F6FF | 0x1F7E0..=0x1F7EB
        | 0x1F900..=0x1F9FF | 0x1FA70..=0x1FAFF)
}

/// A face added with [`Shaper::add_face`].
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub struct FaceId(u16);

impl FaceId {
    /// Faces are numbered from 0 in the order they were added.
    pub fn index(self) -> u16 {
        self.0
    }
}

/// Which face to draw with: an embedded weight, or a face the app added.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug, Default)]
pub enum Weight {
    #[default]
    Regular,
    Bold,
    Medium,
    ExtraBold,
    /// A face from [`Shaper::add_face`]: a game's pixel font, a brand
    /// typeface.
    Face(FaceId),
}

/// A font the app loaded with [`Engine::font`](crate::Engine::font), for
/// [`Label::font`].
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub struct FontId(pub(crate) u16);

impl FontId {
    pub(crate) fn weight(self) -> Weight {
        Weight::Face(FaceId(self.0))
    }
}

/// A font's lines at one size, in the units the size was given in. Each is
/// a distance from the baseline, downward for the descent.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct FontMetrics {
    /// From the baseline up to the top of the tallest letters' space.
    pub ascent: f32,
    /// From the baseline down to the bottom of the deepest letters' space.
    pub descent: f32,
    /// From one line's baseline to the next: ascent, descent and the gap
    /// the font asks for between lines.
    pub line_height: f32,
    /// The height of capital letters, such as H.
    pub cap_height: f32,
    /// The height of lowercase letters without ascenders, such as x.
    pub x_height: f32,
}

/// One line of a [`TextLayout`].
#[derive(Clone, Debug, Default, PartialEq)]
pub struct TextLine {
    /// The bytes of the label's text on this line.
    pub start: usize,
    pub end: usize,
    /// Its left edge, wherever the alignment put it.
    pub x: f32,
    /// The top of the line's space, readings included.
    pub top: f32,
    pub baseline: f32,
    pub width: f32,
    /// Each character boundary's byte and its distance from `x`, in byte
    /// order, the line's end included.
    carets: Vec<(usize, f32)>,
}

impl TextLine {
    /// The distance from `x` to the caret before byte `index`, clamped to
    /// the line.
    fn caret_x(&self, index: usize) -> f32 {
        match self.carets.binary_search_by_key(&index, |c| c.0) {
            Ok(i) => self.carets[i].1,
            // Inside a character: its start.
            Err(0) => self.carets.first().map_or(0.0, |c| c.1),
            Err(i) => self.carets[i - 1].1,
        }
    }
}

/// A label laid out as [`Draw::Label`](crate::Draw::Label) draws it, in the
/// label's own coordinates: where each line and character falls, and the
/// size it ends up after fitting. Byte indexes are into the label's text.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct TextLayout {
    /// The size drawn at: the label's, or smaller to fit its box.
    pub size: f32,
    /// The face's lines at that size.
    pub metrics: FontMetrics,
    /// The lines' space: x, y, width and height. Readings are inside it.
    pub bounds: [f32; 4],
    /// Where glyphs put ink: x, y, width and height. Tighter than the
    /// bounds, for centring text by how it looks. Empty text has none.
    pub ink: [f32; 4],
    pub lines: Vec<TextLine>,
}

impl TextLayout {
    /// The line holding the caret before byte `index`: the first that
    /// contains it, or the one it ends.
    fn line_of(&self, index: usize) -> Option<&TextLine> {
        self.lines
            .iter()
            .find(|l| index >= l.start && index < l.end)
            .or_else(|| self.lines.iter().rev().find(|l| index >= l.start))
            .or(self.lines.first())
    }

    /// The caret before byte `index`: its x, and the top and height of the
    /// letters' space on its line.
    pub fn caret(&self, index: usize) -> [f32; 3] {
        let Some(l) = self.line_of(index) else {
            return [self.bounds[0], self.bounds[1], 0.0];
        };
        let m = &self.metrics;
        [
            l.x + l.caret_x(index),
            l.baseline - m.ascent,
            m.ascent + m.descent,
        ]
    }

    /// The byte of the caret nearest a point: for a click in a text field,
    /// or which word was touched.
    pub fn index_at(&self, x: f32, y: f32) -> usize {
        let line = self
            .lines
            .iter()
            .take_while(|l| l.top <= y)
            .last()
            .or(self.lines.first());
        let Some(l) = line else {
            return 0;
        };
        l.carets
            .iter()
            .min_by(|a, b| {
                let (da, db) = ((l.x + a.1 - x).abs(), (l.x + b.1 - x).abs());
                da.total_cmp(&db)
            })
            .map_or(l.start, |c| c.0)
    }

    /// Boxes round the bytes from `start` to `end`, one per line they fall
    /// on, as x, y, width and height: to underline a word, highlight a
    /// selection, or place something over part of the text.
    pub fn rects(&self, start: usize, end: usize) -> Vec<[f32; 4]> {
        let m = &self.metrics;
        self.lines
            .iter()
            .filter(|l| start < l.end.max(l.start + 1) && end > l.start)
            .map(|l| {
                let a = l.caret_x(start.max(l.start));
                let b = l.caret_x(end.min(l.end));
                [
                    l.x + a.min(b),
                    l.baseline - m.ascent,
                    (b - a).abs(),
                    m.ascent + m.descent,
                ]
            })
            .collect()
    }
}

/// Fonts and the shaping of text with them, cached.
pub struct Shaper {
    /// The shaping chain: regular, bold, medium, extra bold, then fallbacks
    /// (such as Noto Sans CJK) consulted in order for characters the face
    /// lacks. Fallbacks arrive from the window's background loader.
    fonts: Vec<Font>,
    /// Faces the app added ([`Shaper::add_face`]), at slots from
    /// [`FACE_SLOT_BASE`].
    faces: Vec<Font>,
    /// The colour-emoji font, consulted last (and first for a character with
    /// emoji presentation, U+FE0F). `None` until the loader delivers it.
    emoji: Option<Font>,
    pub(crate) scaler: swash::scale::ScaleContext,
    /// Shaped strings, by text, weight, size and spacing; cleared when the
    /// fallback chain changes (and when it grows past a bound).
    layouts: HashMap<(String, Weight, u16, u32, u32), Rc<Layout>>,
    /// Each glyph's ink box at a size: left, top, right and bottom from
    /// its pen, y down. `None` for a glyph with no ink.
    inks: HashMap<(u16, u32, u16), Option<[f32; 4]>>,
}

impl Default for Shaper {
    fn default() -> Shaper {
        Shaper::new()
    }
}

impl Shaper {
    /// The embedded faces, without fallbacks.
    pub fn new() -> Shaper {
        let embedded = [FONT_BYTES, BOLD_BYTES, MEDIUM_BYTES, EXTRA_BOLD_BYTES];
        Shaper {
            fonts: embedded
                .iter()
                .map(|b| Font::from_shared(Arc::new(*b), 0).expect("embedded font"))
                .collect(),
            faces: Vec::new(),
            emoji: None,
            scaler: swash::scale::ScaleContext::new(),
            layouts: HashMap::new(),
            inks: HashMap::new(),
        }
    }

    /// Add a fallback font (such as Noto Sans CJK) once its background
    /// load finishes. Text shaped as tofu shapes again.
    pub fn add_fallback(&mut self, font: Font) {
        self.fonts.push(font);
        self.layouts.clear();
    }

    /// Add the colour-emoji font once its background load finishes.
    pub fn add_emoji(&mut self, data: Vec<u8>) {
        self.emoji = Font::from_bytes(data, 0);
        self.layouts.clear();
    }

    /// Add a face to draw with, read from a font file by the app.
    /// Characters the face lacks come from the embedded Regular face, then
    /// the fallbacks, then the emoji font.
    pub fn add_face(&mut self, font: Font) -> Weight {
        let id = FaceId(self.faces.len() as u16);
        assert!(FACE_SLOT_BASE + id.0 < EMOJI_SLOT, "too many faces");
        self.faces.push(font);
        Weight::Face(id)
    }

    fn base(weight: Weight) -> u16 {
        match weight {
            Weight::Regular => 0,
            Weight::Bold => 1,
            Weight::Medium => 2,
            Weight::ExtraBold => 3,
            Weight::Face(id) => FACE_SLOT_BASE + id.0,
        }
    }

    /// The face a weight draws with; the regular face for one not added.
    fn face(&self, weight: Weight) -> &Font {
        self.font(Self::base(weight)).unwrap_or(&self.fonts[0])
    }

    /// `weight`'s lines at `size`.
    pub fn metrics(&self, weight: Weight, size: f32) -> FontMetrics {
        let m = self.face(weight).swash().metrics(&[]).scale(size);
        FontMetrics {
            ascent: m.ascent,
            descent: m.descent,
            line_height: m.ascent + m.descent + m.leading,
            cap_height: m.cap_height,
            x_height: m.x_height,
        }
    }

    /// The font for a glyph slot.
    pub(crate) fn font(&self, slot: u16) -> Option<&Font> {
        match slot {
            EMOJI_SLOT => self.emoji.as_ref(),
            s if s >= FACE_SLOT_BASE => self.faces.get((s - FACE_SLOT_BASE) as usize),
            s => self.fonts.get(s as usize),
        }
    }

    /// The font slot for `ch` in a run whose face is `base`: the face if it
    /// has the character, else the first fallback that does, else the emoji
    /// font — which comes first for an emoji presentation sequence (`next`
    /// is U+FE0F) and for a character drawn as emoji by default. Fallbacks
    /// are regular-only: CJK drawn bold renders in the
    /// regular fallback rather than as tofu. Nothing covers it: the face's
    /// tofu box.
    fn pick(&self, ch: char, next: Option<char>, base: u16) -> u16 {
        let emoji = self.emoji.as_ref().is_some_and(|e| e.covers(ch));
        if emoji && (next == Some('\u{FE0F}') || emoji_presentation(ch)) {
            return EMOJI_SLOT;
        }
        if self.font(base).is_some_and(|f| f.covers(ch)) {
            return base;
        }
        // An added face missing a character (a pixel font without accents)
        // borrows it from the embedded face before the fallbacks.
        if base >= FACE_SLOT_BASE && self.fonts[0].covers(ch) {
            return 0;
        }
        if let Some(i) = (FACES..self.fonts.len()).find(|&i| self.fonts[i].covers(ch)) {
            return i as u16;
        }
        if emoji {
            EMOJI_SLOT
        } else {
            base
        }
    }

    /// Split `text` (logical order) into runs of one font each.
    pub(crate) fn font_runs(&self, text: &str, base: u16) -> Vec<(u16, Range<usize>)> {
        let mut runs: Vec<(u16, Range<usize>)> = Vec::new();
        let mut it = text.char_indices().peekable();
        while let Some((i, ch)) = it.next() {
            let next = it.peek().map(|&(_, c)| c);
            let end = i + ch.len_utf8();
            let slot = match runs.last() {
                Some(&(prev, _)) if joins_previous(ch) => prev,
                // A fallback keeps punctuation and spaces it covers, so a CJK
                // run's punctuation stays in the CJK face. Letters and digits
                // the face has go back to it: CJK fonts carry Latin too, and
                // keeping it would draw what follows CJK in the wrong weight.
                Some(&(prev, _))
                    if prev != base
                        && prev != EMOJI_SLOT
                        && self.font(prev).is_some_and(|f| f.covers(ch))
                        && (!ch.is_alphanumeric()
                            || !self.font(base).is_some_and(|f| f.covers(ch))) =>
                {
                    prev
                }
                _ => self.pick(ch, next, base),
            };
            match runs.last_mut() {
                Some((prev, r)) if *prev == slot => r.end = end,
                _ => runs.push((slot, i..end)),
            }
        }
        runs
    }

    /// Shape `s` at `size` logical px: bidi runs in visual order, each split
    /// into font runs and shaped with harfrust. Cached.
    pub(crate) fn layout(&mut self, s: &str, weight: Weight, size: f32) -> Rc<Layout> {
        self.shape(s, weight, size, Spacing::PLAIN)
    }

    /// [`layout`](Self::layout) spread by `spacing`: positions and advances
    /// stretched, and the tracking added between clusters (not after the
    /// last, so a line's width is its ink's).
    pub(crate) fn shape(
        &mut self,
        s: &str,
        weight: Weight,
        size: f32,
        spacing: Spacing,
    ) -> Rc<Layout> {
        let key = (
            s.to_string(),
            weight,
            size_key(size),
            spacing.tracking.to_bits(),
            spacing.stretch.to_bits(),
        );
        if let Some(l) = self.layouts.get(&key) {
            return l.clone();
        }
        let base = Self::base(weight);
        let mut glyphs = Vec::new();
        let mut pen = 0.0f32;
        let bidi = unicode_bidi::BidiInfo::new(s, None);
        for para in &bidi.paragraphs {
            let (levels, runs) = bidi.visual_runs(para, para.range.clone());
            for run in runs {
                let rtl = levels[run.start].is_rtl();
                let mut subs = self.font_runs(&s[run.clone()], base);
                if rtl {
                    subs.reverse();
                }
                for (slot, r) in subs {
                    let Some(font) = self.font(slot) else {
                        continue;
                    };
                    let text = &s[run.start + r.start..run.start + r.end];
                    let sf = harfrust::ShaperFont::new(&font.shaper);
                    let mut buf = harfrust::Buffer::new();
                    buf.push_str(text);
                    buf.set_direction(if rtl {
                        harfrust::Direction::RightToLeft
                    } else {
                        harfrust::Direction::LeftToRight
                    });
                    buf.guess_segment_properties();
                    if harfrust::shape(&sf, &mut buf, harfrust::ShapeOptions::new()).is_err() {
                        continue;
                    }
                    let k = size / f32::from(font.shaper.units_per_em());
                    for (info, p) in buf.glyph_infos().iter().zip(buf.glyph_positions()) {
                        let adv = p.x_advance as f32 * k;
                        glyphs.push(Placed {
                            font: slot,
                            gid: info.glyph_id,
                            pen,
                            x: pen + p.x_offset as f32 * k,
                            y: -(p.y_offset as f32) * k,
                            adv,
                            cluster: (run.start + r.start) as u32 + info.cluster,
                            rtl,
                        });
                        pen += adv;
                    }
                }
            }
        }
        if spacing != Spacing::PLAIN {
            let gap = spacing.tracking * size;
            let mut shift = 0.0;
            for i in 0..glyphs.len() {
                let g = &mut glyphs[i];
                g.pen = g.pen * spacing.stretch + shift;
                g.x = g.x * spacing.stretch + shift;
                g.adv *= spacing.stretch;
                // A cluster's glyphs (a letter and its accent) move together.
                if glyphs
                    .get(i + 1)
                    .is_some_and(|n| n.cluster != glyphs[i].cluster)
                {
                    shift += gap;
                }
            }
            pen = pen * spacing.stretch + shift;
        }
        let layout = Rc::new(Layout { glyphs, width: pen });
        if self.layouts.len() > 4096 {
            self.layouts.clear();
        }
        self.layouts.insert(key, layout.clone());
        layout
    }

    /// Glyph `gid` of font `slot` at `px` pixels, as swash renders it
    /// (alpha coverage, or straight-alpha colour for emoji), its outline
    /// moved right by `shift` of a pixel first.
    pub(crate) fn render_glyph(
        &mut self,
        slot: u16,
        gid: u32,
        px: f32,
        shift: f32,
    ) -> Option<swash::scale::image::Image> {
        // By field, not `self.font`: the scaler below borrows `self` mutably.
        let font = match slot {
            EMOJI_SLOT => self.emoji.as_ref()?,
            s if s >= FACE_SLOT_BASE => self.faces.get((s - FACE_SLOT_BASE) as usize)?,
            s => self.fonts.get(s as usize)?,
        };
        let mut scaler = self
            .scaler
            .builder(font.swash())
            .size(px)
            .hint(false)
            .build();
        swash::scale::Render::new(&[
            swash::scale::Source::ColorOutline(0),
            swash::scale::Source::ColorBitmap(swash::scale::StrikeWith::BestFit),
            swash::scale::Source::Outline,
        ])
        .format(swash::zeno::Format::Alpha)
        .offset(swash::zeno::Vector::new(shift, 0.0))
        .render(&mut scaler, gid as u16)
    }

    /// A glyph's ink at `size`: left, top, right and bottom from its pen, y
    /// down. From its outline, or its bitmap for a colour glyph.
    fn ink(&mut self, slot: u16, gid: u32, size: f32) -> Option<[f32; 4]> {
        let key = (slot, gid, size_key(size));
        if let Some(i) = self.inks.get(&key) {
            return *i;
        }
        let font = match slot {
            EMOJI_SLOT => self.emoji.as_ref(),
            s if s >= FACE_SLOT_BASE => self.faces.get((s - FACE_SLOT_BASE) as usize),
            s => self.fonts.get(s as usize),
        };
        let outline = font.and_then(|f| {
            let mut scaler = self.scaler.builder(f.swash()).size(size).build();
            scaler.scale_outline(gid as u16)
        });
        let ink = match outline {
            Some(o) => {
                let b = o.bounds();
                (b.max.x > b.min.x && b.max.y > b.min.y)
                    .then_some([b.min.x, -b.max.y, b.max.x, -b.min.y])
            }
            None => self.render_glyph(slot, gid, size, 0.0).and_then(|img| {
                let p = img.placement;
                (p.width > 0 && p.height > 0).then(|| {
                    let (l, t) = (p.left as f32, -(p.top as f32));
                    [l, t, l + p.width as f32, t + p.height as f32]
                })
            }),
        };
        self.inks.insert(key, ink);
        ink
    }

    /// X offset (logical px) of the caret sitting before byte `index`: the
    /// leading edge (left in LTR, right in RTL) of the first cluster at or
    /// after it. A ligature is one cluster, so a caret inside it goes to
    /// its end.
    pub(crate) fn caret_x(l: &Layout, index: usize) -> f32 {
        let at = l
            .glyphs
            .iter()
            .filter(|g| g.cluster as usize >= index)
            .min_by_key(|g| g.cluster);
        match at {
            Some(g) if g.rtl => g.pen + g.adv,
            Some(g) => g.pen,
            None if l
                .glyphs
                .iter()
                .min_by_key(|g| g.cluster)
                .is_some_and(|g| g.rtl) =>
            {
                0.0
            }
            None => l.width,
        }
    }

    /// Byte index of the caret position nearest to `x` (logical px from the
    /// start of the string `s` laid out as `l`).
    pub(crate) fn caret_index(l: &Layout, s: &str, x: f32) -> usize {
        let next = |c: u32| {
            l.glyphs
                .iter()
                .map(|g| g.cluster)
                .filter(|&k| k > c)
                .min()
                .map_or(s.len(), |k| k as usize)
        };
        for g in &l.glyphs {
            if x < g.pen + g.adv {
                let after = x >= g.pen + g.adv * 0.5;
                return if after != g.rtl {
                    next(g.cluster)
                } else {
                    g.cluster as usize
                };
            }
        }
        match l.glyphs.last() {
            Some(g) if g.rtl => g.cluster as usize,
            _ => s.len(),
        }
    }

    /// Lay out `label` as it draws, in `face` (the label's font, else the
    /// app's).
    pub fn label(&mut self, label: &Label, face: Weight) -> TextLayout {
        let face = label.font.map_or(face, FontId::weight);
        let spacing = Spacing {
            tracking: label.tracking,
            stretch: label.stretch.max(0.01),
        };
        let text = label.text.as_str();
        let mut size = label.size;
        let wrap = label.wrap.or(label.fit.map(|f| f[0]));
        let mut lines = self.wrap(text, face, size, spacing, wrap);
        let ruby = if label.ruby.is_empty() { 0.0 } else { 0.5 };
        if let Some([fw, fh]) = label.fit {
            // Shrink a step at a time until it fits; ten percent steps reach
            // a quarter size in about a dozen layouts.
            while size > 4.0 {
                let m = self.metrics(face, size);
                let line_h = m.line_height * label.spacing + size * ruby;
                let widest = lines
                    .iter()
                    .map(|r| self.shape(&text[r.clone()], face, size, spacing).width)
                    .fold(0.0, f32::max);
                if widest <= fw && line_h * lines.len() as f32 <= fh {
                    break;
                }
                size *= 0.9;
                lines = self.wrap(text, face, size, spacing, wrap);
            }
        }
        let metrics = self.metrics(face, size);
        let ruby_h = size * ruby;
        let line_h = metrics.line_height * label.spacing + ruby_h;
        let mut out = TextLayout {
            size,
            metrics,
            ..TextLayout::default()
        };
        let (mut left, mut right) = (f32::MAX, f32::MIN);
        let mut ink = [f32::MAX, f32::MAX, f32::MIN, f32::MIN];
        for (i, r) in lines.into_iter().enumerate() {
            let shaped = self.shape(&text[r.clone()], face, size, spacing);
            let x = match label.align {
                Align::Left => label.x,
                Align::Center => label.x - shaped.width / 2.0,
                Align::Right => label.x - shaped.width,
            };
            let top = label.y + i as f32 * line_h;
            let baseline = top + ruby_h + metrics.ascent;
            for g in &shaped.glyphs {
                if let Some([l, t, rt, b]) = self.ink(g.font, g.gid, size) {
                    let gx = x + g.x;
                    let gy = baseline + g.y;
                    ink[0] = ink[0].min(gx + l * spacing.stretch);
                    ink[1] = ink[1].min(gy + t);
                    ink[2] = ink[2].max(gx + rt * spacing.stretch);
                    ink[3] = ink[3].max(gy + b);
                }
            }
            let line = &text[r.clone()];
            let carets = line
                .char_indices()
                .map(|(b, _)| b)
                .chain(std::iter::once(line.len()))
                .map(|b| (r.start + b, Self::caret_x(&shaped, b)))
                .collect();
            left = left.min(x);
            right = right.max(x + shaped.width);
            out.lines.push(TextLine {
                start: r.start,
                end: r.end,
                x,
                top,
                baseline,
                width: shaped.width,
                carets,
            });
        }
        let height = line_h * out.lines.len() as f32;
        out.bounds = [left, label.y, (right - left).max(0.0), height];
        if ink[0] <= ink[2] {
            out.ink = [ink[0], ink[1], ink[2] - ink[0], ink[3] - ink[1]];
        } else {
            out.ink = [left, label.y, 0.0, 0.0];
        }
        out
    }

    /// Byte ranges of `text`'s lines, wrapped at `wrap`. Lines break at
    /// newlines, after spaces, and between CJK characters, which have no
    /// spaces to break at.
    fn wrap(
        &mut self,
        text: &str,
        face: Weight,
        size: f32,
        spacing: Spacing,
        wrap: Option<f32>,
    ) -> Vec<Range<usize>> {
        let mut lines = Vec::new();
        let mut start = 0;
        for para in text.split_inclusive('\n') {
            let end_para = start + para.len();
            let body_end = end_para - para.ends_with('\n') as usize;
            let Some(max) = wrap else {
                lines.push(start..body_end);
                start = end_para;
                continue;
            };
            let mut line = start;
            // The last place the line could break, and where the next begins.
            let mut fit_end = line;
            for (i, ch) in text[start..body_end].char_indices() {
                let at = start + i;
                let next = at + ch.len_utf8();
                let cjk = is_cjk(ch);
                let breakable_after = ch == ' ' || cjk;
                let breakable_before = cjk && at > line;
                if breakable_before {
                    fit_end = at;
                }
                let width = self
                    .shape(text[line..next].trim_end(), face, size, spacing)
                    .width;
                if width > max && fit_end > line {
                    lines.push(line..text[line..fit_end].trim_end().len() + line);
                    line = fit_end;
                    while text[line..].starts_with(' ') {
                        line += 1;
                    }
                }
                if breakable_after {
                    fit_end = next;
                }
            }
            lines.push(line..body_end);
            start = end_para;
        }
        if lines.is_empty() {
            lines.push(0..0);
        }
        lines
    }
}

/// Scripts written without spaces between words, which break anywhere.
fn is_cjk(c: char) -> bool {
    matches!(c as u32,
        0x3000..=0x30FF | 0x3400..=0x4DBF | 0x4E00..=0x9FFF | 0xF900..=0xFAFF
        | 0xFF00..=0xFFEF | 0xAC00..=0xD7AF | 0x20000..=0x2FFFF)
}

/// Quantize a logical font size to quarter-pixels for cache keys. Sizes are
/// transcribed integer constants, so collisions are theoretical; the
/// quantization just keeps float noise from splitting one size into two
/// cache entries.
pub(crate) fn size_key(size: f32) -> u16 {
    (size * 4.0).round().clamp(0.0, u16::MAX as f32) as u16
}

#[cfg(test)]
mod tests {
    use super::*;

    fn label(text: &str) -> Label {
        Label::new(text, 10.0, 20.0, 20.0, 0xFFFFFF)
    }

    /// A glyph's coverage: its total, and its centre's x in its bitmap's
    /// pixels from the pen.
    fn ink_centre(img: &swash::scale::image::Image) -> (f32, f32) {
        let w = img.placement.width as usize;
        let (mut sum, mut moment) = (0.0, 0.0);
        for (i, &a) in img.data.iter().enumerate() {
            let x = (i % w) as f32 + 0.5 + img.placement.left as f32;
            sum += a as f32;
            moment += a as f32 * x;
        }
        (sum, moment / sum)
    }

    #[test]
    fn a_shifted_glyph_moves_its_ink_not_its_amount() {
        let mut s = Shaper::new();
        let gid = s.shape("o", Weight::Regular, 14.0, Spacing::PLAIN).glyphs[0].gid;
        let slot = s.shape("o", Weight::Regular, 14.0, Spacing::PLAIN).glyphs[0].font;
        let plain = s.render_glyph(slot, gid, 14.0, 0.0).unwrap();
        let half = s.render_glyph(slot, gid, 14.0, 0.5).unwrap();
        let (sum0, x0) = ink_centre(&plain);
        let (sum1, x1) = ink_centre(&half);
        assert!((x1 - x0 - 0.5).abs() < 0.05, "moved {}", x1 - x0);
        assert!((sum1 / sum0 - 1.0).abs() < 0.02, "{sum0} {sum1}");
    }

    #[test]
    fn tracking_and_stretch_widen_lines() {
        let mut s = Shaper::new();
        let plain = s.label(&label("Hello"), Weight::Regular).bounds[2];
        let mut l = label("Hello");
        l.tracking = 0.1;
        // Four gaps of a tenth of the size.
        let tracked = s.label(&l, Weight::Regular).bounds[2];
        assert!((tracked - plain - 8.0).abs() < 0.01, "{plain} {tracked}");
        l.tracking = 0.0;
        l.stretch = 1.5;
        let wide = s.label(&l, Weight::Regular).bounds[2];
        assert!((wide - plain * 1.5).abs() < 0.01, "{plain} {wide}");
    }

    #[test]
    fn lines_wrap_align_and_stack() {
        let mut s = Shaper::new();
        let mut l = label("one two three");
        l.wrap = Some(s.label(&label("one two"), Weight::Regular).bounds[2] + 1.0);
        l.align = Align::Right;
        let t = s.label(&l, Weight::Regular);
        assert_eq!(t.lines.len(), 2);
        assert_eq!((t.lines[0].start, t.lines[0].end), (0, 7));
        assert_eq!(t.lines[1].start, 8);
        // Right aligned: each line ends at the label's x.
        for line in &t.lines {
            assert!((line.x + line.width - 10.0).abs() < 0.01);
        }
        let step = t.lines[1].top - t.lines[0].top;
        assert!((step - t.metrics.line_height).abs() < 0.01);
        assert!((t.bounds[3] - step * 2.0).abs() < 0.01);
    }

    #[test]
    fn carets_rects_and_hits_agree() {
        let mut s = Shaper::new();
        let t = s.label(&label("ab cd"), Weight::Regular);
        let [x0, top, h] = t.caret(3);
        let [x1, ..] = t.caret(5);
        let rects = t.rects(3, 5);
        assert_eq!(rects.len(), 1);
        assert_eq!(rects[0], [x0, top, x1 - x0, h]);
        assert_eq!(t.index_at(x0 + 0.1, top + 1.0), 3);
        assert_eq!(t.index_at(1000.0, 0.0), 5);
        assert_eq!(t.caret(0)[0], 10.0);
        // A range across a wrap gives a box on each line.
        let mut l = label("ab cd");
        l.wrap = Some(1.0);
        let t = s.label(&l, Weight::Regular);
        assert_eq!(t.rects(0, 5).len(), 2);
    }

    #[test]
    fn ink_sits_inside_the_line() {
        let mut s = Shaper::new();
        let t = s.label(&label("H"), Weight::Regular);
        let [_, y, _, h] = t.ink;
        let baseline = t.lines[0].baseline;
        // An H's ink runs from its cap height down to the baseline.
        assert!((y + h - baseline).abs() < 0.5, "{y} {h} {baseline}");
        assert!((baseline - y - t.metrics.cap_height).abs() < 0.5);
        assert!(y > t.bounds[1]);
        assert_eq!(s.label(&label(""), Weight::Regular).ink[2], 0.0);
    }

    #[test]
    fn fit_shrinks_until_it_fits() {
        let mut s = Shaper::new();
        let mut l = label("a long line of text");
        l.fit = Some([60.0, 30.0]);
        let t = s.label(&l, Weight::Regular);
        assert!(t.size < 20.0);
        assert!(t.bounds[2] <= 60.0 && t.bounds[3] <= 30.0);
    }
}
