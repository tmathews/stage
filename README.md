# Stage

Stage is a small toolset for Rust games and apps, 2D and 3D. The app owns
its main loop and calls Stage from it for a window, drawing, text, sound,
input, files, saves and timing.

It is experimental: its API may still change, and it isn't on crates.io
yet. It runs on Linux today, with a Wayland compositor and a Vulkan 1.3
driver.

```sh
cargo run --example hello
```

That opens a window with a box that the arrow keys, WASD or a gamepad move.

## Examples

| Example | Shows |
| --- | --- |
| `hello` | The smallest app: actions, input and a frame loop |
| `showcase2d` | Sprites, materials, layers, labels and a following camera |
| `showcase3d` | Lit, skinned and blended models under a 2D HUD |
| `pads` | Gamepad events as they arrive, with rumble |

The 3D example also shows a glTF model named by `STAGE_MODEL`, animated by
its own clips or those in `STAGE_CLIPS`.

## What It Provides

| Area | Provides |
| --- | --- |
| Input | Keys by position, gamepads, mouse; actions bound and rebound as text |
| 2D | Sprites, shapes, nine-patch, materials, blend modes, layers, post effects |
| Text | Shaping, CJK and emoji fallback, wrapping, fit to box, reveal, readings |
| 3D | glTF models, skeletal animation, morph targets, one light, cameras |
| Sound | A real-time mixer with buses, fades and streamed music |
| Files | Folders and packs read by name, loose files overriding packs |
| Saves | Per-user folders, crash-safe writes, versioned settings |
| Time | Frame time, fixed ticks, a game clock that pauses while hidden |

## Platforms

Stage splits into a portable core and a platform backend. The core holds no
platform types, so a port to another platform writes a backend and app code
doesn't change. The core builds without any of the Linux backend's
dependencies, and the only backend today is Linux.

The line between them sits at what an app describes, not at the GPU: input
arrives as events, files come by name, and drawing is a list of 2D draws and
3D instances. A backend for a platform without Vulkan, such as most
consoles, renders those lists with its own API rather than emulating
Vulkan.

## Automated Runs

Any Stage app runs without a display, driven by a script, which suits tests
and agents that need to see a change:

```sh
STAGE_HEADLESS=960x540 STAGE_SCRIPT=walk.txt cargo run --example hello
```

| Variable | Effect |
| --- | --- |
| `STAGE_HEADLESS` | Draw offscreen, at the window size or `WxH` |
| `STAGE_SCRIPT` | Play input from a script, which can save screenshots |
| `STAGE_LOG` | Log levels, overall or by category (`warn,Render=debug`) |

A script line starts with the frame it happens on, such as `30 key Right
up`, `40 pad 0 South down` or `60 shot out/frame.png`. A headless run steps
time by a 60th of a second a frame, so it plays the same on any machine,
and ends when its script does.

## Shaders

The engine's shaders are GLSL in `shaders`. A build compiles them when
`glslc` is installed and otherwise uses the committed SPIR-V beside them.

> [!IMPORTANT]
> After editing a shader, commit its rebuilt `.spv` too. The build warns
> when one is out of date.

An app's own materials are SPIR-V fragment shaders read from its files.
`shaders/blur.frag` shows what one receives.
