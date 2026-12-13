# Stage

Stage is a small toolset for Rust applications on Linux. It opens a Wayland
window and draws with Vulkan, and gives an app 2D drawing, text, images,
sound, keyboard and mouse input, and frame timing. The app owns its main
loop and calls Stage from it.

It suits games and other apps alike. It is experimental: Linux only for now,
its API may still change, and it isn't on crates.io yet. It needs a Wayland
compositor and a Vulkan 1.3 driver.

The example opens a window with a box that the arrow keys move:

```sh
cargo run --example hello
```
