// A material: a Gaussian blur of the draw's texture. params[0].x is the
// radius in the texture's pixels. Drawn on a reduced-resolution group, a
// small radius covers a wide area cheaply.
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
    vec2 texel = 1.0 / vec2(textureSize(tex, 0));
    float radius = max(pc.params[0].x, 0.0);
    vec4 sum = vec4(0.0);
    float total = 0.0;
    // 7x7 taps spread over the radius; sigma is half the radius.
    for (int y = -3; y <= 3; y++) {
        for (int x = -3; x <= 3; x++) {
            vec2 o = vec2(x, y) / 3.0;
            float w = exp(-2.0 * dot(o, o));
            sum += textureLod(tex, v_uv + o * radius * texel, 0.0) * w;
            total += w;
        }
    }
    // The tint, as for any image: premultiplied texel times straight tint.
    out_color = sum / total * vec4(v_color.rgb * v_color.a, v_color.a);
}
