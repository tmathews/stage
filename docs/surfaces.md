# Surfaces

A frame can be drawn to more than one place. The window is one surface, and
an app can add others: a second screen, a view sent across a network, or a
picture shown inside the window.

```sh
cargo run --example surfaces
```

That draws a scene in the window and the same scene from above on a second
surface, shown in the window's corner.

| Term | Meaning |
| --- | --- |
| Surface | Somewhere a frame is drawn, with its own size and fit |
| Main surface | The window, where draws go unless told otherwise |
| Further surface | One the app added, drawn offscreen each frame |
| Picture | A further surface shown inside another surface |
| Readback | A further surface's pixels, handed back to the app |

## Why Surfaces

Games draw to two places more often than it seems: a handheld with a second
screen, a spectator view streamed to another device, a rear-view mirror, a
map. Each needs its own size, its own camera and its own 2D, yet all come
from one game state in one frame.

Drawing them in one frame is what keeps them in step. A second view that
lagged the first by a frame would show a different moment.

## Drawing to a Surface

Each frame starts on the window. Naming another surface moves every draw
that follows, 2D and 3D, onto it, until another is named or the frame ends.

| What | Belongs To |
| --- | --- |
| 2D draws | The surface set when each was made |
| A 3D scene, with the models drawn in it | The surface set when the scene was started |
| An open group, camera or clip | The surface it was opened on, and it ends when the draws move away |
| Post effects and the status line | The window only |

A surface has its own space in app pixels, so each is laid out to its own
shape. A further surface fits the app's pixels the way a window does:
letterboxed at a fixed resolution, or one app pixel to each of its pixels.

Text stays sharp on every surface. Each draws its letters at its own scale,
whatever the display's is.

## Showing One Surface in Another

A picture draws a further surface into a box on another surface, as it looks
this same frame. Further surfaces are drawn first each frame for that reason.

| Limit | Why |
| --- | --- |
| A surface cannot show itself | It would sample what it is drawing |
| The window cannot be shown | It goes to the screen, which cannot be sampled |

## Reading Pixels Back

An app that sends a surface elsewhere asks for its pixels. They arrive as
rows of red, green, blue and alpha, with the frame they show.

> [!IMPORTANT]
> The pixels trail the frame being drawn by a few frames. Waiting for the
> GPU to finish the current frame would stall it, so each frame's copy is
> collected only once that work is known to be done. A sender should pair
> the pixels with their frame number, not with the latest game state.

Reading back is off until asked, because every frame then copies the surface.

## Input on a Further Surface

A further surface is drawn offscreen, so no pointer lands on it by itself.
An app that shows one as a picture maps a press on the picture into the
surface's own pixels: the position inside the box, as a fraction, times the
surface's size. The example does this.

Input from the device that shows a streamed surface arrives however the app
receives it, and is applied like any other input event, so a remote pad or
touch reads the same as a local one.

## Known Limits

| Limit | Workaround |
| --- | --- |
| A further surface is offscreen: there is no second window yet | Show it as a picture, or send its pixels to another device |
| Post effects apply to the window only | Draw a further surface's effect as a group with a material |
| Readback copies through main memory | Fine for a stream at modest size; a large one costs a copy each frame |
