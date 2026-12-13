//! Single-pipeline 2D batch renderer. CPU-built quads, SDF rounded rects in
//! the fragment shader, premultiplied blending. The draw API takes logical
//! pixels and multiplies by the output scale when emitting vertices.

use ash::vk;

use crate::geom::{Point, Rect};
use crate::gpu::pipeline::{self, Blend, PipelineBuilder, VertexLayout};
use crate::gpu::upload::{self, Buffer, PendingUpload, Texture};
use crate::FRAMES_IN_FLIGHT;

static UI_VERT: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/ui.vert.spv"));
static UI_FRAG: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/ui.frag.spv"));
static BLUR_FRAG: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/blur.frag.spv"));

/// Floats of material parameters per draw: seven vec4s, which with the
/// viewport fill the 128 bytes of push constants every Vulkan device has.
pub const PARAMS: usize = crate::app::MATERIAL_PARAMS;
/// Push constants: viewport, padding, then the material's parameters.
const PUSH_SIZE: usize = 16 + PARAMS * 4;

/// The built-in Gaussian blur material: `params[0]` is the radius in the
/// source's pixels.
pub const MATERIAL_BLUR: u32 = 1;

pub const MODE_SOLID: u32 = 0;
pub const MODE_RRECT_FILL: u32 = 1;
pub const MODE_RRECT_BORDER: u32 = 2;
pub const MODE_GLYPH: u32 = 3;
pub const MODE_IMAGE: u32 = 4;
/// A full-screen texture sampled through a rounded-rect mask (via gl_FragCoord),
/// for a rounded frosted backdrop with no inset gap.
pub const MODE_IMAGE_RRECT: u32 = 5;
/// An RGBA icon (premultiplied) multiplied by the vertex tint: a whitened
/// monochrome icon takes the tint's colour; a colour icon (drawn white) keeps
/// its own colours.
pub const MODE_ICON: u32 = 6;
/// A box blurred by a Gaussian: a drop shadow or a glow.
pub const MODE_RRECT_SHADOW: u32 = 7;
/// An arc of a ring with round ends: `extra` is the sine and cosine of half
/// its sweep, its radius and half its width (physical px), `uv` the
/// fragment about its centre with +y through the middle of the sweep.
pub const MODE_ARC: u32 = 8;
/// Where a mode's high bits start: the corners an SDF rect leaves square,
/// one bit each from the top left, clockwise.
pub const SQUARE_SHIFT: u32 = 8;

/// Descriptor sets per pool. Pools are added as needed, so this is a
/// growth granularity rather than a cap.
const POOL_SETS: u32 = 64;

/// Anti-aliasing margin added around SDF quads, in physical pixels.
const AA_MARGIN: f32 = 1.0;

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Rgba(pub [u8; 4]);

impl Rgba {
    pub const WHITE: Rgba = Rgba([255, 255, 255, 255]);

    pub fn new(r: f32, g: f32, b: f32, a: f32) -> Rgba {
        Rgba([
            (r.clamp(0.0, 1.0) * 255.0).round() as u8,
            (g.clamp(0.0, 1.0) * 255.0).round() as u8,
            (b.clamp(0.0, 1.0) * 255.0).round() as u8,
            (a.clamp(0.0, 1.0) * 255.0).round() as u8,
        ])
    }
}

#[repr(C)]
#[derive(Clone, Copy, bytemuck::Pod, bytemuck::Zeroable)]
pub struct Vertex {
    pub pos: [f32; 2],
    pub uv: [f32; 2],
    pub color: [u8; 4],
    pub mode: u32,
    pub extra: [f32; 4],
    /// A vertical fade, physical px: alpha rises from 0 at `mask[0]` to 1 at
    /// `mask[1]`, and falls from 1 at `mask[2]` to 0 at `mask[3]`. See
    /// [`DrawList::set_fade`].
    pub mask: [f32; 4],
}

/// The mode bits that leave square the corners `rounded` doesn't name.
fn square_bits(rounded: u8) -> u32 {
    (!rounded as u32 & 0xF) << SQUARE_SHIFT
}

/// No fade: every row fully shown.
const NO_MASK: [f32; 4] = [-1.0e6, -1.0e6, 1.0e6, 1.0e6];

/// `a` toward `b` by `t` (0..1), channel by channel.
pub fn mix(a: Rgba, b: Rgba, t: f32) -> Rgba {
    let t = t.clamp(0.0, 1.0);
    Rgba(std::array::from_fn(|i| {
        (a.0[i] as f32 + (b.0[i] as f32 - a.0[i] as f32) * t).round() as u8
    }))
}

pub use crate::app::{BlendMode, Filter};

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum TexSlot {
    Atlas,
    /// A registered per-node texture (image preview), addressed by an opaque
    /// id that indexes `TexSets::previews`. Keeps vk handles out of ui/model.
    Tex(u32),
    /// Offscreen canvas texture, composited by the overlay pass.
    Scene,
    /// Blurred toolbar band.
    Blur,
    /// RGBA icon atlas (SVG-rasterized).
    Icons,
}

/// Descriptor sets for each slot a draw list may reference. Missing optional
/// slots (and out-of-range preview ids) fall back to the atlas — harmless:
/// nothing meaningful samples them.
#[derive(Clone, Copy)]
pub struct TexSets<'a> {
    pub atlas: vk::DescriptorSet,
    pub previews: &'a [vk::DescriptorSet],
    pub scene: Option<vk::DescriptorSet>,
    pub blur: Option<vk::DescriptorSet>,
    pub icons: Option<vk::DescriptorSet>,
}

impl TexSets<'_> {
    fn get(&self, slot: TexSlot) -> vk::DescriptorSet {
        match slot {
            TexSlot::Atlas => self.atlas,
            TexSlot::Tex(i) => self
                .previews
                .get(i as usize)
                .copied()
                .filter(|s| *s != vk::DescriptorSet::null())
                .unwrap_or(self.atlas),
            TexSlot::Scene => self.scene.unwrap_or(self.atlas),
            TexSlot::Blur => self.blur.unwrap_or(self.atlas),
            TexSlot::Icons => self.icons.unwrap_or(self.atlas),
        }
    }
}

struct Range {
    first: u32,
    count: u32,
    tex: TexSlot,
    style: Style,
    /// The scissor, physical px: x, y, width, height. `None` draws anywhere.
    clip: Option<[u32; 4]>,
}

/// How a range of draws is shaded and blended, beyond its texture.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Style {
    pub blend: BlendMode,
    /// 0 for the built-in shading, else a [`Renderer2d::register_material`]
    /// id.
    pub material: u32,
    /// Index into the list's parameter blocks; 0 is all zeros.
    params: u32,
    /// The material's second texture, at set 1.
    pub tex2: Option<TexSlot>,
}

/// One frame's worth of geometry, built immediate-mode by ui code.
pub struct DrawList {
    verts: Vec<Vertex>,
    ranges: Vec<Range>,
    /// Material parameter blocks, by [`Style`]'s index.
    params: Vec<[f32; PARAMS]>,
    /// logical -> physical pixel scale
    pub scale: f32,
    /// Global opacity multiplied into every vertex, for whole-surface fades
    /// (the C launcher's `kgfx_set_opacity` fade-in). 1.0 = opaque. Applies
    /// to everything pushed *after* it is set — set it before drawing.
    pub opacity: f32,
    /// The fade applied to everything pushed while it is set (physical px).
    mask: [f32; 4],
    /// The scissor for what is pushed from now on.
    clip: Option<[u32; 4]>,
}

impl DrawList {
    pub fn new(scale: f32) -> DrawList {
        DrawList {
            verts: Vec::with_capacity(4096),
            ranges: vec![Range {
                first: 0,
                count: 0,
                tex: TexSlot::Atlas,
                style: Style::default(),
                clip: None,
            }],
            params: vec![[0.0; PARAMS]],
            scale,
            opacity: 1.0,
            mask: NO_MASK,
            clip: None,
        }
    }

    /// Cut what is pushed from now on to `r` (logical px), or stop cutting
    /// with `None`. Unlike [`set_fade`](Self::set_fade) it cuts every side,
    /// and costs a scissor change on the GPU rather than per-vertex data.
    pub fn set_clip(&mut self, r: Option<Rect>) {
        let s = self.scale;
        let clip = r.map(|r| {
            let x0 = (r.min.x * s).round().max(0.0);
            let y0 = (r.min.y * s).round().max(0.0);
            let x1 = (r.max.x * s).round().max(x0);
            let y1 = (r.max.y * s).round().max(y0);
            [x0 as u32, y0 as u32, (x1 - x0) as u32, (y1 - y0) as u32]
        });
        if clip == self.clip {
            return;
        }
        self.clip = clip;
        let cur = self.ranges.last_mut().unwrap();
        if cur.count == 0 {
            cur.clip = clip;
        } else {
            let (first, tex, style) = (cur.first + cur.count, cur.tex, cur.style);
            self.ranges.push(Range {
                first,
                count: 0,
                tex,
                style,
                clip,
            });
        }
    }

    /// Fade what is pushed from now on by its height on screen, per pixel:
    /// `top` = (y where it is gone, y where it is whole), `bottom` = (y where
    /// it starts going, y where it is gone), in logical px. Equal ys cut hard,
    /// so this doubles as a vertical clip. A scrolled list gets soft edges
    /// without anything opaque drawn over it, which a translucent window has
    /// no colour for. `None` for either edge leaves that side alone.
    pub fn set_fade(&mut self, top: Option<(f32, f32)>, bottom: Option<(f32, f32)>) {
        let s = self.scale;
        let (t0, t1) = top.map_or((NO_MASK[0], NO_MASK[1]), |(a, b)| (a * s, b * s));
        let (b0, b1) = bottom.map_or((NO_MASK[2], NO_MASK[3]), |(a, b)| (a * s, b * s));
        self.mask = [t0, t1, b0, b1];
    }

    /// Stop fading: what is pushed from now on is drawn whole.
    pub fn clear_fade(&mut self) {
        self.mask = NO_MASK;
    }

    /// A colour with the global opacity folded into its alpha. The shader
    /// premultiplies by alpha in every mode (MODE_IMAGE* scale all four
    /// channels by it), so scaling alpha alone fades each element correctly.
    fn shade(&self, c: Rgba) -> [u8; 4] {
        if self.opacity >= 1.0 {
            return c.0;
        }
        let a = (c.0[3] as f32 * self.opacity.clamp(0.0, 1.0)).round() as u8;
        [c.0[0], c.0[1], c.0[2], a]
    }

    fn require_tex(&mut self, tex: TexSlot) {
        let cur = self.ranges.last_mut().unwrap();
        if cur.tex != tex {
            if cur.count == 0 {
                cur.tex = tex;
            } else {
                let (first, style, clip) = (cur.first + cur.count, cur.style, cur.clip);
                self.ranges.push(Range {
                    first,
                    count: 0,
                    tex,
                    style,
                    clip,
                });
            }
        }
    }

    /// Shade and blend what is pushed from now on this way: a blend mode,
    /// and a material with its parameters and second texture. Starts a new
    /// range, so it costs a pipeline or push-constant change on the GPU.
    pub fn set_style(
        &mut self,
        blend: BlendMode,
        material: u32,
        params: Option<[f32; PARAMS]>,
        tex2: Option<TexSlot>,
    ) {
        let params = match params {
            Some(p) if p != [0.0; PARAMS] => {
                self.params.push(p);
                (self.params.len() - 1) as u32
            }
            _ => 0,
        };
        let style = Style {
            blend,
            material,
            params,
            tex2,
        };
        let cur = self.ranges.last_mut().unwrap();
        if cur.style == style {
            return;
        }
        if cur.count == 0 {
            cur.style = style;
        } else {
            let (first, tex, clip) = (cur.first + cur.count, cur.tex, cur.clip);
            self.ranges.push(Range {
                first,
                count: 0,
                tex,
                style,
                clip,
            });
        }
    }

    /// Back to plain drawing: normal blending, no material.
    pub fn reset_style(&mut self) {
        self.set_style(BlendMode::Normal, 0, None, None);
    }

    fn push_quad(
        &mut self,
        corners: [[f32; 2]; 4],
        uvs: [[f32; 2]; 4],
        color: Rgba,
        mode: u32,
        extra: [f32; 4],
    ) {
        self.push_quad_colors(corners, uvs, [color; 4], mode, extra);
    }

    /// [`Self::push_quad`] with a colour per corner (TL, TR, BR, BL), which
    /// the shader blends across the quad.
    fn push_quad_colors(
        &mut self,
        corners: [[f32; 2]; 4],
        uvs: [[f32; 2]; 4],
        colors: [Rgba; 4],
        mode: u32,
        extra: [f32; 4],
    ) {
        let shaded = colors.map(|c| self.shade(c));
        let mask = self.mask;
        let v = |i: usize| Vertex {
            pos: corners[i],
            uv: uvs[i],
            color: shaded[i],
            mode,
            extra,
            mask,
        };
        // Two CCW triangles: 0-1-2, 0-2-3 (corners ordered TL, TR, BR, BL).
        self.verts
            .extend_from_slice(&[v(0), v(1), v(2), v(0), v(2), v(3)]);
        self.ranges.last_mut().unwrap().count += 6;
    }

    /// Axis-aligned SDF quad centered on `center` (physical px), half size
    /// `half` (physical px), inflated by `inflate` for AA/border coverage.
    fn sdf_quad(
        &mut self,
        center: [f32; 2],
        half: [f32; 2],
        inflate: f32,
        color: Rgba,
        mode: u32,
        extra: [f32; 4],
    ) {
        let hx = half[0] + inflate;
        let hy = half[1] + inflate;
        let corners = [
            [center[0] - hx, center[1] - hy],
            [center[0] + hx, center[1] - hy],
            [center[0] + hx, center[1] + hy],
            [center[0] - hx, center[1] + hy],
        ];
        let uvs = [[-hx, -hy], [hx, -hy], [hx, hy], [-hx, hy]];
        self.push_quad(corners, uvs, color, mode, extra);
    }

    /// Filled rounded rect. `r` in logical px, `radius` in logical px.
    pub fn rect(&mut self, r: Rect, color: Rgba, radius: f32) {
        let s = self.scale;
        let half = [r.width() * 0.5 * s, r.height() * 0.5 * s];
        let center = [r.center().x * s, r.center().y * s];
        self.sdf_quad(
            center,
            half,
            AA_MARGIN,
            color,
            MODE_RRECT_FILL,
            [half[0], half[1], radius * s, 0.0],
        );
    }

    /// Filled rounded rect shaded from `from` to `to` along `dir` (a
    /// direction, need not be unit): `from` at the corner furthest back
    /// along it, `to` at the furthest forward, as a CSS linear gradient.
    pub fn rect_gradient(&mut self, r: Rect, from: Rgba, to: Rgba, dir: Point, radius: f32) {
        let s = self.scale;
        let half = [r.width() * 0.5 * s, r.height() * 0.5 * s];
        let center = [r.center().x * s, r.center().y * s];
        let (hx, hy) = (half[0] + AA_MARGIN, half[1] + AA_MARGIN);
        let uvs = [[-hx, -hy], [hx, -hy], [hx, hy], [-hx, hy]];
        let len = (dir.x * dir.x + dir.y * dir.y).sqrt().max(1e-6);
        let (dx, dy) = (dir.x / len, dir.y / len);
        let reach = (hx * dx).abs() + (hy * dy).abs();
        let colors = uvs.map(|[u, v]| {
            let t = if reach > 0.0 {
                ((u * dx + v * dy) / reach) * 0.5 + 0.5
            } else {
                0.0
            };
            mix(from, to, t)
        });
        let corners = uvs.map(|[u, v]| [center[0] + u, center[1] + v]);
        self.push_quad_colors(
            corners,
            uvs,
            colors,
            MODE_RRECT_FILL,
            [half[0], half[1], radius * s, 0.0],
        );
    }

    /// Filled rounded rect shaded from `top` to `bottom`, with only the
    /// corners in `rounded` round: one bit each from the top left,
    /// clockwise. For boxes joined edge to edge, as in a row of buttons.
    pub fn rect_corners(&mut self, r: Rect, top: Rgba, bottom: Rgba, radius: f32, rounded: u8) {
        let s = self.scale;
        let half = [r.width() * 0.5 * s, r.height() * 0.5 * s];
        let center = [r.center().x * s, r.center().y * s];
        let (hx, hy) = (half[0] + AA_MARGIN, half[1] + AA_MARGIN);
        let uvs = [[-hx, -hy], [hx, -hy], [hx, hy], [-hx, hy]];
        // The quad overhangs the rect, so its rows sit a little past the
        // ends of the shading.
        let t = |v: f32| ((v / half[1].max(1e-6)) * 0.5 + 0.5).clamp(0.0, 1.0);
        let colors = uvs.map(|[_, v]| mix(top, bottom, t(v)));
        let corners = uvs.map(|[u, v]| [center[0] + u, center[1] + v]);
        self.push_quad_colors(
            corners,
            uvs,
            colors,
            MODE_RRECT_FILL | square_bits(rounded),
            [half[0], half[1], radius * s, 0.0],
        );
    }

    /// The outline of [`Self::rect_corners`]'s shape, `width` wide and
    /// wholly inside it, so a fill and its outline share an edge.
    pub fn rect_stroke_corners(
        &mut self,
        r: Rect,
        color: Rgba,
        radius: f32,
        width: f32,
        rounded: u8,
    ) {
        let s = self.scale;
        let w_phys = (width * s).max(1.0);
        let inset = w_phys * 0.5;
        let half = [
            (r.width() * 0.5 * s - inset).max(0.0),
            (r.height() * 0.5 * s - inset).max(0.0),
        ];
        let center = [r.center().x * s, r.center().y * s];
        self.sdf_quad(
            center,
            half,
            inset + AA_MARGIN,
            color,
            MODE_RRECT_BORDER | square_bits(rounded),
            [half[0], half[1], (radius * s - inset).max(0.0), w_phys],
        );
    }

    /// The shadow `r` casts: the rounded rect moved by `offset` and grown by
    /// `spread`, blurred by `blur` (as CSS's: twice the Gaussian's sigma),
    /// all logical px. A `knockout` shadow is not drawn inside its own shape
    /// (moved and grown as it is) — for a glow round something see-through,
    /// which would otherwise show it through; with no offset or spread
    /// that shape is `r`'s.
    #[allow(clippy::too_many_arguments)]
    pub fn shadow(
        &mut self,
        r: Rect,
        color: Rgba,
        radius: f32,
        blur: f32,
        offset: Point,
        spread: f32,
        knockout: bool,
    ) {
        let s = self.scale;
        let half = [
            (r.width() * 0.5 + spread).max(0.0) * s,
            (r.height() * 0.5 + spread).max(0.0) * s,
        ];
        let center = [(r.center().x + offset.x) * s, (r.center().y + offset.y) * s];
        let sigma = (blur * 0.5 * s).max(0.5);
        let radius = ((radius + spread).max(0.0) * s).max(1e-3);
        self.sdf_quad(
            center,
            half,
            sigma * 3.0 + AA_MARGIN,
            color,
            MODE_RRECT_SHADOW,
            [
                half[0],
                half[1],
                if knockout { -radius } else { radius },
                sigma,
            ],
        );
    }

    /// Stroked rounded rect; the stroke straddles the rect edge like a cairo
    /// stroke does.
    pub fn rect_stroke(&mut self, r: Rect, color: Rgba, radius: f32, width: f32) {
        let s = self.scale;
        let half = [r.width() * 0.5 * s, r.height() * 0.5 * s];
        let center = [r.center().x * s, r.center().y * s];
        let w_phys = (width * s).max(1.0);
        self.sdf_quad(
            center,
            half,
            w_phys * 0.5 + AA_MARGIN,
            color,
            MODE_RRECT_BORDER,
            [half[0], half[1], radius * s, w_phys],
        );
    }

    /// An arc of a circle round `c` of `radius`, `width` wide with round
    /// ends, from angle `from` to `to` (radians, clockwise on screen from
    /// +x; a whole turn or more is a ring). One shape: no seams, and a
    /// see-through colour is even all along it.
    pub fn arc(&mut self, c: Point, radius: f32, from: f32, to: f32, width: f32, color: Rgba) {
        let s = self.scale;
        let (ra, rb) = (radius * s, (width * s).max(1.0) * 0.5);
        let half = ((to - from) * 0.5).abs().min(std::f32::consts::PI);
        let mid = (from + to) * 0.5;
        // The quad's frame: +y out through the middle of the sweep.
        let (uy, ux) = ([mid.cos(), mid.sin()], [-mid.sin(), mid.cos()]);
        let h = ra + rb + AA_MARGIN;
        let (cx, cy) = (c.x * s, c.y * s);
        let at = |lx: f32, ly: f32| [cx + ux[0] * lx + uy[0] * ly, cy + ux[1] * lx + uy[1] * ly];
        let local = [[-h, -h], [h, -h], [h, h], [-h, h]];
        let corners = local.map(|[x, y]| at(x, y));
        self.push_quad(
            corners,
            local,
            color,
            MODE_ARC,
            [half.sin(), half.cos(), ra, rb],
        );
    }

    /// Line segment as a rotated SDF quad.
    pub fn line(&mut self, a: Point, b: Point, width: f32, color: Rgba) {
        let s = self.scale;
        let ax = a.x * s;
        let ay = a.y * s;
        let bx = b.x * s;
        let by = b.y * s;
        let dx = bx - ax;
        let dy = by - ay;
        let len = (dx * dx + dy * dy).sqrt();
        if len < 0.001 {
            return;
        }
        let (ux, uy) = (dx / len, dy / len); // unit along the line
        let (nx, ny) = (-uy, ux); // unit normal
        let cx = (ax + bx) * 0.5;
        let cy = (ay + by) * 0.5;
        let hw = len * 0.5;
        let hh = (width * s).max(1.0) * 0.5;
        let (ihw, ihh) = (hw + AA_MARGIN, hh + AA_MARGIN);
        let corners = [
            [cx - ux * ihw - nx * ihh, cy - uy * ihw - ny * ihh],
            [cx + ux * ihw - nx * ihh, cy + uy * ihw - ny * ihh],
            [cx + ux * ihw + nx * ihh, cy + uy * ihw + ny * ihh],
            [cx - ux * ihw + nx * ihh, cy - uy * ihw + ny * ihh],
        ];
        let uvs = [[-ihw, -ihh], [ihw, -ihh], [ihw, ihh], [-ihw, ihh]];
        self.push_quad(corners, uvs, color, MODE_RRECT_FILL, [hw, hh, 0.0, 0.0]);
    }

    /// Full-bleed solid rect (no AA) — for bars/background fills on pixel
    /// boundaries.
    pub fn solid(&mut self, r: Rect, color: Rgba) {
        let s = self.scale;
        let (x0, y0) = (r.min.x * s, r.min.y * s);
        let (x1, y1) = (r.max.x * s, r.max.y * s);
        self.push_quad(
            [[x0, y0], [x1, y0], [x1, y1], [x0, y1]],
            [[0.0; 2]; 4],
            color,
            MODE_SOLID,
            [0.0; 4],
        );
    }

    /// One solid triangle with per-vertex colour, in logical px.
    ///
    /// The primitive tessellated paths emit through ([`crate::vg`]). Per-vertex
    /// alpha is what makes the anti-aliasing fringe work: the outer ring of a
    /// filled path is emitted at alpha 0, and `MODE_SOLID` already interpolates
    /// the straight-alpha vertex colour before premultiplying per fragment, so
    /// no shader change is needed.
    pub fn tri(&mut self, a: Point, b: Point, c: Point, colors: [Rgba; 3]) {
        let s = self.scale;
        self.require_tex(TexSlot::Atlas);
        let mask = self.mask;
        let v = |p: Point, col: [u8; 4]| Vertex {
            pos: [p.x * s, p.y * s],
            uv: [0.0, 0.0],
            color: col,
            mode: MODE_SOLID,
            extra: [0.0; 4],
            mask,
        };
        let shaded = [
            self.shade(colors[0]),
            self.shade(colors[1]),
            self.shade(colors[2]),
        ];
        self.verts
            .extend_from_slice(&[v(a, shaded[0]), v(b, shaded[1]), v(c, shaded[2])]);
        self.ranges.last_mut().unwrap().count += 3;
    }

    /// Icon quad sampling the RGBA icon atlas, tinted by `color` (see
    /// MODE_ICON). Same geometry/rotation as `glyph_quad`.
    pub fn icon_quad(&mut self, r: Rect, uv: [f32; 4], color: Rgba, rotation: f32) {
        self.require_tex(TexSlot::Icons);
        let s = self.scale;
        let c = r.center();
        let (cx, cy) = (c.x * s, c.y * s);
        let hw = r.width() * 0.5 * s;
        let hh = r.height() * 0.5 * s;
        let (sin, cos) = rotation.sin_cos();
        let rot = |x: f32, y: f32| [cx + x * cos - y * sin, cy + x * sin + y * cos];
        let corners = [rot(-hw, -hh), rot(hw, -hh), rot(hw, hh), rot(-hw, hh)];
        let uvs = [
            [uv[0], uv[1]],
            [uv[2], uv[1]],
            [uv[2], uv[3]],
            [uv[0], uv[3]],
        ];
        self.push_quad(corners, uvs, color, MODE_ICON, [0.0; 4]);
    }

    /// Icon-atlas quad in physical pixel coordinates, for colour (emoji)
    /// glyphs drawn by the text system alongside its `glyph_quad_phys` calls.
    /// White tint keeps the premultiplied texel's own colours; the alpha
    /// carries the text colour's (and the global fade's).
    pub fn icon_quad_phys(&mut self, r: [f32; 4], uv: [f32; 4], color: Rgba) {
        self.require_tex(TexSlot::Icons);
        let corners = [[r[0], r[1]], [r[2], r[1]], [r[2], r[3]], [r[0], r[3]]];
        let uvs = [
            [uv[0], uv[1]],
            [uv[2], uv[1]],
            [uv[2], uv[3]],
            [uv[0], uv[3]],
        ];
        self.push_quad(corners, uvs, color, MODE_ICON, [0.0; 4]);
    }

    /// Glyph quad in physical pixel coordinates (text rendering rounds
    /// per-glyph positions to physical pixels itself).
    pub fn glyph_quad_phys(&mut self, r: [f32; 4], uv: [f32; 4], color: Rgba) {
        self.require_tex(TexSlot::Atlas);
        let corners = [[r[0], r[1]], [r[2], r[1]], [r[2], r[3]], [r[0], r[3]]];
        let uvs = [
            [uv[0], uv[1]],
            [uv[2], uv[1]],
            [uv[2], uv[3]],
            [uv[0], uv[3]],
        ];
        self.push_quad(corners, uvs, color, MODE_GLYPH, [0.0; 4]);
    }

    /// Textured RGBA quad (the preview image).
    /// Textured quad sampling a registered per-node texture (image preview).
    pub fn image_tex(&mut self, r: Rect, tex: u32) {
        self.image_slot(r, TexSlot::Tex(tex));
    }

    /// Full-uv textured quad sampling an arbitrary slot (scene composite,
    /// blurred band).
    pub fn image_slot(&mut self, r: Rect, slot: TexSlot) {
        self.image_slot_uv(r, slot, [0.0, 0.0, 1.0, 1.0]);
    }

    /// A `slot` texture modulated by `color`.
    ///
    /// [`image_slot`](Self::image_slot) emits the texel unchanged, so it cannot
    /// fade. This takes the MODE_ICON path instead — a premultiplied texel
    /// times a straight tint — so a white tint at alpha `a` fades the image to
    /// `a`, and a coloured one recolours a whitened glyph. Same geometry as
    /// `image_slot`, just tintable.
    pub fn image_slot_tinted(&mut self, r: Rect, slot: TexSlot, color: Rgba) {
        self.require_tex(slot);
        let s = self.scale;
        let (x0, y0) = (r.min.x * s, r.min.y * s);
        let (x1, y1) = (r.max.x * s, r.max.y * s);
        self.push_quad(
            [[x0, y0], [x1, y0], [x1, y1], [x0, y1]],
            [[0.0, 0.0], [1.0, 0.0], [1.0, 1.0], [0.0, 1.0]],
            color,
            MODE_ICON,
            [0.0; 4],
        );
    }

    /// A full-screen `slot` texture (blur/scene) drawn through a rounded-rect
    /// mask over `r`. The texture UV is derived per-fragment from screen
    /// position, so the frosted backdrop reaches the rounded edge with no inset.
    pub fn image_rrect(&mut self, r: Rect, slot: TexSlot, radius: f32) {
        self.require_tex(slot);
        let s = self.scale;
        let half = [r.width() * 0.5 * s, r.height() * 0.5 * s];
        let center = [r.center().x * s, r.center().y * s];
        self.sdf_quad(
            center,
            half,
            AA_MARGIN,
            Rgba::WHITE,
            MODE_IMAGE_RRECT,
            [half[0], half[1], radius * s, 0.0],
        );
    }

    /// Textured quad sampling `slot` over the UV sub-region `uv` = [u0,v0,u1,v1]
    /// (0..1). Used to sample a region of the full-screen blur behind a panel.
    pub fn image_slot_uv(&mut self, r: Rect, slot: TexSlot, uv: [f32; 4]) {
        self.require_tex(slot);
        let s = self.scale;
        let (x0, y0) = (r.min.x * s, r.min.y * s);
        let (x1, y1) = (r.max.x * s, r.max.y * s);
        self.push_quad(
            [[x0, y0], [x1, y0], [x1, y1], [x0, y1]],
            [
                [uv[0], uv[1]],
                [uv[2], uv[1]],
                [uv[2], uv[3]],
                [uv[0], uv[3]],
            ],
            Rgba::WHITE,
            MODE_IMAGE,
            [0.0; 4],
        );
    }

    /// [`image_slot_uv`](Self::image_slot_uv) with a vertex colour: the
    /// shader scales all four channels by its alpha, so white at alpha `a`
    /// draws the (premultiplied) texture at opacity `a`.
    pub fn image_slot_uv_tinted(&mut self, r: Rect, slot: TexSlot, uv: [f32; 4], color: Rgba) {
        self.require_tex(slot);
        let s = self.scale;
        let (x0, y0) = (r.min.x * s, r.min.y * s);
        let (x1, y1) = (r.max.x * s, r.max.y * s);
        self.push_quad(
            [[x0, y0], [x1, y0], [x1, y1], [x0, y1]],
            [
                [uv[0], uv[1]],
                [uv[2], uv[1]],
                [uv[2], uv[3]],
                [uv[0], uv[3]],
            ],
            color,
            MODE_IMAGE,
            [0.0; 4],
        );
    }

    /// An image with a UV per corner (top-left, top-right, bottom-right,
    /// bottom-left): a rotated or flipped buffer, as a compositor samples a
    /// client's buffer_transform. White at alpha `a` in `color` fades it.
    pub fn image_slot_uv_quad(&mut self, r: Rect, slot: TexSlot, uv: [[f32; 2]; 4], color: Rgba) {
        self.require_tex(slot);
        let s = self.scale;
        let (x0, y0) = (r.min.x * s, r.min.y * s);
        let (x1, y1) = (r.max.x * s, r.max.y * s);
        self.push_quad(
            [[x0, y0], [x1, y0], [x1, y1], [x0, y1]],
            uv,
            color,
            MODE_IMAGE,
            [0.0; 4],
        );
    }

    /// A tinted image on any four corners (TL, TR, BR, BL, logical px), for
    /// sprites turned, scaled or skewed. The tint multiplies the
    /// premultiplied texel, so white draws the image as it is. A material
    /// gets the quad's own position, 0 to 1 from its top-left corner, in
    /// `extra.xy`: atlas UVs don't tell it where on the sprite it is.
    pub fn image_quad(
        &mut self,
        corners: [Point; 4],
        slot: TexSlot,
        uv: [[f32; 2]; 4],
        tint: Rgba,
    ) {
        self.require_tex(slot);
        let s = self.scale;
        let local = [[0.0, 0.0], [1.0, 0.0], [1.0, 1.0], [0.0, 1.0]];
        let shaded = self.shade(tint);
        let mask = self.mask;
        let v = |i: usize| Vertex {
            pos: [corners[i].x * s, corners[i].y * s],
            uv: uv[i],
            color: shaded,
            mode: MODE_ICON,
            extra: [local[i][0], local[i][1], 0.0, 0.0],
            mask,
        };
        self.verts
            .extend_from_slice(&[v(0), v(1), v(2), v(0), v(2), v(3)]);
        self.ranges.last_mut().unwrap().count += 6;
    }

    /// One triangle of an image (logical px), each corner with its own UV
    /// and tint: a mesh drawn a triangle at a time, shaded as
    /// [`image_quad`](Self::image_quad).
    pub fn image_tri(
        &mut self,
        corners: [Point; 3],
        slot: TexSlot,
        uv: [[f32; 2]; 3],
        tints: [Rgba; 3],
    ) {
        self.require_tex(slot);
        let s = self.scale;
        let mask = self.mask;
        let v = |i: usize, color: [u8; 4]| Vertex {
            pos: [corners[i].x * s, corners[i].y * s],
            uv: uv[i],
            color,
            mode: MODE_ICON,
            extra: [0.0; 4],
            mask,
        };
        let shaded = tints.map(|c| self.shade(c));
        self.verts
            .extend_from_slice(&[v(0, shaded[0]), v(1, shaded[1]), v(2, shaded[2])]);
        self.ranges.last_mut().unwrap().count += 3;
    }

    /// Where the list is now, for [`rotate_since`](Self::rotate_since).
    pub fn mark(&self) -> usize {
        self.verts.len()
    }

    /// Turn everything pushed since `mark` by `angle` radians (clockwise on
    /// screen) about `about`, logical px — text up the side of something,
    /// say. Shapes and glyphs keep their own coordinates, so they turn whole.
    pub fn rotate_since(&mut self, mark: usize, about: Point, angle: f32) {
        let (s, c) = angle.sin_cos();
        let (ox, oy) = (about.x * self.scale, about.y * self.scale);
        let from = mark.min(self.verts.len());
        for v in &mut self.verts[from..] {
            let (dx, dy) = (v.pos[0] - ox, v.pos[1] - oy);
            v.pos = [ox + dx * c - dy * s, oy + dx * s + dy * c];
        }
    }

    /// Make everything pushed since `mark` `alpha` (0..1) as opaque as it
    /// was: a whole group fading in or out together, whatever its colours.
    /// Vertex colours are straight alpha (the shader premultiplies), so only
    /// the alpha channel scales.
    pub fn fade_since(&mut self, mark: usize, alpha: f32) {
        let a = alpha.clamp(0.0, 1.0);
        let from = mark.min(self.verts.len());
        for v in &mut self.verts[from..] {
            v.color[3] = (v.color[3] as f32 * a).round() as u8;
        }
    }

    /// The accumulated vertices, for tests and debugging.
    pub fn vertices(&self) -> &[Vertex] {
        &self.verts
    }

    pub fn is_empty(&self) -> bool {
        self.verts.is_empty()
    }

    pub fn byte_size(&self) -> u64 {
        (self.verts.len() * std::mem::size_of::<Vertex>()) as u64
    }
}

struct FrameBuffers {
    vertex: Buffer,
    staging: Buffer,
}

pub struct Renderer2d {
    mem_props: vk::PhysicalDeviceMemoryProperties,
    pub desc_layout: vk::DescriptorSetLayout,
    /// Descriptor pools, grown on demand. A pool has a fixed capacity, so an
    /// app registering many textures (a launcher's icons, a file manager's
    /// previews) exhausts the first one and needs another.
    /// Behind a `RefCell` so `register_texture` keeps its `&self` signature:
    /// callers hold the renderer immutably while recording a frame, and
    /// growing the pool is bookkeeping they should not have to thread a
    /// mutable borrow through.
    desc_pools: std::cell::RefCell<Vec<vk::DescriptorPool>>,
    /// Which pool each live set came from — `vkFreeDescriptorSets` must be
    /// given the pool that allocated it.
    set_pools: std::cell::RefCell<std::collections::HashMap<vk::DescriptorSet, vk::DescriptorPool>>,
    /// [`Filter::Linear`]: every texture registered without a filter.
    pub sampler: vk::Sampler,
    /// [`Filter::Nearest`], for [`Renderer2d::register_texture_with`].
    pub nearest_sampler: vk::Sampler,
    /// Both filters for textures with mip levels. Kept apart from the
    /// plain ones, whose LOD stops at level 0, so a texture without mips
    /// never reads levels it lacks.
    mip_samplers: [vk::Sampler; 2],
    pipeline_layout: vk::PipelineLayout,
    pipeline: vk::Pipeline,
    /// Pipelines for each blend mode and material in use, made on first use.
    variants: std::cell::RefCell<std::collections::HashMap<(BlendMode, u32), vk::Pipeline>>,
    /// Fragment shaders by material id less one.
    materials: Vec<Vec<u8>>,
    frames: Vec<FrameBuffers>,
    color_format: vk::Format,
    /// YUV textures ([`Renderer2d::ycbcr_conversion`]): one variant of the
    /// pipeline per (format, model, range), made on first use.
    ycbcr: std::cell::RefCell<std::collections::HashMap<YcbcrKey, Ycbcr>>,
    /// Which variant each YUV texture's set belongs to (record_pass binds it).
    ycbcr_sets: std::cell::RefCell<std::collections::HashMap<vk::DescriptorSet, YcbcrKey>>,
}

/// A YUV format's conversion to RGB, as the sampler does it in hardware
/// (VkSamplerYcbcrConversion): the multi-planar format, the matrix and the
/// range. Chroma is sited at the midpoint and filtered linearly, as
/// wlroots' Vulkan renderer does.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct YcbcrKey {
    pub format: vk::Format,
    pub model: vk::SamplerYcbcrModelConversion,
    pub range: vk::SamplerYcbcrRange,
}

/// A YUV variant: its conversion, the immutable sampler that applies it,
/// a set layout naming that sampler, and the 2D pipeline over it — the
/// same shaders: sampling a YUV image through it returns RGB.
struct Ycbcr {
    conversion: vk::SamplerYcbcrConversion,
    sampler: vk::Sampler,
    desc_layout: vk::DescriptorSetLayout,
    pool: vk::DescriptorPool,
    pipeline_layout: vk::PipelineLayout,
    pipeline: vk::Pipeline,
}

const VERTEX_BUF_START: u64 = 256 * 1024;
const STAGING_BUF_START: u64 = 1024 * 1024;

impl Renderer2d {
    pub fn new(
        device: &ash::Device,
        mem_props: vk::PhysicalDeviceMemoryProperties,
        color_format: vk::Format,
    ) -> Result<Renderer2d, String> {
        unsafe { Self::new_inner(device, mem_props, color_format) }
    }

    unsafe fn new_inner(
        device: &ash::Device,
        mem_props: vk::PhysicalDeviceMemoryProperties,
        color_format: vk::Format,
    ) -> Result<Renderer2d, String> {
        let bindings = [vk::DescriptorSetLayoutBinding::default()
            .binding(0)
            .descriptor_type(vk::DescriptorType::COMBINED_IMAGE_SAMPLER)
            .descriptor_count(1)
            .stage_flags(vk::ShaderStageFlags::FRAGMENT)];
        let desc_layout = device
            .create_descriptor_set_layout(
                &vk::DescriptorSetLayoutCreateInfo::default().bindings(&bindings),
                None,
            )
            .map_err(|e| format!("desc layout: {e}"))?;

        let desc_pool = Self::new_pool(device)?;

        let sampler = Self::new_sampler(device, vk::Filter::LINEAR)?;
        let mut made = vec![sampler];
        let mut more = || -> Result<[vk::Sampler; 3], String> {
            let mut next = |filter, mips| {
                let s = Self::new_sampler_with(device, filter, mips)?;
                made.push(s);
                Ok::<_, String>(s)
            };
            Ok([
                next(vk::Filter::NEAREST, false)?,
                next(vk::Filter::LINEAR, true)?,
                next(vk::Filter::NEAREST, true)?,
            ])
        };
        let [nearest_sampler, mip_linear, mip_nearest] = match more() {
            Ok(s) => s,
            Err(e) => {
                for s in made {
                    device.destroy_sampler(s, None);
                }
                return Err(e);
            }
        };

        // The push block is the output extent, read by both stages, then a
        // material's parameters. Set 1 is a material's second texture.
        let pipeline_layout = pipeline::pipeline_layout(
            device,
            &[desc_layout, desc_layout],
            vk::ShaderStageFlags::VERTEX | vk::ShaderStageFlags::FRAGMENT,
            PUSH_SIZE,
        )?;

        let pipeline = Self::build_pipeline(
            device,
            pipeline_layout,
            color_format,
            BlendMode::Normal,
            UI_FRAG,
        )?;

        let mut frames = Vec::new();
        for _ in 0..FRAMES_IN_FLIGHT {
            frames.push(FrameBuffers {
                vertex: upload::create_host_buffer(
                    device,
                    &mem_props,
                    VERTEX_BUF_START,
                    vk::BufferUsageFlags::VERTEX_BUFFER,
                )?,
                staging: upload::create_host_buffer(
                    device,
                    &mem_props,
                    STAGING_BUF_START,
                    vk::BufferUsageFlags::TRANSFER_SRC,
                )?,
            });
        }

        Ok(Renderer2d {
            mem_props,
            desc_layout,
            desc_pools: std::cell::RefCell::new(vec![desc_pool]),
            set_pools: std::cell::RefCell::new(std::collections::HashMap::new()),
            sampler,
            nearest_sampler,
            mip_samplers: [mip_linear, mip_nearest],
            pipeline_layout,
            pipeline,
            variants: Default::default(),
            materials: vec![BLUR_FRAG.to_vec()],
            frames,
            color_format,
            ycbcr: Default::default(),
            ycbcr_sets: Default::default(),
        })
    }

    /// The conversion for `key`, making its variant on first use. A YUV
    /// image's view must be created with it (VkSamplerYcbcrConversionInfo)
    /// before [`Renderer2d::register_ycbcr_texture`]. Needs the device's
    /// samplerYcbcrConversion feature.
    pub fn ycbcr_conversion(
        &self,
        device: &ash::Device,
        key: YcbcrKey,
    ) -> Result<vk::SamplerYcbcrConversion, String> {
        if let Some(y) = self.ycbcr.borrow().get(&key) {
            return Ok(y.conversion);
        }
        let y = unsafe { self.new_ycbcr(device, key)? };
        let c = y.conversion;
        self.ycbcr.borrow_mut().insert(key, y);
        Ok(c)
    }

    unsafe fn new_ycbcr(&self, device: &ash::Device, key: YcbcrKey) -> Result<Ycbcr, String> {
        let conversion = device
            .create_sampler_ycbcr_conversion(
                &vk::SamplerYcbcrConversionCreateInfo::default()
                    .format(key.format)
                    .ycbcr_model(key.model)
                    .ycbcr_range(key.range)
                    .x_chroma_offset(vk::ChromaLocation::MIDPOINT)
                    .y_chroma_offset(vk::ChromaLocation::MIDPOINT)
                    .chroma_filter(vk::Filter::LINEAR),
                None,
            )
            .map_err(|e| format!("ycbcr conversion: {e}"))?;
        let mut info = vk::SamplerYcbcrConversionInfo::default().conversion(conversion);
        let sampler = match device.create_sampler(
            &vk::SamplerCreateInfo::default()
                .push_next(&mut info)
                .mag_filter(vk::Filter::LINEAR)
                .min_filter(vk::Filter::LINEAR)
                .mipmap_mode(vk::SamplerMipmapMode::NEAREST)
                .address_mode_u(vk::SamplerAddressMode::CLAMP_TO_EDGE)
                .address_mode_v(vk::SamplerAddressMode::CLAMP_TO_EDGE)
                .address_mode_w(vk::SamplerAddressMode::CLAMP_TO_EDGE),
            None,
        ) {
            Ok(s) => s,
            Err(e) => {
                device.destroy_sampler_ycbcr_conversion(conversion, None);
                return Err(format!("ycbcr sampler: {e}"));
            }
        };
        let samplers = [sampler];
        let bindings = [vk::DescriptorSetLayoutBinding::default()
            .binding(0)
            .descriptor_type(vk::DescriptorType::COMBINED_IMAGE_SAMPLER)
            .descriptor_count(1)
            .stage_flags(vk::ShaderStageFlags::FRAGMENT)
            .immutable_samplers(&samplers)];
        let undo = |device: &ash::Device| {
            device.destroy_sampler(sampler, None);
            device.destroy_sampler_ycbcr_conversion(conversion, None);
        };
        let desc_layout = match device.create_descriptor_set_layout(
            &vk::DescriptorSetLayoutCreateInfo::default().bindings(&bindings),
            None,
        ) {
            Ok(l) => l,
            Err(e) => {
                undo(device);
                return Err(format!("ycbcr desc layout: {e}"));
            }
        };
        // A multi-planar sampler may take several descriptors a set
        // (combinedImageSamplerDescriptorCount, up to 3): sized for that.
        let pool_sizes = [vk::DescriptorPoolSize::default()
            .ty(vk::DescriptorType::COMBINED_IMAGE_SAMPLER)
            .descriptor_count(POOL_SETS * 3)];
        let pool = device
            .create_descriptor_pool(
                &vk::DescriptorPoolCreateInfo::default()
                    .flags(vk::DescriptorPoolCreateFlags::FREE_DESCRIPTOR_SET)
                    .max_sets(POOL_SETS)
                    .pool_sizes(&pool_sizes),
                None,
            )
            .map_err(|e| {
                device.destroy_descriptor_set_layout(desc_layout, None);
                undo(device);
                format!("ycbcr desc pool: {e}")
            })?;
        let fail = |device: &ash::Device, e: String| {
            device.destroy_descriptor_pool(pool, None);
            device.destroy_descriptor_set_layout(desc_layout, None);
            undo(device);
            e
        };
        let pipeline_layout = pipeline::pipeline_layout(
            device,
            &[desc_layout],
            vk::ShaderStageFlags::VERTEX | vk::ShaderStageFlags::FRAGMENT,
            8,
        )
        .map_err(|e| fail(device, e))?;
        let pipeline = Self::build_pipeline(
            device,
            pipeline_layout,
            self.color_format,
            BlendMode::Normal,
            UI_FRAG,
        )
        .map_err(|e| {
            device.destroy_pipeline_layout(pipeline_layout, None);
            fail(device, e)
        })?;
        Ok(Ycbcr {
            conversion,
            sampler,
            desc_layout,
            pool,
            pipeline_layout,
            pipeline,
        })
    }

    /// Bind a YUV texture — its view made with `key`'s conversion — to a
    /// set of that variant; draw it like any texture set.
    pub fn register_ycbcr_texture(
        &self,
        device: &ash::Device,
        view: vk::ImageView,
        key: YcbcrKey,
    ) -> Result<vk::DescriptorSet, String> {
        self.ycbcr_conversion(device, key)?;
        let (pool, layout) = {
            let y = self.ycbcr.borrow();
            let y = &y[&key];
            (y.pool, y.desc_layout)
        };
        unsafe {
            let layouts = [layout];
            let set = device
                .allocate_descriptor_sets(
                    &vk::DescriptorSetAllocateInfo::default()
                        .descriptor_pool(pool)
                        .set_layouts(&layouts),
                )
                .map_err(|e| format!("ycbcr descriptor: {e}"))?[0];
            // The immutable sampler is the layout's: only the view is written.
            let image_info = [vk::DescriptorImageInfo::default()
                .image_view(view)
                .image_layout(vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL)];
            let write = vk::WriteDescriptorSet::default()
                .dst_set(set)
                .dst_binding(0)
                .descriptor_type(vk::DescriptorType::COMBINED_IMAGE_SAMPLER)
                .image_info(&image_info);
            device.update_descriptor_sets(&[write], &[]);
            self.set_pools.borrow_mut().insert(set, pool);
            self.ycbcr_sets.borrow_mut().insert(set, key);
            Ok(set)
        }
    }

    /// The 2D pipeline over `layout` (the plain one, or a YUV variant's).
    fn build_pipeline(
        device: &ash::Device,
        layout: vk::PipelineLayout,
        color_format: vk::Format,
        blend: BlendMode,
        frag: &[u8],
    ) -> Result<vk::Pipeline, String> {
        PipelineBuilder::new(layout)
            .vert(UI_VERT)
            .frag(frag)
            .color(color_format)
            .blend(blend_state(blend))
            .vertex(
                VertexLayout::new()
                    .buffer(0, std::mem::size_of::<Vertex>() as u32)
                    .attr(0, vk::Format::R32G32_SFLOAT, 0) // pos
                    .attr(1, vk::Format::R32G32_SFLOAT, 8) // uv
                    .attr(2, vk::Format::R8G8B8A8_UNORM, 16) // color
                    .attr(3, vk::Format::R32_UINT, 20) // mode
                    .attr(4, vk::Format::R32G32B32A32_SFLOAT, 24) // extra
                    .attr(5, vk::Format::R32G32B32A32_SFLOAT, 40), // mask
            )
            .build(device)
    }

    /// The sampler for a [`Filter`]; both clamp, so a sprite's edge never
    /// samples the opposite side.
    fn new_sampler(device: &ash::Device, filter: vk::Filter) -> Result<vk::Sampler, String> {
        Self::new_sampler_with(device, filter, false)
    }

    /// [`new_sampler`](Self::new_sampler), reading every mip level when
    /// `mips`: blended between levels for linear filtering, the nearest
    /// level for nearest.
    fn new_sampler_with(
        device: &ash::Device,
        filter: vk::Filter,
        mips: bool,
    ) -> Result<vk::Sampler, String> {
        let (mode, max_lod) = match (mips, filter) {
            (false, _) => (vk::SamplerMipmapMode::NEAREST, 0.0),
            (true, vk::Filter::LINEAR) => (vk::SamplerMipmapMode::LINEAR, vk::LOD_CLAMP_NONE),
            (true, _) => (vk::SamplerMipmapMode::NEAREST, vk::LOD_CLAMP_NONE),
        };
        unsafe {
            device.create_sampler(
                &vk::SamplerCreateInfo::default()
                    .mag_filter(filter)
                    .min_filter(filter)
                    .mipmap_mode(mode)
                    .max_lod(max_lod)
                    .address_mode_u(vk::SamplerAddressMode::CLAMP_TO_EDGE)
                    .address_mode_v(vk::SamplerAddressMode::CLAMP_TO_EDGE)
                    .address_mode_w(vk::SamplerAddressMode::CLAMP_TO_EDGE),
                None,
            )
        }
        .map_err(|e| format!("sampler: {e}"))
    }

    /// Allocate and write a descriptor set for sampling `texture`.
    /// Create one descriptor pool.
    fn new_pool(device: &ash::Device) -> Result<vk::DescriptorPool, String> {
        let pool_sizes = [vk::DescriptorPoolSize::default()
            .ty(vk::DescriptorType::COMBINED_IMAGE_SAMPLER)
            .descriptor_count(POOL_SETS)];
        unsafe {
            device
                .create_descriptor_pool(
                    &vk::DescriptorPoolCreateInfo::default()
                        .flags(vk::DescriptorPoolCreateFlags::FREE_DESCRIPTOR_SET)
                        .max_sets(POOL_SETS)
                        .pool_sizes(&pool_sizes),
                    None,
                )
                .map_err(|e| format!("desc pool: {e}"))
        }
    }

    /// Add a material: a fragment shader (SPIR-V) drawn in place of the
    /// built-in one. It sees the same inputs as `shaders/ui.frag`, the
    /// draw's texture at set 0, a second texture at set 1, and push
    /// constants of the viewport, eight bytes of padding and [`PARAMS`]
    /// floats. Texels are premultiplied and so must its output be.
    pub fn register_material(&mut self, spv: Vec<u8>) -> u32 {
        self.materials.push(spv);
        self.materials.len() as u32
    }

    /// The pipeline for a style, built on first use. A material that
    /// fails to build is logged once and drawn with the built-in shading.
    fn variant(&self, device: &ash::Device, blend: BlendMode, material: u32) -> vk::Pipeline {
        if (blend, material) == (BlendMode::Normal, 0) {
            return self.pipeline;
        }
        if let Some(&p) = self.variants.borrow().get(&(blend, material)) {
            return p;
        }
        let frag = match material {
            0 => UI_FRAG,
            m => self
                .materials
                .get(m as usize - 1)
                .map_or(UI_FRAG, Vec::as_slice),
        };
        let built =
            Self::build_pipeline(device, self.pipeline_layout, self.color_format, blend, frag)
                .or_else(|e| {
                    crate::log_e!("Render", "material {material}: {e}");
                    Self::build_pipeline(
                        device,
                        self.pipeline_layout,
                        self.color_format,
                        blend,
                        UI_FRAG,
                    )
                })
                .unwrap_or(self.pipeline);
        self.variants.borrow_mut().insert((blend, material), built);
        built
    }

    /// Bind `texture` to a descriptor set for drawing.
    ///
    /// Allocates a fresh pool when the current one is full, so the number of
    /// registered textures is not capped by the initial pool size.
    pub fn register_texture(
        &self,
        device: &ash::Device,
        texture: &Texture,
    ) -> Result<vk::DescriptorSet, String> {
        self.register_texture_with(device, texture, Filter::Linear)
    }

    /// [`Renderer2d::register_texture`], sampled with `filter`. The filter is
    /// part of the descriptor, so one texture can be registered twice to be
    /// drawn both ways.
    pub fn register_texture_with(
        &self,
        device: &ash::Device,
        texture: &Texture,
        filter: Filter,
    ) -> Result<vk::DescriptorSet, String> {
        let sampler = match (filter, texture.mip_levels > 1) {
            (Filter::Linear, false) => self.sampler,
            (Filter::Nearest, false) => self.nearest_sampler,
            (Filter::Linear, true) => self.mip_samplers[0],
            (Filter::Nearest, true) => self.mip_samplers[1],
        };
        unsafe {
            let layouts = [self.desc_layout];
            let alloc = |pool: vk::DescriptorPool| {
                device.allocate_descriptor_sets(
                    &vk::DescriptorSetAllocateInfo::default()
                        .descriptor_pool(pool)
                        .set_layouts(&layouts),
                )
            };
            let mut pool = *self.desc_pools.borrow().last().expect("at least one pool");
            let set = match alloc(pool) {
                Ok(sets) => sets[0],
                // OUT_OF_POOL_MEMORY / FRAGMENTED_POOL both mean "this pool is
                // done"; anything else is a real failure.
                Err(vk::Result::ERROR_OUT_OF_POOL_MEMORY)
                | Err(vk::Result::ERROR_FRAGMENTED_POOL) => {
                    pool = Self::new_pool(device)?;
                    self.desc_pools.borrow_mut().push(pool);
                    alloc(pool).map_err(|e| format!("alloc descriptor: {e}"))?[0]
                }
                Err(e) => return Err(format!("alloc descriptor: {e}")),
            };
            self.set_pools.borrow_mut().insert(set, pool);
            let image_info = [vk::DescriptorImageInfo::default()
                .sampler(sampler)
                .image_view(texture.view)
                .image_layout(vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL)];
            let write = vk::WriteDescriptorSet::default()
                .dst_set(set)
                .dst_binding(0)
                .descriptor_type(vk::DescriptorType::COMBINED_IMAGE_SAMPLER)
                .image_info(&image_info);
            device.update_descriptor_sets(&[write], &[]);
            Ok(set)
        }
    }

    pub fn free_texture_set(&self, device: &ash::Device, set: vk::DescriptorSet) {
        self.ycbcr_sets.borrow_mut().remove(&set);
        let pool = self.set_pools.borrow_mut().remove(&set);
        if let Some(pool) = pool {
            unsafe {
                device.free_descriptor_sets(pool, &[set]).ok();
            }
        }
    }

    /// Phase 1, outside the render pass: upload the vertices of all lists
    /// (concatenated) + pending texture data. Must run after this frame's
    /// fence has been waited on. Returns each list's base vertex offset.
    pub fn record_pre(
        &mut self,
        device: &ash::Device,
        cmd: vk::CommandBuffer,
        frame_idx: usize,
        lists: &[&DrawList],
        uploads: &[PendingUpload],
    ) -> Result<Vec<u32>, String> {
        let fb = &mut self.frames[frame_idx];

        let vb_size: u64 = lists.iter().map(|l| l.byte_size()).sum();
        if vb_size > fb.vertex.size {
            unsafe { upload::destroy_buffer(device, &fb.vertex) };
            fb.vertex = upload::create_host_buffer(
                device,
                &self.mem_props,
                vb_size.next_power_of_two(),
                vk::BufferUsageFlags::VERTEX_BUFFER,
            )?;
        }
        let mut offsets = Vec::with_capacity(lists.len());
        let mut byte_off = 0usize;
        let mut vert_off = 0u32;
        for list in lists {
            offsets.push(vert_off);
            let bytes: &[u8] = bytemuck::cast_slice(&list.verts);
            if !bytes.is_empty() {
                unsafe {
                    std::ptr::copy_nonoverlapping(
                        bytes.as_ptr(),
                        fb.vertex.mapped.add(byte_off),
                        bytes.len(),
                    );
                }
            }
            byte_off += bytes.len();
            vert_off += list.verts.len() as u32;
        }

        let up_size = upload::uploads_byte_size(uploads);
        if up_size > fb.staging.size {
            unsafe { upload::destroy_buffer(device, &fb.staging) };
            fb.staging = upload::create_host_buffer(
                device,
                &self.mem_props,
                up_size.next_power_of_two(),
                vk::BufferUsageFlags::TRANSFER_SRC,
            )?;
        }
        upload::record_uploads(device, cmd, &fb.staging, uploads);
        Ok(offsets)
    }

    /// Phase 2, inside a render pass: bind and draw all ranges of one list,
    /// whose vertices start at `base` in this frame's vertex buffer.
    pub fn record_pass(
        &self,
        device: &ash::Device,
        cmd: vk::CommandBuffer,
        extent: vk::Extent2D,
        frame_idx: usize,
        list: &DrawList,
        base: u32,
        sets: &TexSets<'_>,
    ) {
        if list.is_empty() {
            return;
        }
        unsafe {
            device.cmd_bind_pipeline(cmd, vk::PipelineBindPoint::GRAPHICS, self.pipeline);
            device.cmd_set_viewport(
                cmd,
                0,
                &[vk::Viewport {
                    x: 0.0,
                    y: 0.0,
                    width: extent.width as f32,
                    height: extent.height as f32,
                    min_depth: 0.0,
                    max_depth: 1.0,
                }],
            );
            device.cmd_set_scissor(
                cmd,
                0,
                &[vk::Rect2D {
                    offset: vk::Offset2D { x: 0, y: 0 },
                    extent,
                }],
            );
            device.cmd_bind_vertex_buffers(cmd, 0, &[self.frames[frame_idx].vertex.buf], &[0]);
            let viewport = [extent.width as f32, extent.height as f32];
            device.cmd_push_constants(
                cmd,
                self.pipeline_layout,
                vk::ShaderStageFlags::VERTEX | vk::ShaderStageFlags::FRAGMENT,
                0,
                bytemuck::cast_slice(&viewport),
            );
            // The style's pipeline, or a YUV variant for a set of one.
            let ycbcr = self.ycbcr.borrow();
            let ycbcr_sets = self.ycbcr_sets.borrow();
            let mut bound: Option<(vk::Pipeline, u32)> = None;
            let mut scissor: Option<[u32; 4]> = None;
            for range in &list.ranges {
                if range.count == 0 {
                    continue;
                }
                if range.clip != scissor {
                    let [x, y, w, h] = range.clip.unwrap_or([0, 0, extent.width, extent.height]);
                    let x = x.min(extent.width);
                    let y = y.min(extent.height);
                    device.cmd_set_scissor(
                        cmd,
                        0,
                        &[vk::Rect2D {
                            offset: vk::Offset2D {
                                x: x as i32,
                                y: y as i32,
                            },
                            extent: vk::Extent2D {
                                width: w.min(extent.width - x),
                                height: h.min(extent.height - y),
                            },
                        }],
                    );
                    scissor = range.clip;
                }
                let set = sets.get(range.tex);
                let yuv = ycbcr_sets.get(&set).and_then(|k| ycbcr.get(k));
                let (pipe, layout) = match yuv {
                    Some(y) => (y.pipeline, y.pipeline_layout),
                    None => (
                        self.variant(device, range.style.blend, range.style.material),
                        self.pipeline_layout,
                    ),
                };
                let params = if yuv.is_some() { 0 } else { range.style.params };
                if bound != Some((pipe, params)) {
                    if bound.map(|b| b.0) != Some(pipe) {
                        device.cmd_bind_pipeline(cmd, vk::PipelineBindPoint::GRAPHICS, pipe);
                    }
                    let mut push = [0f32; PUSH_SIZE / 4];
                    push[..2].copy_from_slice(&viewport);
                    if yuv.is_none() {
                        push[4..].copy_from_slice(&list.params[params as usize]);
                    }
                    let size = if yuv.is_some() { 8 } else { PUSH_SIZE };
                    device.cmd_push_constants(
                        cmd,
                        layout,
                        vk::ShaderStageFlags::VERTEX | vk::ShaderStageFlags::FRAGMENT,
                        0,
                        &bytemuck::cast_slice(&push)[..size],
                    );
                    bound = Some((pipe, params));
                }
                device.cmd_bind_descriptor_sets(
                    cmd,
                    vk::PipelineBindPoint::GRAPHICS,
                    layout,
                    0,
                    &[set],
                    &[],
                );
                if let (Some(t2), None) = (range.style.tex2, yuv) {
                    device.cmd_bind_descriptor_sets(
                        cmd,
                        vk::PipelineBindPoint::GRAPHICS,
                        layout,
                        1,
                        &[sets.get(t2)],
                        &[],
                    );
                }
                device.cmd_draw(cmd, range.count, 1, base + range.first, 0);
            }
        }
    }

    pub fn destroy(&mut self, device: &ash::Device) {
        unsafe {
            for fb in &self.frames {
                upload::destroy_buffer(device, &fb.vertex);
                upload::destroy_buffer(device, &fb.staging);
            }
            self.frames.clear();
            device.destroy_pipeline(self.pipeline, None);
            for (_, p) in self.variants.borrow_mut().drain() {
                if p != self.pipeline {
                    device.destroy_pipeline(p, None);
                }
            }
            device.destroy_pipeline_layout(self.pipeline_layout, None);
            for (_, y) in self.ycbcr.borrow_mut().drain() {
                device.destroy_pipeline(y.pipeline, None);
                device.destroy_pipeline_layout(y.pipeline_layout, None);
                device.destroy_descriptor_pool(y.pool, None);
                device.destroy_descriptor_set_layout(y.desc_layout, None);
                device.destroy_sampler(y.sampler, None);
                device.destroy_sampler_ycbcr_conversion(y.conversion, None);
            }
            self.ycbcr_sets.borrow_mut().clear();
            device.destroy_sampler(self.sampler, None);
            device.destroy_sampler(self.nearest_sampler, None);
            for s in self.mip_samplers {
                device.destroy_sampler(s, None);
            }
            for pool in self.desc_pools.borrow_mut().drain(..) {
                device.destroy_descriptor_pool(pool, None);
            }
            self.set_pools.borrow_mut().clear();
            device.destroy_descriptor_set_layout(self.desc_layout, None);
        }
    }
}

/// Blend factors for each mode, over premultiplied colour.
fn blend_state(mode: BlendMode) -> Blend {
    use vk::BlendFactor as F;
    let (src, dst, src_a, dst_a) = match mode {
        BlendMode::Normal => return Blend::Premultiplied,
        BlendMode::Add => (F::ONE, F::ONE, F::ZERO, F::ONE),
        // src * dst, plus what shows through: dst * (1 - src alpha).
        BlendMode::Multiply => (F::DST_COLOR, F::ONE_MINUS_SRC_ALPHA, F::ZERO, F::ONE),
        // 1 - (1 - src)(1 - dst), with src premultiplied.
        BlendMode::Screen => (
            F::ONE,
            F::ONE_MINUS_SRC_COLOR,
            F::ONE,
            F::ONE_MINUS_SRC_ALPHA,
        ),
    };
    Blend::Custom(
        vk::PipelineColorBlendAttachmentState::default()
            .color_write_mask(vk::ColorComponentFlags::RGBA)
            .blend_enable(true)
            .color_blend_op(vk::BlendOp::ADD)
            .alpha_blend_op(vk::BlendOp::ADD)
            .src_color_blend_factor(src)
            .dst_color_blend_factor(dst)
            .src_alpha_blend_factor(src_a)
            .dst_alpha_blend_factor(dst_a),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn styles_split_ranges_and_share_param_blocks() {
        let mut list = DrawList::new(1.0);
        list.solid(Rect::from_xywh(0.0, 0.0, 1.0, 1.0), Rgba::WHITE);
        let mut p = [0.0; PARAMS];
        p[0] = 2.0;
        list.set_style(BlendMode::Add, MATERIAL_BLUR, Some(p), None);
        list.solid(Rect::from_xywh(0.0, 0.0, 1.0, 1.0), Rgba::WHITE);
        // Nothing drawn under a style: the next one takes its range over.
        list.set_style(BlendMode::Screen, 0, None, None);
        list.reset_style();
        assert_eq!(list.ranges.len(), 3);
        assert_eq!(list.ranges[1].style.blend, BlendMode::Add);
        assert_eq!(list.params.len(), 2);
        assert_eq!(list.ranges[2].style, Style::default());
    }

    #[test]
    fn a_clip_carries_through_later_ranges_until_cleared() {
        let mut list = DrawList::new(2.0);
        let unit = Rect::from_xywh(0.0, 0.0, 1.0, 1.0);
        list.solid(unit, Rgba::WHITE);
        list.set_clip(Some(Rect::from_xywh(1.0, 2.0, 3.0, 4.0)));
        list.solid(unit, Rgba::WHITE);
        list.set_style(BlendMode::Add, 0, None, None);
        list.solid(unit, Rgba::WHITE);
        list.set_clip(None);
        list.solid(unit, Rgba::WHITE);
        let clips: Vec<_> = list.ranges.iter().map(|r| r.clip).collect();
        let cut = Some([2, 4, 6, 8]);
        assert_eq!(clips, vec![None, cut, cut, None]);
    }

    #[test]
    fn rotate_since_turns_only_what_came_after_the_mark() {
        let mut list = DrawList::new(2.0);
        list.solid(Rect::from_xywh(0.0, 0.0, 1.0, 1.0), Rgba::WHITE);
        let before = list.vertices().to_vec();
        let mark = list.mark();
        // A unit square at (10, 0), a quarter turn about the origin: (0, 10).
        list.solid(Rect::from_xywh(10.0, 0.0, 1.0, 1.0), Rgba::WHITE);
        list.rotate_since(mark, Point::new(0.0, 0.0), std::f32::consts::FRAC_PI_2);
        assert_eq!(
            &list.vertices()[..mark]
                .iter()
                .map(|v| v.pos)
                .collect::<Vec<_>>(),
            &before.iter().map(|v| v.pos).collect::<Vec<_>>()
        );
        for v in &list.vertices()[mark..] {
            // Physical px: x in 0..-2, y in 20..22.
            assert!(
                v.pos[0] <= 1e-4
                    && v.pos[0] >= -2.0001
                    && v.pos[1] >= 19.999
                    && v.pos[1] <= 22.0001,
                "{:?}",
                v.pos
            );
        }
    }
}
