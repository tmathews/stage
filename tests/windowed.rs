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

/// Held by each test while it runs. Two windows presenting at once from
/// two threads, each on a connection of its own, crash inside some GPU
/// drivers, and no app does that.
static ONE_AT_A_TIME: std::sync::Mutex<()> = std::sync::Mutex::new(());

fn alone() -> std::sync::MutexGuard<'static, ()> {
    ONE_AT_A_TIME.lock().unwrap_or_else(|p| p.into_inner())
}

const RED: [u8; 4] = [255, 0, 0, 255];
const BLUE: [u8; 4] = [0, 0, 255, 255];

#[test]
#[ignore = "opens a window; needs a Wayland compositor"]
fn windowed_frames_hand_back_the_pixels_of_the_frame_they_name() {
    let _alone = alone();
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

#[test]
#[ignore = "opens windows; needs a Wayland compositor"]
fn windowed_surface_with_a_window_of_its_own_is_removed() {
    let _alone = alone();
    let mut stage = Stage::new(&CONFIG, Vfs::new(), false);
    let mut window = Window::open(&CONFIG, &stage).expect("no window");
    window.run_hidden = true;
    let desc = SurfaceDesc {
        pixels: (120, 90),
        size: (120.0, 90.0),
        ..SMALL
    };
    let second = window
        .add_window("Stage windowed removal test", desc, &mut stage)
        .unwrap();
    let kept = window.add_surface(SMALL, &mut stage).unwrap();
    window.read_surface(kept, true);

    // The main window shows the second, which has a rectangle of its own.
    let frames = |window: &mut Window, stage: &mut Stage<u8>| {
        for _ in 0..20 {
            assert!(window.poll(stage), "the window closed");
            stage.clear_draws();
            stage.draw(Draw::Picture {
                surface: second,
                x: 0.0,
                y: 0.0,
                w: 80.0,
                h: 60.0,
                alpha: 1.0,
            });
            stage.surface(second);
            stage.draw(Draw::Rect {
                x: 10.0,
                y: 10.0,
                w: 40.0,
                h: 40.0,
                color: 0x00FF00,
                alpha: 1.0,
                radius: 0.0,
            });
            window.present(stage).unwrap();
        }
    };
    frames(&mut window, &mut stage);
    assert!(window.surface_open(second));

    window.remove_surface(second, &mut stage);
    assert!(!window.surface_open(second));
    assert_eq!(stage.surface_size(second), None);
    // The same draws go on, to no effect, and the rest carries on.
    frames(&mut window, &mut stage);
    let p = window.pixels(kept).expect("the other surface stopped");
    assert!(p.frame >= 20, "the pixels are from before the removal");
    assert_eq!(p.rgba[..4], RED);
}

/// A blue window with a red square in its top left corner, for `frames`
/// frames, playing `script`.
fn shots(own_frame: bool, script: &str, frames: usize) {
    let mut stage = Stage::new(&CONFIG, Vfs::new(), false);
    let mut window = Window::open(&CONFIG, &stage).expect("no window");
    window.run_hidden = true;
    window.set_own_frame(own_frame);
    window.play(stage::input::Script::parse(script).unwrap());
    for _ in 0..frames {
        assert!(window.poll(&mut stage), "the window closed");
        stage.clear_draws();
        let (w, h) = stage.size();
        let rect = |x, y, w, h, color| Draw::Rect {
            x,
            y,
            w,
            h,
            color,
            alpha: 1.0,
            radius: 0.0,
        };
        stage.draw(rect(0.0, 0.0, w, h, 0x0000FF));
        stage.draw(rect(0.0, 0.0, w / 4.0, h / 4.0, 0xFF0000));
        window.present(&stage).unwrap();
    }
}

/// Check a saved picture of that window, and remove it.
fn check_shot(path: &std::path::Path) {
    let shot = image::open(path)
        .unwrap_or_else(|e| panic!("{}: {e}", path.display()))
        .to_rgba8();
    let (w, h) = shot.dimensions();
    assert!(
        w >= 160 && h >= 120,
        "a {w}x{h} picture of a 160x120 window"
    );
    assert_eq!(shot.get_pixel(w / 8, h / 8).0, RED, "the corner");
    assert_eq!(shot.get_pixel(w / 2, h / 2).0, BLUE, "the middle");
    assert_eq!(shot.get_pixel(w - 2, h - 2).0, BLUE, "the far corner");
    std::fs::remove_file(path).unwrap();
}

#[test]
#[ignore = "opens windows; needs a Wayland compositor"]
fn windowed_pictures_of_the_window_ride_the_frame_they_show() {
    let _alone = alone();
    let dir = std::env::temp_dir().join(format!("stage-windowed-{}", std::process::id()));
    let at = |name: &str| dir.join(name);
    let script = |names: &[(u32, &str)]| -> String {
        let line = |(frame, name): &(u32, &str)| format!("{frame} shot {}\n", at(name).display());
        names.iter().map(line).collect()
    };

    // Drawing straight to the screen: each picture's frame alone goes by
    // way of a target, with frames straight to the screen between them.
    shots(
        false,
        &script(&[(2, "a.png"), (3, "b.png"), (20, "c.png")]),
        30,
    );
    for name in ["a.png", "b.png", "c.png"] {
        check_shot(&at(name));
    }

    // Every frame in a target of its own.
    shots(true, &script(&[(2, "d.png"), (10, "e.png")]), 20);
    check_shot(&at("d.png"));
    check_shot(&at("e.png"));

    // A picture taken on the last frame is saved as the window closes.
    shots(false, &script(&[(4, "f.png")]), 5);
    check_shot(&at("f.png"));
    shots(true, &script(&[(4, "g.png")]), 5);
    check_shot(&at("g.png"));
    std::fs::remove_dir(&dir).unwrap();
}
