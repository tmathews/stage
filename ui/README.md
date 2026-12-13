# Stage UI

An editor UI toolkit for Stage games, for the tools a game builds beside
itself: level editors, tuning panels, debug views. A game adds it as its
own dependency next to Stage.

```sh
cargo run -p stage-ui --example mock
```

That opens a still editor with every widget in each of its states, for
tuning the look. The `-` and `=` keys change the UI scale.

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

## Typeface

It embeds Inter, which is clear at small sizes. Its licence, the SIL Open
Font License, is in the assets folder beside it.
