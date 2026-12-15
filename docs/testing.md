# Testing

Stage's tests run with Cargo, and most need nothing installed beyond Rust:

```sh
cargo test
```

Some tests need a GPU or particular fonts. On a machine without them they
pass by skipping, so a laptop without a CJK font isn't a failure. On a
machine set up to run everything, variables turn those skips into failures,
so a missing driver or font can't pass unnoticed.

| Variable | Effect |
| --- | --- |
| `STAGE_REQUIRE_GPU` | A test needing Vulkan fails instead of skipping |
| `STAGE_REQUIRE_FONTS` | A test needing CJK, emoji or other system fonts fails |

These are variables rather than flags because `cargo test` has no way to
pass flags of its own to the tests.

## Tests on Local Models

Two model tests read real glTF files, which aren't in the repository. They
are ignored unless asked for, with the files named by variables:

```sh
STAGE_TEST_GLB=character.glb STAGE_TEST_CLIP_GLB=clips.glb \
  cargo test -- --ignored real_
```

| Variable | Holds |
| --- | --- |
| `STAGE_TEST_GLB` | A skinned model with morph targets |
| `STAGE_TEST_CLIP_GLB` | Animation clips whose bone names match it |

## Tests in a Real Window

One test opens a window and reads a surface back from the frames it
presents. It is ignored unless asked for, because it needs a Wayland
compositor and puts a window on the screen for a moment:

```sh
cargo test --test windowed -- --ignored
```

Headless tests cannot stand in for it. A headless frame is waited for, so
its pixels are ready at once, while a presented frame hands its pixels
back a frame or two later.

## Seeing a Change

Tests check behaviour; screenshots check how it looks. Any example runs
headless from a script and saves frames, as
[Automated Runs](automated-runs.md) describes.
