# Shaders

Stage's own shaders draw its 2D and 3D frames. An app adds its own as
materials, which shade sprites, layers and whole frames.

| Term | Meaning |
| --- | --- |
| GLSL | The shading language the shaders are written in |
| SPIR-V | The compiled form Vulkan loads, in `.spv` files |
| `glslc` | The compiler from GLSL to SPIR-V, part of the Vulkan SDK |
| Material | A fragment shader that shades draws in place of the built-in one |
| Premultiplied | Colour already multiplied by its alpha, which blends correctly |

## The Engine's Shaders

The engine's shaders are GLSL in `shaders`, each with its compiled `.spv`
beside it. A build compiles them when `glslc` is installed and otherwise
uses the committed SPIR-V, so building Stage needs no shader tools.

> [!IMPORTANT]
> After editing a shader, commit its rebuilt `.spv` too, or builds on
> machines without `glslc` keep the old one. The build warns when a
> committed `.spv` differs from its source.

```sh
glslc shaders/mesh.frag -o shaders/mesh.frag.spv
```

That rebuilds one shader's committed copy by hand.

| Shader | Draws |
| --- | --- |
| `ui.vert`, `ui.frag` | Every 2D draw: shapes, images, text |
| `blur.frag` | The built-in blur material |
| `mesh.vert`, `mesh.frag` | 3D models: skinned, lit by one light |
| `fullscreen.vert` | Full-target effects in the GPU layer |

## Materials

A material is a SPIR-V fragment shader an app loads from its files with
`Engine::material`, then names in a `Shade` on a sprite, a group or the
post-effect list. Apps compile their own with `glslc`; Stage reads only
the `.spv`.

The examples' `wave.frag` (a sprite effect) and `vignette.frag` (a post
effect) are complete materials to start from.

### What a Material Receives

A material replaces `ui.frag`, so it sees what `ui.vert` produces. It must
declare all five inputs, used or not, or Vulkan's validation flags the
mismatch.

```glsl
layout(location = 0) in vec2 v_uv;      // texture coordinate
layout(location = 1) in vec4 v_color;   // the draw's tint, straight alpha
layout(location = 2) flat in uint v_mode;
layout(location = 3) in vec4 v_extra;
layout(location = 4) flat in vec4 v_mask;

layout(set = 0, binding = 0) uniform sampler2D tex;   // the draw's texture
layout(set = 1, binding = 0) uniform sampler2D tex2;  // Shade's second texture

layout(push_constant) uniform PC {
    vec2 viewport;    // the target's size in pixels
    vec2 pad;
    vec4 params[7];   // Shade's parameters
} pc;

layout(location = 0) out vec4 out_color;  // premultiplied
```

| Input | Holds |
| --- | --- |
| `tex` | The sprite's image, a group's layer, or the frame for a post effect |
| `tex2` | The `Shade`'s second texture; declare it only when it's set |
| `v_color` | The sprite's tint and alpha, or a mesh corner's colour; multiply it in to honour them |
| `v_extra.xy` | Where the fragment is on the sprite or group, 0 to 1 from its top-left corner |
| `pc.params` | The `Shade`'s 28 floats, in order: `params[0].x` is the first |

A sprite's `v_uv` is its place in the image, which for a frame of a sprite
sheet says nothing of where on the frame it is. A group's layer covers the
window, so its `v_uv` runs across the window. `v_extra.xy` gives both a
position of their own, so a pattern (a dissolve, a wipe) stays put on the
art as it moves. A group with bounds runs it across those bounds.

Textures hold premultiplied colour and the output must be premultiplied
too. A tinted texel is `texel * vec4(v_color.rgb * v_color.a, v_color.a)`.

### Parameter Size

A material gets 28 floats a draw. Vulkan guarantees every device 128 bytes
of push constants, and the viewport and its padding take 16, leaving 112
bytes for the material. Push constants change per draw without touching
memory, which is why parameters live there rather than in a buffer.

### Cost

Each blend mode and material pair is its own pipeline, built the first
time it's drawn. A frame that switches material or parameters between
every sprite splits the batch at each switch, so draws sharing a material
and parameters are cheapest drawn together.
