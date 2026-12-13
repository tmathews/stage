// Models: skinned on the GPU by up to four joints a vertex. Morphed meshes
// read their position and normal from a second stream the CPU blended.
#version 450

layout(location = 0) in vec3 in_pos;
layout(location = 1) in vec3 in_normal;
layout(location = 2) in vec2 in_uv;
layout(location = 3) in uvec4 in_joints;
layout(location = 4) in vec4 in_weights;

layout(set = 0, binding = 0) uniform Scene {
    mat4 view_proj;
    vec4 light_dir;
    vec4 light_color;
    vec4 ambient;
} scene;

layout(set = 0, binding = 1) readonly buffer Joints {
    mat4 joints[];
};

layout(push_constant) uniform Draw {
    mat4 model;
    vec4 tint;
    uint joint_base;
    uint skinned;
    float cutoff;
    float pad;
} pc;

layout(location = 0) out vec3 v_normal;
layout(location = 1) out vec2 v_uv;

void main() {
    mat4 m = pc.model;
    if (pc.skinned != 0u) {
        mat4 skin = in_weights.x * joints[pc.joint_base + in_joints.x]
                  + in_weights.y * joints[pc.joint_base + in_joints.y]
                  + in_weights.z * joints[pc.joint_base + in_joints.z]
                  + in_weights.w * joints[pc.joint_base + in_joints.w];
        m = m * skin;
    }
    gl_Position = scene.view_proj * (m * vec4(in_pos, 1.0));
    // Exact for rotations and uniform scale, which models nearly always use.
    v_normal = mat3(m) * in_normal;
    v_uv = in_uv;
}
