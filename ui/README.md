# Stage UI

An editor UI toolkit for Stage games, for the tools a game builds beside
itself: level editors, tuning panels, debug views. A game adds it as its
own dependency next to Stage.

```sh
cargo run -p stage-ui --example editor
```

That opens an editor tiled into a viewport, a log, and properties that
move, turn, size and colour a box in the viewport. Dragging the gaps
between areas resizes them, and the `-` and `=` keys change the UI scale.

| Example | Shows |
| --- | --- |
| `editor` | Every widget responding, laid out in folding panels |
| `mock` | Every widget in each of its states, still, for tuning the look |

## How It's Used

Each frame, the game calls widgets in the order they appear, and each call
draws its widget and returns what changed. What must last between frames,
such as a drag or text being typed, is kept by the interface itself.

```rust
let mut f = ui.frame(&mut stage);
f.begin_region(sidebar);
if f.begin_panel("Material") {
    f.slider("Roughness", &mut roughness, 0.0, 1.0);
    f.text("Name", &mut name);
    f.end_panel();
}
f.end_region();
f.finish();
```

That draws a folding panel with a slider and a text field, editing the
game's own values in place.

| Widget | How It's Used |
| --- | --- |
| Number | Dragged sideways, typed after a click, stepped by its end arrows |
| Slider | A number within limits, shown as a filled bar |
| Text | Typed into after a click; Enter or a click elsewhere confirms it |
| Menu | Opens a list on press; a release over a choice picks it |
| Choice | Joined toggles, one of which is on |
| Colour | A swatch; a click opens a picker of shades, hues and a hex field |
| Tabs | Icons down an area's side, choosing what the area shows |
| Icon toggle | An icon that's on or off, such as whether a thing shows |

## Areas

An editor tiles the window into areas rather than floating windows that
hide each other. The game keeps a tree of splits, each dividing its box
side by side or one above the other, and the user drags the gaps between
areas to move the splits. Keeping the tree in the game lets the layout be
saved with its settings.

```rust
let mut f = ui.frame(&mut stage);
let boxes = f.areas(&mut areas, screen);
let body = f.area("Properties", boxes[1]);
f.begin_scroll("properties", body);
// Panels and widgets, as above.
f.end_scroll();
f.finish();
```

That tiles the screen, draws an area with its header, and scrolls its
panels by the wheel or a scrollbar once they're taller than the area.
Widgets scrolled out of view don't respond, and menus and pickers open
over every area.

While a field is being typed into, `Ui::typing` is true, so a game can
leave the keyboard to it. `Frame::wants_input` says the same of the
pointer while it's over the interface.

> [!NOTE]
> Holding Shift drags a number finely, and Ctrl snaps it to its steps.

## Why It Exists

Immediate-mode toolkits such as Dear ImGui are quick to write against but
plain to look at. Stage UI keeps that way of writing code and takes its look
from Blender: dense rows of softly shaded widgets, joined into groups, in
folding panels inside tiled areas. The design and code are its own.

## Scaling

It draws in app pixels through Stage, under Stage's window fit. The UI
scale sizes everything, and every edge lands on a screen pixel, so
outlines stay one pixel wide at any UI scale on any display.

| Term | Meaning |
| --- | --- |
| UI scale | How large the interface is drawn, set by the desktop or the app |
| Pixel scale | Screen pixels per app pixel: the display's scale times the UI scale |
| Joined | Widgets sharing edges, with only the group's outer corners round |

## Typeface and Icons

It embeds Inter, which is clear at small sizes. Its licence, the SIL Open
Font License, is in the assets folder beside it.

Its icons are its own line drawings on a 16-pixel grid, kept as SVG in the
assets folder. Stage draws them at the size they're shown, so they stay
sharp at any UI scale. A game adds its own icons the same way and uses
them in tabs and toggles alongside the toolkit's.
