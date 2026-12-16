# Automated Runs

Any Stage app can run without a display, driven by a script of input, and
save screenshots along the way. This gives games tests that play them the
way a player does, and gives tools and agents a way to see a change
without a person at the screen.

```sh
cargo run --example hello -- --headless=960x540 --script walk.txt
```

That runs the example offscreen at 960x540, plays the input in `walk.txt`,
and exits when the script ends.

| Term | Meaning |
| --- | --- |
| Headless | Drawing into an offscreen image instead of a window |
| Script | A text file of input events and screenshots, by frame |
| Virtual time | A clock that moves a fixed step per frame, not with the wall |

## Running

| Flag | Effect |
| --- | --- |
| `--headless[=WxH]` | Draw offscreen, at the app's window size or at `WxH` |
| `--script PATH` | Play the script at this path |
| `--mute` | Run without sound |
| `--log SPEC` | Log levels, such as `debug` or `warn,Render=debug` |
| `--pads devices` | Read gamepads from the devices even where the compositor offers them |

Either of the first two works alone. A script in a real window plays over
live input, which helps reproduce a bug by hand. A headless run without a
script runs until the app quits.

A headless run ends once its script has played and its last screenshot is
saved. It needs a Vulkan 1.3 driver but no Wayland compositor.

### Taking the Flags in an App

Stage never reads the command line itself, so an app chooses whether to
take these flags. One that does parses them and opens its window from the
result; arguments Stage doesn't know come back for the app's own use:

```rust
stage::log::init();
let opts = stage::args::Options::parse()?;
let mut stage = Stage::new(&CONFIG, files, !opts.mute);
let mut window = Window::with_options(&CONFIG, &stage, &opts)?;
```

An app with its own argument parser skips that and calls the pieces
directly: `Window::headless` opens an offscreen window, and `Window::play`
plays a parsed `Script`. A script's frame 0 is the frame it starts on.

### Logging

The `STAGE_LOG` variable sets log levels as `--log` does, and stays a
variable on purpose: it works before an app parses its arguments, and in
tests, which take no flags. `--log` wins when both are given.

## Why Runs Repeat Exactly

A headless run moves time by a 60th of a second each frame, whatever the
machine's speed. Frame 120 is two seconds in on a laptop and on a build
server alike, so a screenshot taken there shows the same thing every run.

Some things still vary unless the app pins them:

| Source | Fix |
| --- | --- |
| Random numbers | Seed them with `Stage::seed` in test builds |
| Fonts | Headless runs wait for fallback fonts before the first frame |
| Images loaded in the background | Wait for the load to finish before the shot |

## Script Format

Each line starts with the frame it happens on, counted from 0. Lines on the
same frame run in file order, before that frame's tick. Blank lines and
lines starting with `#` are skipped. A line that can't be read fails
opening the window, with its line number in the error.

```text
# Start a round, walk right for a second, then take a picture.
10  key Enter down
11  key Enter up
40  key Right down
100 key Right up
160 shot out/walked.png
```

| Command | Example | Effect |
| --- | --- | --- |
| `key <Key> down\|up` | `30 key Space down` | Press or release a key |
| `text <text>` | `42 text hello there` | Type text, to the end of the line |
| `mouse <x> <y>` | `40 mouse 120 80` | Move the mouse, in app pixels |
| `mouse leave` | `43 mouse leave` | Take the mouse off the window; it keeps its place and comes back when it next moves |
| `click <Button> down\|up` | `41 click Left down` | Press or release a mouse button |
| `paste <text>` | `50 paste hello there` | Paste text, as if a paste asked for had arrived |
| `scroll <dx> <dy>` | `44 scroll 0 3` | Turn the wheel, in notches: positive `dy` scrolls down |
| `swipe <dx> <dy>` | `45 swipe 0 -40` | Move two fingers on a touchpad, in app pixels, without the scroll a real one also sends |
| `pinch <scale>` | `46 pinch 1.25` | Pinch a touchpad: 1.25 grows a quarter, 0.8 shrinks |
| `touch <finger> down <x> <y>` | `47 touch 0 down 120 80` | Put a finger on the screen, in app pixels |
| `touch <finger> move <x> <y>` | `48 touch 0 move 140 80` | Move that finger |
| `touch <finger> up` | `49 touch 0 up` | Lift it |
| `pointer <n> move <x> <y>` | `50 pointer 1 move 30 30` | Move a further mouse, numbered from 1 |
| `pointer <n> motion <dx> <dy>` | `50 pointer 1 motion 8 0` | Move it by an amount, as a real one reports |
| `pointer <n> <Button> down\|up` | `51 pointer 1 Left down` | Press or release a button on it |
| `pointer <n> gone` | `52 pointer 1 gone` | Unplug it |
| `pad <n> connect [family] [motion]` | `0 pad 0 connect playstation motion` | Plug in gamepad `n` (0 to 3), with motion sensors when `motion` is given |
| `pad <n> disconnect` | `90 pad 0 disconnect` | Unplug gamepad `n` |
| `pad <n> <Button> down\|up` | `32 pad 0 South down` | Press or release a pad button |
| `pad <n> axis <Axis> <value>` | `34 pad 0 axis LeftX -1` | Move a stick or trigger |
| `pad <n> gyro <x> <y> <z>` | `35 pad 0 gyro 0 1.5 0` | Turn the pad, in radians a second, for one frame |
| `pad <n> accel <x> <y> <z>` | `36 pad 0 accel 0 9.8 0` | Set the accelerometer reading, in m/s² |
| `pad <n> touch <finger> <x> <y>` | `37 pad 0 touch 0 0.5 0.5` | Put or move a finger on the pad's touchpad, 0 to 1 each way |
| `pad <n> touch <finger> up` | `38 pad 0 touch 0 up` | Lift it |
| `pad <n> cursor left\|right <dx> <dy>` | `39 pad 0 cursor right 12 -4` | Move the cursor on that half of the pad |
| `shot <path> [surface]` | `60 shot out/frame.png` | Save this frame as a PNG: the window, or a further surface by the order it was added, from 1. Shots on one frame are saved a frame apart, in order |
| `quit` | `61 quit` | End the run |

Names follow Stage's input types and ignore case:

| Kind | Names |
| --- | --- |
| Keys | Letters, `Num0` to `Num9`, `F1` to `F12`, `Left`, `Enter`, `Space`, `Escape`, `LeftShift`… |
| Mouse buttons | `Left`, `Right`, `Middle`, `Back`, `Forward` |
| Pad buttons | `South`, `East`, `West`, `North`, `LeftShoulder`, `Start`, `DpadUp`, `Misc`, `Paddle1`, `LeftExtra`… |
| Pad axes | `LeftX`, `LeftY`, `RightX`, `RightY`, `LeftTrigger`, `RightTrigger` |
| Pad families | `xbox`, `playstation`, `nintendo`, `steamdeck` |

Keys are named by position on a US keyboard, so a script plays the same
under any layout. Pad buttons are named by position too: `South` is the
bottom face button whatever is printed on it.

A scripted gyroscope reading lasts one frame, so a steady turn takes one
line a frame. A run's frames are each 1/60 of a second.

Scripted input takes the same path as a player's, through that player's
bindings. A script that presses `Enter` triggers whatever action `Enter`
is bound to, which is what makes it a test of the game as played.

## Screenshots in a Real Window

A shot of a real window is copied on the frame it shows and saved a frame
or two later, once the GPU hands the pixels back. Waiting for them would
stall the frame. A shot still on its way when the window closes is saved
then, so a script that quits right after a shot keeps its picture.

| When | What to expect |
| --- | --- |
| A headless run | The file exists as soon as the frame is presented |
| A real window | The file appears a few frames later, or as the window closes |
| A step that reads a shot back | Leave a few frames between the shot and the read |

The frame that takes a shot is drawn into a target of the window's own and
copied to the screen, because the screen itself cannot be read. An app can
ask for every frame to be drawn that way, as [Surfaces](surfaces.md)
describes.

| Window format | Saved as |
| --- | --- |
| 8 bits a channel | An 8-bit PNG |
| 10 or 16 bits a channel | A 16-bit PNG, as the frame is encoded |
| Floating point (HDR) | A 16-bit PNG: brighter than white is clipped |

A PNG is always opaque.

## Checking Screenshots

A screenshot is a plain PNG, so any image tool can compare it with a known
good one. A small threshold absorbs driver differences in anti-aliasing:

```sh
magick compare -metric AE -fuzz 2% expected.png out/walked.png diff.png
```
