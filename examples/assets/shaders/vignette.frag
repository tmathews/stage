// An example post effect: darkens the frame's edges. params[0].x is the
// strength, 0 to 1.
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
    vec4 c = textureLod(tex, v_uv, 0.0);
    vec2 d = v_uv - 0.5;
    float k = 1.0 - pc.params[0].x * smoothstep(0.2, 0.75, length(d));
    out_color = vec4(c.rgb * k, c.a);
}
