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
| Further surface | One the app added: offscreen, or a window of its own |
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
| Post effects | The surface they were set for: each has its own, and none by default |
| The status line | The window only, so it never reaches a streamed view |

A surface has its own space in app pixels, so each is laid out to its own
shape. A further surface fits the app's pixels the way a window does:
letterboxed at a fixed resolution, or one app pixel to each of its pixels.

Text stays sharp on every surface. Each draws its letters at its own scale,
whatever the display's is.

## Showing One Surface in Another

A picture draws a further surface into a box on another surface, as it looks
this same frame. Further surfaces are drawn first each frame for that reason.

A picture is a draw of its own, not an image. An image lives in the atlas
and keeps its pixels, while a surface's picture is redrawn every frame and
rebuilt when the surface changes size, so it cannot yet stand in wherever an
image can.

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

## A Window of Its Own

A further surface can be a second window, for a second screen on the same
machine. It is drawn like any other further surface, and its window then
shows that picture.

| A Further Window | Behaviour |
| --- | --- |
| Keyboard, pointer and pads | Shared with the main window: the same seat drives both |
| Size and scale | Follow the window as the desktop changes them |
| Closed by the user | The surface stays, and is no longer seen; the app can ask whether it is open |
| Hidden or covered | Misses frames, so it never holds up the main window |
| In a headless run | An offscreen surface, so scripts and screenshots work the same |

Showing the picture is a plain copy, with no drawing of its own. That is
what lets a second window share the main window's frame without each
waiting on the other.

> [!NOTE]
> One frame that presented to every window would save the copy. It would
> also make each window wait for the slowest, and a covered window is
> given no frames at all, so the main window would stall behind it. The
> copy was chosen to keep the windows independent.

## The Window's Own Frame

By default the window's last pass draws straight to the screen, which is
the cheapest way to show a frame. The screen cannot be read back, so a
picture of the window needs the frame somewhere it can be.

A window can be told to draw every frame into a target of its own and copy
that to the screen. It is off by default.

| | Straight to the Screen | A Target of Its Own |
| --- | --- | --- |
| Cost each frame | None | One copy of the window |
| A picture of the window | That one frame is drawn by way of a target | Copied from the target, like any frame |
| Suits | Most games | Apps that take pictures often |

Either way a picture rides the frame it shows: nothing waits for the GPU,
and nothing is drawn twice.

> [!NOTE]
> A display that cannot take copies into its window keeps drawing straight
> to the screen whatever is asked. A picture there waits for the GPU and
> draws the frame a second time.

## Removing a Surface

A further surface that is no longer needed can be removed, such as a
second screen's view when a level without one starts. Its targets are
freed, and a window of its own is taken off the screen.

| After Removal | Behaviour |
| --- | --- |
| Draws and scenes sent to it | Do nothing |
| Its picture in another surface | Shows nothing |
| Its size, pixels and whether it is open | Answer as for a surface that isn't there |
| Its id | Never given to a later surface, so a stale one stays harmless |

Removal waits for the GPU to finish the frames in flight, as a resize
does. It suits a change of scene, not every frame. The window itself
cannot be removed.

## Input on a Further Surface

Every pointer says which surface it is on, and its position is in that
surface's own app pixels. A press in a further window, or a finger on it,
therefore reads like one on the main window, on a different surface.

A surface drawn offscreen has no pointer of its own. An app that shows one
as a picture maps a press on the picture into the surface's pixels: the
position inside the box, as a fraction, times the surface's size. The
example does this.

Input from the device that shows a streamed surface arrives however the app
receives it, and is applied like any other input event, so a remote pad or
touch reads the same as a local one.

## Known Limits

| Limit | Workaround |
| --- | --- |
| A picture is only a box with an alpha: a surface cannot be a sprite, a material's texture or a model's | Draw the view straight onto the surface that needs it |
| Each further window costs a copy of its whole surface every frame | Keep a second window's surface no larger than it is shown |
| A further window is paced by the main window's display, not its own | Put the main window on the faster display |
| Readback copies through main memory | Fine for a stream at modest size; a large one costs a copy each frame |
| A further window cannot be made fullscreen or given a cursor shape of its own | Use the main window for what needs them |
| A further window on a display that cannot take copies shows nothing | Its surface still draws; show it as a picture |
| Touch on a further window and a move between GPUs are checked by tests and reading, not yet on hardware | Report what misbehaves |
