# Stage

Stage is a small toolset for Rust games and apps, 2D and 3D. The app owns
its main loop and calls Stage from it for a window, drawing, text, sound,
input, files, saves and timing.

It is experimental: its API may still change, and it isn't on crates.io
yet. It runs on Linux, with a Wayland compositor, and on Windows 10 and
11; both need a Vulkan 1.3 driver.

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
| `pads` | Every pad's buttons, sticks and motion, with rumble |

The 3D example also shows a glTF model named after `--`, animated by its own
clips or those in a second file named after it.

## What It Provides

| Area | Provides |
| --- | --- |
| Window | A fixed resolution letterboxed, or the whole window at a UI scale; cursor shapes, a held pointer, the clipboard |
| Input | Keys by position, gamepads with motion, mouse; actions bound and rebound as text |
| 2D | Sprites, meshes, shapes, gradients, SVG icons, nine-patch, clips, materials, blend modes, layers, post effects |
| Images | Loading in the background without hitches, mipmaps, BC7 textures, freeing |
| Text | Shaping, fonts, CJK and emoji fallback, wrapping, fit to box, reveal, readings, measuring |
| 3D | glTF models, skeletal animation, morph targets, one light, cameras |
| Sound | A real-time mixer with buses, fades and streamed music |
| Files | Folders and packs read by name, loose files overriding packs |
| Saves | Per-user folders, crash-safe writes, versioned settings |
| Time | Frame time, fixed ticks, a game clock that pauses while hidden |

## Platforms

Stage splits into a portable core and a platform backend. The core holds no
platform types, so a port to another platform writes a backend and app code
doesn't change. The core builds without any backend's dependencies.

| Backend | Window | Input | Gamepads |
| --- | --- | --- | --- |
| Linux | Wayland | xkbcommon | The kernel's event devices, or the compositor's |
| Windows | Win32, per-monitor DPI | Win32 messages, raw mouse for a held pointer | XInput |

Both draw with the same Vulkan renderer; only the window's surface
differs.

The line between them sits at what an app describes, not at the GPU: input
arrives as events, files come by name, and drawing is a list of 2D draws and
3D instances. A backend for a platform without Vulkan, such as most
consoles, renders those lists with its own API rather than emulating
Vulkan.

## Crates

| Crate | Provides |
| --- | --- |
| [Backstage](backstage/README.md) | An editor and debug UI toolkit, for the tools a game builds beside itself |

## Documentation

| Document | Covers |
| --- | --- |
| [Automated Runs](docs/automated-runs.md) | Headless runs, input scripts and screenshots |
| [Gamepads](docs/gamepads.md) | Where pads come from, mappings, motion and extra buttons |
| [Images](docs/images.md) | Loading images, and why it never stalls a frame |
| [Shaders](docs/shaders.md) | Building the engine's shaders, and writing materials |
| [Testing](docs/testing.md) | Running Stage's own tests, and what they need |
| [Text](docs/text.md) | Fonts, labels, and measuring text as it draws |
