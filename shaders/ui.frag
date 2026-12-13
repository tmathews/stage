// Rebuild: glslc shaders/ui.frag -o shaders/ui.frag.spv
#version 450

layout(location = 0) in vec2 v_uv;
layout(location = 1) in vec4 v_color;
layout(location = 2) flat in uint v_mode;
layout(location = 3) in vec4 v_extra;
layout(location = 4) flat in vec4 v_mask;

layout(set = 0, binding = 0) uniform sampler2D tex;

layout(push_constant) uniform PC {
    vec2 viewport; // physical pixels
} pc;

layout(location = 0) out vec4 out_color; // premultiplied

const uint MODE_SOLID = 0u;
const uint MODE_RRECT_FILL = 1u;
const uint MODE_RRECT_BORDER = 2u;
const uint MODE_GLYPH = 3u;
const uint MODE_IMAGE = 4u;
const uint MODE_IMAGE_RRECT = 5u;
const uint MODE_ICON = 6u;
const uint MODE_RRECT_SHADOW = 7u;
const uint MODE_ARC = 8u;

// The mode's high bits: corners left square, for boxes joined edge to edge.
const uint SQUARE_SHIFT = 8u;
const uint SQUARE_TL = 1u;
const uint SQUARE_TR = 2u;
const uint SQUARE_BR = 4u;
const uint SQUARE_BL = 8u;

// Signed distance to a rounded rect centered at origin, y down, with the
// corners in `square` left square.
float rrect_sd(vec2 p, vec2 half_size, float radius, uint square) {
    uint corner = p.x < 0.0 ? (p.y < 0.0 ? SQUARE_TL : SQUARE_BL)
                            : (p.y < 0.0 ? SQUARE_TR : SQUARE_BR);
    if ((square & corner) != 0u) {
        radius = 0.0;
    }
    vec2 q = abs(p) - half_size + radius;
    return length(max(q, 0.0)) + min(max(q.x, q.y), 0.0) - radius;
}

// Signed distance to an arc of a circle of radius ra round the origin, rb
// thick each side, its ends round: the arc spans the aperture whose sine and
// cosine are sc either side of +y (Quilez's sdArc).
float arc_sd(vec2 p, vec2 sc, float ra, float rb) {
    p.x = abs(p.x);
    return ((sc.y * p.x > sc.x * p.y) ? length(p - sc * ra) : abs(length(p) - ra)) - rb;
}

// The error function, to 1e-4 (Winitzki): a Gaussian's integral.
float erf_approx(float x) {
    float x2 = x * x;
    const float a = 0.147;
    return sign(x) * sqrt(1.0 - exp(-x2 * (1.2732395 + a * x2) / (1.0 + a * x2)));
}

// The element's premultiplied colour at this fragment.
vec4 shade() {
    // Image gradients pick a mipmapped image's level. They're taken here, in
    // uniform control flow, because derivatives inside the branches below
    // are undefined. An image without mips has only level 0 to pick.
    vec2 du = dFdx(v_uv);
    vec2 dv = dFdy(v_uv);
    vec4 c = v_color;
    uint mode = v_mode & ((1u << SQUARE_SHIFT) - 1u);
    uint square = v_mode >> SQUARE_SHIFT;
    if (mode == MODE_RRECT_FILL) {
        float sd = rrect_sd(v_uv, v_extra.xy, v_extra.z, square);
        c.a *= clamp(0.5 - sd, 0.0, 1.0);
    } else if (mode == MODE_RRECT_BORDER) {
        float sd = rrect_sd(v_uv, v_extra.xy, v_extra.z, square);
        c.a *= clamp(0.5 - (abs(sd) - v_extra.w * 0.5), 0.0, 1.0);
    } else if (mode == MODE_RRECT_SHADOW) {
        // A box blurred by a Gaussian of sigma w: exactly, as the product of
        // its blur along each axis — soft and round however wide, where a
        // falloff along the distance field keeps the box's straight sides.
        // The corners' radius is lost in a blur of any size. A negative
        // radius knocks the shape itself out, so a glow does not show
        // through a see-through caster.
        float s = max(v_extra.w, 1e-3) * 1.4142136;
        vec2 lo = (v_uv + v_extra.xy) / s;
        vec2 hi = (v_uv - v_extra.xy) / s;
        c.a *= 0.25 * (erf_approx(lo.x) - erf_approx(hi.x)) * (erf_approx(lo.y) - erf_approx(hi.y));
        if (v_extra.z < 0.0) {
            float sd = rrect_sd(v_uv, v_extra.xy, -v_extra.z, square);
            c.a *= clamp(0.5 + sd, 0.0, 1.0);
        }
    } else if (mode == MODE_ARC) {
        float sd = arc_sd(v_uv, v_extra.xy, v_extra.z, v_extra.w);
        c.a *= clamp(0.5 - sd, 0.0, 1.0);
    } else if (mode == MODE_GLYPH) {
        c.a *= textureLod(tex, v_uv, 0.0).r;
    } else if (mode == MODE_IMAGE) {
        // Premultiplied texture; the vertex alpha fades it by scaling ALL
        // four channels (scaling only alpha would leave rgb full and the
        // image would read over-bright as it fades).
        return textureGrad(tex, v_uv, du, dv) * c.a;
    } else if (mode == MODE_ICON) {
        // Premultiplied icon texel times the (straight) tint, premultiplied.
        vec4 t = textureGrad(tex, v_uv, du, dv);
        return t * vec4(c.rgb * c.a, c.a);
    } else if (mode == MODE_IMAGE_RRECT) {
        // Full-screen texture (UV from screen position) through a rounded mask.
        vec2 uv = gl_FragCoord.xy / pc.viewport;
        vec4 tc = textureLod(tex, uv, 0.0); // premultiplied
        float sd = rrect_sd(v_uv, v_extra.xy, v_extra.z, square);
        return tc * clamp(0.5 - sd, 0.0, 1.0) * c.a;
    }
    return vec4(c.rgb * c.a, c.a);
}

void main() {
    // The vertical fade (DrawList::set_fade): premultiplied, so scaling all
    // four channels fades without brightening.
    float y = gl_FragCoord.y;
    float fade = clamp((y - v_mask.x) / max(v_mask.y - v_mask.x, 1e-3), 0.0, 1.0)
               * clamp((v_mask.w - y) / max(v_mask.w - v_mask.z, 1e-3), 0.0, 1.0);
    out_color = shade() * fade;
}
