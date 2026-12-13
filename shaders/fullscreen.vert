// Fullscreen triangle shared by every Effect: three vertices, no vertex buffer,
// emitting 0..1 uv. Draw with cmd_draw(3, 1, 0, 0).
// Rebuild: glslc shaders/fullscreen.vert -o shaders/fullscreen.vert.spv
#version 450

layout(location = 0) out vec2 v_uv;

void main() {
    vec2 pos = vec2((gl_VertexIndex << 1) & 2, gl_VertexIndex & 2);
    v_uv = pos;
    gl_Position = vec4(pos * 2.0 - 1.0, 0.0, 1.0);
}
