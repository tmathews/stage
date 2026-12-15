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

/// The pixel at (x, y) of a surface's pixels.
fn pixel(p: &stage::SurfacePixels<'_>, x: usize, y: usize) -> [u8; 4] {
    let at = (y * p.width as usize + x) * 4;
    p.rgba[at..at + 4].try_into().unwrap()
}

#[test]
fn a_removed_surface_draws_nothing_and_keeps_the_others_ids() {
    let mut stage = Stage::new(&CONFIG, Vfs::new(), false);
    let Some(mut window) = window(&stage) else {
        return;
    };
    let first = window.add_surface(SMALL, &mut stage).unwrap();
    let second = window.add_surface(SMALL, &mut stage).unwrap();
    window.read_surface(first, true);
    window.read_surface(second, true);

    // Blue on the first; the second shows the first over its left half.
    let frames = |window: &mut Window, stage: &mut Stage<u8>, n: usize| {
        for _ in 0..n {
            stage.clear_draws();
            stage.surface(first);
            stage.draw(Draw::Rect {
                x: 0.0,
                y: 0.0,
                w: 8.0,
                h: 4.0,
                color: 0x0000FF,
                alpha: 1.0,
                radius: 0.0,
            });
            stage.surface(second);
            stage.draw(Draw::Picture {
                surface: first,
                x: 0.0,
                y: 0.0,
                w: 4.0,
                h: 4.0,
                alpha: 1.0,
            });
            window.present(stage).unwrap();
        }
    };
    frames(&mut window, &mut stage, 8);
    let p = window.pixels(second).expect("no pixels");
    assert_eq!(pixel(&p, 1, 1), [0, 0, 255, 255], "the first is not shown");
    assert_eq!(pixel(&p, 6, 1), [255, 0, 0, 255]);

    window.remove_surface(first, &mut stage);
    assert!(!window.surface_open(first));
    assert!(window.surface_open(second));
    assert_eq!(stage.surface_size(first), None);
    assert_eq!(stage.surface_size(second), Some((8.0, 4.0)));
    assert!(window.pixels(first).is_none());

    // The same draws: those for the first go nowhere, and its picture
    // shows nothing.
    frames(&mut window, &mut stage, 8);
    let p = window.pixels(second).expect("no pixels");
    assert!(p.frame >= 8, "the pixels are from before the removal");
    assert_eq!(pixel(&p, 1, 1), [255, 0, 0, 255], "a removed surface shows");
    assert!(window.pixels(first).is_none());

    // Removing again, or removing the window, does nothing; a new surface
    // takes a new id.
    window.remove_surface(first, &mut stage);
    window.remove_surface(stage::SurfaceId::MAIN, &mut stage);
    let third = window.add_surface(SMALL, &mut stage).unwrap();
    assert!(third != first && third != second);
    frames(&mut window, &mut stage, 2);
}

#[test]
fn a_freed_model_stops_drawing_and_its_id_stays_its_own() {
    use stage::camera::Camera;
    use stage::math::{Mat4, Vec3};
    use stage::model::{self, Material, Texture};
    use stage::scene::{self, Instance, Light, Scene3d};

    let mut stage = Stage::new(&CONFIG, Vfs::new(), false);
    let Some(mut window) = window(&stage) else {
        return;
    };
    let small = window.add_surface(SMALL, &mut stage).unwrap();
    window.read_surface(small, true);

    // A cube with a texture of its own, so freeing it frees one too.
    let textured = || {
        let mut cube = scene::solid(model::cube(1.0), [1.0; 4]);
        cube.textures.push(Texture {
            name: "green".into(),
            width: 1,
            height: 1,
            pixels: vec![0, 255, 0, 255],
            srgb: true,
            opaque: true,
            sampler: Default::default(),
        });
        cube.materials[0] = Material {
            base_color_texture: Some(0),
            ..cube.materials[0].clone()
        };
        cube
    };
    let frames = |window: &mut Window, stage: &mut Stage<u8>, draw: &[scene::ModelId]| {
        for _ in 0..8 {
            stage.clear_draws();
            stage.surface(small);
            stage.scene(Scene3d {
                camera: Camera::looking_at(Vec3::new(0.0, 0.0, 1.5), Vec3::ZERO),
                light: Light::default(),
                viewport: None,
            });
            for &id in draw {
                stage.draw3d(Instance::new(id, Mat4::IDENTITY));
            }
            window.present(stage).unwrap();
        }
    };
    const RED: [u8; 4] = [255, 0, 0, 255];
    let centre = |window: &Window| pixel(&window.pixels(small).expect("no pixels"), 4, 2);

    let cube = stage.add_model(textured());
    frames(&mut window, &mut stage, &[cube]);
    assert_ne!(centre(&window), RED, "the cube is not drawn");

    stage.free_model(cube);
    assert!(stage.model_data(cube).is_none());
    // Still asked for, and long enough for its GPU copy to be let go.
    frames(&mut window, &mut stage, &[cube]);
    assert_eq!(centre(&window), RED, "a freed model still draws");

    let next = stage.add_model(textured());
    assert_ne!(next, cube, "a freed model's id was given out again");
    frames(&mut window, &mut stage, &[cube, next]);
    assert_ne!(
        centre(&window),
        RED,
        "a model added after a free is not drawn"
    );
    stage.free_model(next);
    frames(&mut window, &mut stage, &[]);
}
