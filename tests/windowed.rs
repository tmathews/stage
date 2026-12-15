//! A further surface's pixels, read back from frames a real window presents.
//!
//! A frame that presents is never waited for, so its readback is ready
//! only once a later frame comes round to its slot. Headless frames are
//! waited for and cannot show that, which is why this opens a window. It
//! is ignored unless asked for, since it needs a compositor and puts a
//! window on the screen.

use stage::{Config, Draw, Engine, Filter, Fit, Stage, SurfaceDesc, Vfs, Window};

const CONFIG: Config<u8> = Config {
    title: "Stage windowed readback test",
    app_id: "stage.test.windowed",
    window: (160, 120),
    fit: Fit::Window,
    width: 160.0,
    height: 120.0,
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

const RED: [u8; 4] = [255, 0, 0, 255];
const BLUE: [u8; 4] = [0, 0, 255, 255];

#[test]
#[ignore = "opens a window; needs a Wayland compositor"]
fn windowed_frames_hand_back_the_pixels_of_the_frame_they_name() {
    let mut stage = Stage::new(&CONFIG, Vfs::new(), false);
    let mut window = Window::open(&CONFIG, &stage).expect("no window");
    // A test must not wait on someone uncovering its window.
    window.run_hidden = true;
    let small = window.add_surface(SMALL, &mut stage).unwrap();
    window.read_surface(small, true);

    // One blue pixel on the top row, a column further along each frame, so
    // the pixels say which frame they were copied from.
    let column = |frame: u64| (frame % 8) as usize;
    let frame = |window: &mut Window, stage: &mut Stage<u8>| {
        assert!(window.poll(stage), "the window closed");
        stage.clear_draws();
        stage.surface(small);
        stage.draw(Draw::Rect {
            x: column(window.frames()) as f32,
            y: 0.0,
            w: 1.0,
            h: 1.0,
            color: 0x0000FF,
            alpha: 1.0,
            radius: 0.0,
        });
        window.present(stage).unwrap();
    };

    frame(&mut window, &mut stage);
    assert!(
        window.pixels(small).is_none(),
        "pixels before their frame could have been collected"
    );

    let mut seen = Vec::new();
    for _ in 0..60 {
        frame(&mut window, &mut stage);
        let Some(p) = window.pixels(small) else {
            continue;
        };
        assert_eq!((p.width, p.height), (8, 4));
        assert_eq!(p.rgba.len(), 8 * 4 * 4);
        for x in 0..8 {
            let want = if x == column(p.frame) { BLUE } else { RED };
            assert_eq!(p.rgba[x * 4..][..4], want, "frame {}, column {x}", p.frame);
        }
        assert_eq!(p.rgba[8 * 4..][..4], RED, "the second row is not clear");
        assert!(p.frame < window.frames(), "pixels from a frame not drawn");
        assert!(p.frame + 4 > window.frames(), "the pixels are stale");
        if seen.last() != Some(&p.frame) {
            assert!(seen.last() < Some(&p.frame), "the pixels went back in time");
            seen.push(p.frame);
        }
    }
    // Two copies finishing between frames leave only the newer, so not
    // every frame is seen, but most are.
    assert!(
        seen.len() >= 30,
        "only {} of 60 frames came back: {seen:?}",
        seen.len()
    );

    // Turned off, what is on its way is given up; on again, it starts afresh.
    window.read_surface(small, false);
    frame(&mut window, &mut stage);
    assert!(window.pixels(small).is_none());
    window.read_surface(small, true);
    for _ in 0..4 {
        frame(&mut window, &mut stage);
    }
    assert!(window.pixels(small).is_some());
}
