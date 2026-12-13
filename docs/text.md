# Text

Stage draws text as labels and measures a label exactly as it will draw,
so menus and dialogs can be laid out around their text.

```rust
let brush = engine.font("fonts/brush.ttf")?;
let mut title = Label::new("Jisho Warrior", 480.0, 40.0, 48.0, 0x7B241C);
title.font = Some(brush);
title.align = Align::Center;
let layout = engine.measure(&title);
engine.draw(Draw::Label(title));
```

That loads a font, measures a centred title in it, and draws it. The
layout gives the title's box, its lines, and where each character falls.

| Term | Meaning |
| --- | --- |
| Baseline | The line letters sit on; descenders hang below it |
| Ascent, descent | How far a font's letters reach above and below the baseline |
| Tracking | Space added between every pair of characters |
| Ink | The pixels glyphs actually cover, tighter than their line's space |
| Readings | Small text over part of a label: furigana over kanji |
| Fallback font | A font tried for characters the label's font lacks |

## Fonts

A label draws in the app's font unless it names one loaded with `font`.
The app's font is the config's, or Stage's own bold face. Characters a font
lacks come from Stage's regular face, then the config's fallback fonts,
then the system's (CJK, emoji).

Line spacing and the baseline come from the label's own font, so a face
with tall letters gets the room it needs.

## Labels

| Field | Use |
| --- | --- |
| `wrap` | Break lines longer than a width: between words, or any two CJK characters |
| `fit` | Shrink until the text fits a box, wrapping at its width |
| `reveal` | Show this many characters, the last fading in: typewriter text |
| `ruby` | Readings over byte ranges of the text |
| `spacing` | Line spacing, as a multiple of the font's |
| `tracking` | Space between characters, as a fraction of the size |
| `stretch` | Glyphs wider (above 1) or narrower, heights unchanged |

Tracking is a fraction of the size so it scales with the text: a heading
and its shrunk-to-fit copy keep the same look. It isn't added after the
last character, so centred text stays centred.

## Measuring

`measure` lays a label out with the same code that draws it. Anything
drawn from its numbers (a highlight, a caret, a box) lines up with the
text, at any size, wrap or fit.

| Gives | Use |
| --- | --- |
| Size | The size drawn at, after fitting |
| Bounds | The lines' space, readings included: for laying out round the text |
| Ink | Where glyphs fall: for centring text by how it looks |
| Lines | Each line's bytes, left edge, top and baseline |
| Caret | Where a caret goes before a byte |
| Index at | The byte nearest a point: a click in a text field |
| Rectangles | Boxes round a byte range, one per line: underlines and highlights |

`font_metrics` gives a font's ascent, descent, line height, cap height and
x height at a size, for placing text without a label.

Measuring needs no window, so an app can lay out its menus at startup and
tests can check layouts headless.

> [!NOTE]
> Fallback fonts from the system arrive in the background after the
> window opens. Until then CJK measures at the width of missing-glyph
> boxes, so lay out CJK text each frame, or ship its font as a fallback in
> the config.

## Sharpness and Spacing

Letters are drawn on whole screen pixels, since a bitmap drawn between
pixels blurs. Rounding each letter's place on its own would move each by up
to half a pixel, and at small sizes the gaps between letters would visibly
vary. So text under 32 screen pixels is drawn from copies of each letter
shifted by quarters of a pixel, made the first time each is needed. Each
letter lands within an eighth of a pixel of where the font puts it, and
stays sharp.

The copies share the glyph atlas, a fixed 1024 by 1024 texture. They fill
it sooner but take no more memory. Larger text rounds to whole pixels,
where half a pixel is too small to see against the letters.
