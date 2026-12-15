// Rebuild: glslc shaders/test_fill.frag -o shaders/test_fill.frag.spv
//
// For the GPU layer's tests: one colour to three outputs, its channels
// rotated so each target can be told from the others.
#version 450

layout(push_constant) uniform PC { vec4 color; } pc;

layout(location = 0) out vec4 out0;
layout(location = 1) out vec4 out1;
layout(location = 2) out vec4 out2;

void main() {
    out0 = pc.color;
    out1 = pc.color.gbra;
    out2 = pc.color.brga;
}
