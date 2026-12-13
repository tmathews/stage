// Models: base colour lit by one directional light, wrapped so the shadow
// side falls off softly rather than to flat ambient, which suits both
// painted and toon-styled art.
#version 450

layout(location = 0) in vec3 v_normal;
layout(location = 1) in vec2 v_uv;

layout(set = 0, binding = 0) uniform Scene {
    mat4 view_proj;
    vec4 light_dir;
    vec4 light_color;
    vec4 ambient;
} scene;

layout(set = 1, binding = 0) uniform sampler2D base;

layout(push_constant) uniform Draw {
    mat4 model;
    vec4 tint;
    uint joint_base;
    uint skinned;
    float cutoff;
    float pad;
} pc;

layout(location = 0) out vec4 out_color;

// The frame stores sRGB values in a UNORM target, as 2D art is authored;
// lighting happens in linear light, so encode on the way out.
vec3 to_srgb(vec3 c) {
    vec3 lo = c * 12.92;
    vec3 hi = 1.055 * pow(c, vec3(1.0 / 2.4)) - 0.055;
    return mix(lo, hi, step(vec3(0.0031308), c));
}

void main() {
    vec4 c = texture(base, v_uv) * pc.tint;
    if (pc.cutoff > 0.0 && c.a < pc.cutoff) {
        discard;
    }
    vec3 n = normalize(v_normal);
    if (!gl_FrontFacing) {
        n = -n;
    }
    float wrap = dot(n, -scene.light_dir.xyz) * 0.5 + 0.5;
    vec3 light = scene.ambient.rgb + scene.light_color.rgb * wrap * wrap;
    vec3 rgb = to_srgb(c.rgb * light);
    float a = pc.cutoff > 0.0 ? 1.0 : c.a;
    out_color = vec4(rgb * a, a);
}
