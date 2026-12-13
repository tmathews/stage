# Backstage

An editor and debug UI toolkit for Stage games, for the tools a game
builds beside itself: level editors, tuning panels, debug views. A game
adds it as its own dependency next to Stage.

It's named for where a theatre's crew works, out of the audience's sight:
it's for the people making the game, not a game's own menus and HUD.

```sh
cargo run -p backstage --example editor
```

That opens an editor tiled into a 3D viewport, a log, and properties that
move, turn, size and colour a box in the viewport. Dragging in the
viewport turns the camera round the box, and the wheel zooms. Dragging the gaps
between areas resizes them, the three dots on an area's header (or a
right click on it) change what it shows, split it or close it, and the
`-` and `=` keys change the UI scale. The layout is kept for the next run.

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
| Colour | A swatch; a click opens a picker of shades, hues, opacity and a hex field |
| Tabs | Icons down an area's side, choosing what the area shows |
| Icon toggle | An icon that's on or off, such as whether a thing shows |
| List | `list` and `wide_row` lay the next widgets across the whole width, with no label: files to pick, buttons under them |
| Toolbar | A column of tool icons floating over an editor's content, one chosen, groups joined, each with a tip |
| List box | Items in a sunken box, one chosen, with buttons to add, remove and reorder, and icon toggles at each item's end; a double click renames, and its grip makes it taller |
| Tree | Rows that open and close, indented, with a row's toggles at its right end |

## Areas

An editor tiles the window into areas rather than floating windows that
hide each other. The game keeps a tree of splits, each dividing its box
side by side or one above the other, and each area shows one of the
game's kinds of editor by its number. The user drags the gaps between
areas to move the splits. The three dots at a header's right, or a right
click anywhere on it, open a menu that changes what an area shows, splits
it in two or closes it into its neighbour.

`Frame::editor_area_buttons` adds short buttons to an area's header,
beside its dots, such as a zoom that a click resets.
`Frame::editor_area_controls` also puts icon buttons in the header's
middle, such as play and stop for a timeline.

An area also moves by dragging its header. Dropped on another area's
middle, the two change places. Dropped near one of another area's sides,
it takes that half of it. Dropped at the window's side, it runs the whole
length of that side. Where it would land is lit while it's dragged, and
Escape lets it go where it was. The tree
saves as a line of text, so the layout can be kept with the game's
settings.

```rust
let mut f = ui.frame(&mut stage);
for placed in f.areas(&mut areas, screen) {
    let body = f.editor_area(&mut areas, &placed, &["Viewport", "Properties"]);
    f.push_id(placed.index);
    match placed.kind {
        0 => draw_viewport(&mut f, body),
        _ => {
            f.begin_scroll("properties", body);
            // Panels and widgets, as above.
            f.end_scroll();
        }
    }
    f.pop_id();
}
f.finish();
```

That tiles the screen and draws each area with its header and editor.

An area can show Stage's 3D too. `Frame::editor_area_open` leaves its body
unpainted, the game gives that box to its scene as the viewport, and
`Frame::hold` reports drags and the wheel over it, for a camera to orbit
and zoom by. Each viewport can start a scene of its own, with its own
camera, so a split viewport shows the same things from two sides.
Properties scroll by the wheel or a scrollbar once they're taller than the
area. Widgets scrolled out of view don't respond, and menus and pickers
open over every area.

## Canvases

An area can also show something the game draws and edits itself, such as
a level being painted. `Frame::canvas` reports what the pointer does over
a box without holding it still, so a brush follows the pointer.

```rust
let c = f.canvas("map", body);
if c.pressed {
    start_stroke(c.x, c.y);
}
if c.pan_down {
    pan_by(c.swipe);
}
```

A press there keeps the pointer for the canvas until the button comes
up, wherever the pointer goes. It also gives the wheel, a touchpad's two
fingers and its pinch while over the box, and whether the right or middle
button holds a pan.

`Frame::reserve` gives the next stretch of a panel for the game to draw
in, such as a grid of pictures. It scrolls with the widgets around it,
and a canvas on each picture tells which one was clicked.

## Menu Bar

A bar of menus runs across an editor's top, as desktop editors have.

```rust
f.begin_menu_bar(bar);
if f.begin_menu("File") {
    if f.menu_item("Save", "Ctrl+S", dirty) {
        save();
    }
    f.menu_separator();
    if f.begin_submenu("Open") {
        for name in &recent {
            if f.menu_item(name, "", true) {
                open(name);
            }
        }
        f.end_menu();
    }
    f.end_menu();
}
f.end_menu_bar();
```

That draws a File menu with a save that's greyed until there's something
to save, a line, and a submenu of recent files. A click on a title opens
its menu, and while one is open, moving along the bar switches between
them. Submenus open on hover. A pick, a click elsewhere or Escape closes
them. `menu_check` adds an entry ticked while a setting is on, and passing
whether each of several entries is the chosen one makes them a choice.

The shortcuts shown are labels: the game handles the keys itself.

## Text and the Pointer

Text fields choose part of their text with Shift or a drag of the pointer,
and copy, cut and paste through the desktop's clipboard with Ctrl and C,
X or V. A field narrower than its text scrolls to keep the caret in view.

A number dragged sideways holds the pointer still and hidden, so the drag
goes as far as the mouse does. The cursor shows a bar over text and arrows
over the gaps between areas. These need Stage's window to support them,
which its Linux backend does when the desktop offers them.

While a field is being typed into, `Ui::typing` is true, so a game can
leave the keyboard to it. `Frame::wants_input` says the same of the
pointer while it's over the interface.

> [!NOTE]
> Holding Shift drags a number finely, and Ctrl snaps it to its steps.

## Why It Exists

Immediate-mode toolkits such as Dear ImGui are quick to write against but
plain to look at. Backstage keeps that way of writing code and takes its look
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
