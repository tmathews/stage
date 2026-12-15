//! A further surface's pixels, read back from a real GPU without a window.
//!
//! These run in a process of their own because a headless window switches
//! the whole process to virtual time.

use stage::{Config, Draw, Engine, Filter, Fit, Stage, SurfaceDesc, Vfs, Window};

const CONFIG: Config<u8> = Config {
    title: "test",
    app_id: "stage.test.surfaces",
    window: (32, 32),
    fit: Fit::Window,
    width: 32.0,
    height: 32.0,
    clear: [0.0, 0.0, 0.0, 1.0],
    filter: Filter::Nearest,
    images: "images",
    audio: "audio",
    font: None,
    volume: 1.0,
    fallback_fonts: &[],
    bindings: |_| {},
    quit: &[],
};

/// Red behind, 8 by 4 pixels.
const SMALL: SurfaceDesc = SurfaceDesc {
    pixels: (8, 4),
    fit: Fit::Window,
    size: (8.0, 4.0),
    clear: [1.0, 0.0, 0.0, 1.0],
};

/// A headless window, or `None` to skip on a machine without Vulkan.
fn window(stage: &Stage<u8>) -> Option<Window> {
    match Window::headless(&CONFIG, stage, CONFIG.window) {
        Ok(w) => Some(w),
        Err(e) if std::env::var_os("STAGE_REQUIRE_GPU").is_some() => panic!("{e}"),
        Err(e) => {
            eprintln!("skipped: {e}");
            None
        }
    }
}

#[test]
fn a_surfaces_pixels_come_back_a_few_frames_behind() {
    let mut stage = Stage::new(&CONFIG, Vfs::new(), false);
    let Some(mut window) = window(&stage) else {
        return;
    };
    let small = window.add_surface(SMALL, &mut stage).unwrap();
    window.read_surface(small, true);
    assert!(window.pixels(small).is_none(), "pixels before any frame");

    // A blue pixel in its corner, drawn fresh each frame.
    let frame = |window: &mut Window, stage: &mut Stage<u8>| {
        stage.clear_draws();
        stage.surface(small);
        stage.draw(Draw::Rect {
            x: 0.0,
            y: 0.0,
            w: 1.0,
            h: 1.0,
            color: 0x0000FF,
            alpha: 1.0,
            radius: 0.0,
        });
        window.present(stage).unwrap();
    };
    let mut last = 0;
    for _ in 0..8 {
        frame(&mut window, &mut stage);
        if let Some(p) = window.pixels(small) {
            assert!(p.frame >= last, "the pixels went back in time");
            last = p.frame;
        }
    }
    let p = window.pixels(small).expect("no pixels after eight frames");
    assert_eq!((p.width, p.height), (8, 4));
    assert_eq!(p.rgba.len(), 8 * 4 * 4);
    assert_eq!(p.rgba[..4], [0, 0, 255, 255], "the corner is not blue");
    assert_eq!(p.rgba[4..8], [255, 0, 0, 255], "red did not come first");
    assert!(p.frame + 4 > window.frames(), "the pixels are stale");

    // Turned off, nothing more comes; on again, it starts afresh.
    window.read_surface(small, false);
    frame(&mut window, &mut stage);
    assert!(window.pixels(small).is_none());
    window.read_surface(small, true);
    for _ in 0..4 {
        frame(&mut window, &mut stage);
    }
    assert!(window.pixels(small).is_some());
}
