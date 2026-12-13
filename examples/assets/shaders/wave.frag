// An example material: ripples a sprite sideways. params[0].x is the time
// in seconds, params[0].y the ripple's size in texture pixels.
#version 450

// Every input the vertex stage writes, used or not.
layout(location = 0) in vec2 v_uv;
layout(location = 1) in vec4 v_color;
layout(location = 2) flat in uint v_mode;
layout(location = 3) in vec4 v_extra;
layout(location = 4) flat in vec4 v_mask;

layout(set = 0, binding = 0) uniform sampler2D tex;

layout(push_constant) uniform PC {
    vec2 viewport;
    vec2 pad;
    vec4 params[7];
} pc;

layout(location = 0) out vec4 out_color;

void main() {
    vec2 size = vec2(textureSize(tex, 0));
    float shift = sin(v_uv.y * size.y * 0.4 + pc.params[0].x * 6.0) * pc.params[0].y;
    vec4 t = textureLod(tex, v_uv + vec2(shift / size.x, 0.0), 0.0);
    out_color = t * vec4(v_color.rgb * v_color.a, v_color.a);
}
