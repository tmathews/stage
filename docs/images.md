# Images

Stage loads images in the background and moves them onto the GPU without
holding up a frame, so art can stream in during play or behind a loading
screen without a hitch.

```rust
let shrine = engine.preload("shrine.png");
// Each frame of the loading screen:
let (ready, total) = engine.loading();
if ready == total {
    // Everything asked for can draw.
}
```

That queues an image to load in the background and shows when a loading
screen can end. An image draws as nothing until it's ready.

| Term | Meaning |
| --- | --- |
| Premultiplied | Colour already multiplied by its alpha, which blends correctly |
| Mipmaps | Smaller copies of an image, so it stays smooth drawn small |
| BC7 | A GPU texture format a quarter the size of plain RGBA |
| KTX2 | A file format holding GPU textures and their mipmaps |
| Staging memory | Memory the CPU fills and the GPU copies a texture from |

## Loading Now or in the Background

`image` loads on the spot and the image draws in the same frame, which
suits a small game's few images at startup. A large image loaded this way
costs that frame its decode and upload.

`preload` queues the image for worker threads, which suits everything else.
Asking for an image already queued with `image` waits for it, so a
background load can be turned into a must-have one.

Each call loads a name once per set of options. Loading one file two ways,
such as with and without mipmaps, gives two images.

## Pixels the App Makes

An app that reads a format Stage doesn't decode, such as a sprite editor's
own files, decodes it itself and hands Stage the pixels:

```rust
let bitmap = Bitmap::rgba(width, height, pixels, Alpha::Straight)?;
let hero = engine.insert_image("chars/hero.aseprite", bitmap, ImageOptions::default());
```

That adds an image under a name, which `image` then finds. It uploads
before the next frame draws, as one loaded with `image` does.

When the file changes while the app runs, `replace_image` gives the image
new pixels and keeps its handle. Everything drawing it shows the new
pixels from the next frame, at the new size if it changed. Inserting under
a name already in use replaces that image the same way.

Stage keeps a copy of pixels an app made. There is no file to read them
from again when the window moves to another GPU.

### Planes

Some pixels aren't colour. Video stores brightness in one plane and its two
colour channels in another, and a material turns them into colour as it
draws:

```rust
let luma = Bitmap::plane(width, height, PlaneFormat::R8, y)?;
let chroma = Bitmap::plane(width / 2, height / 2, PlaneFormat::Rg8, uv)?;
```

That makes a one-channel and a two-channel image, which a material samples
as they are, a missing channel reading as 0.

| Format | Each Pixel |
| --- | --- |
| R8, Rg8 | One or two channels of a byte |
| R16, Rg16 | One or two channels of 16 bits, native-endian, for 10-bit video and deeper |

A plane has no alpha, so it is never premultiplied and keeps no mask. Its
copy for a change of GPU shares the app's bytes rather than copying them,
since video replaces its planes every frame.

## Why Loading Doesn't Hitch

Every step that takes time runs off the main thread:

| Step | Where it runs |
| --- | --- |
| Reading and decoding | Worker threads, up to four, leaving a core for the game |
| Making the texture and filling staging memory | An upload thread |
| Recording and submitting the copy | The main thread, without waiting |

Submitting takes microseconds, against 8 to 17 ms per 4K image when the
main thread did the upload and waited for it.

Two costs outside the main thread still showed up as late frames, so they
are kept small:

| Cost | Kept small by |
| --- | --- |
| Allocating staging memory takes a driver lock the main thread then waits on (5 to 13 ms on NVIDIA) | One 128 MB staging ring made at startup and reused |
| The GPU copies a few GB a second, so a whole 4K image delays its frame's present by 10 to 20 ms | Copying in bands of rows, about 8 MB a frame |

An image draws once its last band is in, so a large one arrives over a
handful of frames. An image larger than the ring gets staging memory of
its own, the one case that still allocates.

Decoded pixels count against a 64 MB budget until their upload finishes.
When uploads fall behind, decoding waits rather than filling memory with
images. An image larger than the whole budget still loads once the others
have gone.

After upload the decoded pixels are let go, so a game's art isn't held in
memory twice. Moving to another GPU loads every image again from its file, or from
the copy of pixels the app made.

> [!NOTE]
> Ready means drawable. Loading progress and image sizes only count an
> image once its last band is submitted, not when it has decoded. An image
> that uploads before the next frame draws has its size as soon as it has
> pixels, since it is drawable by the time anything draws it.

## Options

`image_with` and `preload_with` take options:

| Option | Default | Use |
| --- | --- | --- |
| Alpha | Straight | Premultiplied for art exported that way (a Spine page with `pma: true`) |
| Mipmaps | Off | On for art drawn well below its size; costs a third more GPU memory |
| Filter | The app's | Nearest for pixel art in an otherwise smooth game, or the reverse |
| Mask | None | A size, to keep the image's alpha at that size on its long side |

## Alpha Masks

A game tracing an outline around art, or testing a point against its
shape, needs the image's alpha after its pixels are let go. The mask option
keeps a reduced copy, made on the worker that decodes the image, so the
full image is never held for it. `image_mask` gives it once the image has
decoded, and freeing the image drops it.

Each value is the average alpha of the pixels it covers. A BC7 texture's
mask is decoded from its smallest mip level still at least the mask's
size.

## Compressed Textures

A KTX2 file of BC7 blocks loads as it is: no decoding, and a quarter of the
memory and upload of a PNG. Stage reads one plain 2D image with its mip
levels, and no supercompression on top of BC7.

> [!IMPORTANT]
> Store BC7 colour premultiplied. Compressed blocks can't be premultiplied
> on load, so the alpha option doesn't apply, and the mip levels are the
> ones the file holds.

A device that can't sample BC7 decodes the largest level on the upload
thread and builds the smaller levels itself. Desktop GPUs and the Steam
Deck all sample BC7.

## Freeing

`free_image` lets an image go at any stage. One still queued or decoding
is dropped when a worker reaches it, and one mid-upload when its copy
returns. A texture a frame in flight may still sample is destroyed a few
frames later. The freed image draws as nothing, and loading its name again
gives a new image.

Freeing a scene's images when leaving it keeps memory flat over a long
session.

## Measuring

`image_stats` gives running totals of read, decode and upload time, and of
time decoding spent waiting on the budget. Taking the totals before a
loading screen and subtracting them after times that screen:

```rust
let start = engine.image_stats();
// ...the loading screen runs...
let spent = engine.image_stats().since(&start);
```

Time waiting on the budget means uploads fell behind decoding.
