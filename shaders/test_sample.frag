// Rebuild: glslc shaders/test_sample.frag -o shaders/test_sample.frag.spv
//
// For the GPU layer's tests: one layer of an array texture to the first
// output, and one depth of a volume texture to the second.
#version 450

layout(location = 0) in vec2 v_uv;

layout(set = 0, binding = 0) uniform sampler2DArray layers;
layout(set = 0, binding = 1) uniform sampler3D volume;

layout(push_constant) uniform PC { float layer; float depth; } pc;

layout(location = 0) out vec4 out0;
layout(location = 1) out vec4 out1;

void main() {
    out0 = texture(layers, vec3(v_uv, pc.layer));
    out1 = texture(volume, vec3(v_uv, pc.depth));
}
