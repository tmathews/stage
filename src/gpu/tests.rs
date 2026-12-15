//! The GPU layer's features run on a headless device and read back. The
//! validation layer watches when it is installed, and each test ends by
//! checking that it raised no error.

use ash::vk;

use super::context::VALIDATION_ERRORS;
use super::upload::{self, BoxCopy, TextureDesc};
use super::{
    pipeline_layout, Blend, BlendTerm, Depth, Gfx, Pass, PipelineBuilder, Readback, Stencil,
    StencilFace, Target,
};

static VERT: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/fullscreen.vert.spv"));
static FILL: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/test_fill.frag.spv"));
static SAMPLE: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/test_sample.frag.spv"));

const RGBA: vk::Format = vk::Format::R8G8B8A8_UNORM;
const SIZE: vk::Extent2D = vk::Extent2D {
    width: 4,
    height: 4,
};
const WHOLE: vk::Rect2D = rect(0, 0, 4, 4);
const LEFT: vk::Rect2D = rect(0, 0, 2, 4);

const fn rect(x: i32, y: i32, width: u32, height: u32) -> vk::Rect2D {
    vk::Rect2D {
        offset: vk::Offset2D { x, y },
        extent: vk::Extent2D { width, height },
    }
}

/// A headless device, or `None` to skip on a machine without Vulkan.
fn gfx() -> Option<Gfx> {
    match Gfx::headless("stage-gpu-test") {
        Ok(g) => Some(g),
        Err(e) => {
            // STAGE_REQUIRE_GPU=1 turns the skip into a failure.
            assert!(
                std::env::var_os("STAGE_REQUIRE_GPU").is_none(),
                "no Vulkan device: {e}"
            );
            eprintln!("skipped, no Vulkan device: {e}");
            None
        }
    }
}

fn no_validation_errors() {
    let seen = VALIDATION_ERRORS.load(std::sync::atomic::Ordering::Relaxed);
    assert_eq!(seen, 0, "the validation layer reported errors");
}

/// A pipeline over the fullscreen triangle and the fill shader, finished by
/// `with`.
fn fill_pipeline(
    g: &Gfx,
    layout: vk::PipelineLayout,
    with: impl FnOnce(PipelineBuilder<'static>) -> PipelineBuilder<'static>,
) -> vk::Pipeline {
    with(PipelineBuilder::new(layout).vert(VERT).frag(FILL))
        .build(&g.device)
        .unwrap()
}

/// Bind `pipeline` to draw over `area` of the pass.
fn bind(p: &Pass<'_>, pipeline: vk::Pipeline, area: vk::Rect2D) {
    let viewport = vk::Viewport::default()
        .width(p.extent.width as f32)
        .height(p.extent.height as f32)
        .max_depth(1.0);
    unsafe {
        p.device.cmd_set_viewport(p.cmd, 0, &[viewport]);
        p.device.cmd_set_scissor(p.cmd, 0, &[area]);
        p.device
            .cmd_bind_pipeline(p.cmd, vk::PipelineBindPoint::GRAPHICS, pipeline);
    }
}

/// Draw the fullscreen triangle with `push` as the fragment shader's block.
fn draw<P: bytemuck::Pod>(p: &Pass<'_>, layout: vk::PipelineLayout, push: &P) {
    unsafe {
        p.device.cmd_push_constants(
            p.cmd,
            layout,
            vk::ShaderStageFlags::FRAGMENT,
            0,
            bytemuck::bytes_of(push),
        );
        p.device.cmd_draw(p.cmd, 3, 1, 0, 0);
    }
}

/// The pixel at (x, y) of a 4-wide RGBA readback.
fn px(pixels: &[u8], x: usize, y: usize) -> [u8; 4] {
    let at = (y * 4 + x) * 4;
    pixels[at..at + 4].try_into().unwrap()
}

/// Channels within one step of each other: 0.25 and 0.75 round either way.
fn near(got: [u8; 4], want: [u8; 4]) -> bool {
    got.iter().zip(want).all(|(&g, w)| g.abs_diff(w) <= 1)
}

const RED: [f32; 4] = [1.0, 0.0, 0.0, 1.0];
const GREEN: [f32; 4] = [0.0, 1.0, 0.0, 1.0];
const BLUE: [f32; 4] = [0.0, 0.0, 1.0, 1.0];
const WHITE: [f32; 4] = [1.0; 4];

#[test]
fn stencil_written_by_one_draw_masks_the_next() {
    let Some(g) = gfx() else { return };
    let d = &g.device;
    let color = g.create_target(SIZE, RGBA).unwrap();
    let ds = g.create_depth_stencil_target(SIZE).unwrap();
    assert!(ds.has_stencil() && ds.is_depth());
    let layout = pipeline_layout(d, &[], vk::ShaderStageFlags::FRAGMENT, 16).unwrap();
    // Writes the reference where it draws, and no colour.
    let mark = fill_pipeline(&g, layout, |b| {
        b.color(RGBA)
            .depth_format(ds.format)
            .write_mask(vk::ColorComponentFlags::empty())
            .stencil(Stencil::both(StencilFace {
                pass: vk::StencilOp::REPLACE,
                ..StencilFace::default()
            }))
    });
    // Draws only where the stencil equals the reference.
    let masked = fill_pipeline(&g, layout, |b| {
        b.color(RGBA)
            .depth_format(ds.format)
            .stencil(Stencil::both(StencilFace {
                compare: vk::CompareOp::EQUAL,
                ..StencilFace::default()
            }))
    });

    g.frame_offscreen(|f| {
        f.pass(&color).depth(&ds).record(|p| {
            bind(p, mark, LEFT);
            p.stencil_reference(1);
            draw(p, layout, &WHITE);
            bind(p, masked, WHOLE);
            p.stencil_reference(1);
            draw(p, layout, &RED);
            p.stencil_reference(0);
            draw(p, layout, &GREEN);
            Ok(())
        })
    })
    .unwrap();
    let got = g.read_target(&color).unwrap();
    assert_eq!(px(&got, 0, 0), [255, 0, 0, 255], "marked half");
    assert_eq!(px(&got, 3, 3), [0, 255, 0, 255], "unmarked half");

    // The mask outlives its pass, and a depth clear when asked to.
    g.frame_offscreen(|f| {
        f.pass(&color).keep().depth(&ds).stencil_keep().record(|p| {
            bind(p, masked, WHOLE);
            p.stencil_reference(1);
            draw(p, layout, &BLUE);
            Ok(())
        })
    })
    .unwrap();
    let got = g.read_target(&color).unwrap();
    assert_eq!(px(&got, 1, 2), [0, 0, 255, 255]);
    assert_eq!(px(&got, 2, 2), [0, 255, 0, 255]);

    // A stencil clear value fills the buffer while the depth is kept.
    g.frame_offscreen(|f| {
        let pass = f.pass(&color).keep().depth_keep(&ds).stencil_clear(7);
        pass.record(|p| {
            bind(p, masked, WHOLE);
            p.stencil_reference(7);
            draw(p, layout, &WHITE);
            Ok(())
        })
    })
    .unwrap();
    let got = g.read_target(&color).unwrap();
    assert!(got.iter().all(|&c| c == 255));

    // Stencil state needs a format that carries stencil.
    let no_stencil = PipelineBuilder::new(layout)
        .vert(VERT)
        .frag(FILL)
        .color(RGBA)
        .depth_format(g.depth_format())
        .stencil(Stencil::both(StencilFace::default()))
        .build(d);
    assert!(no_stencil.is_err());
    let plain = g.create_depth_target(SIZE).unwrap();
    let refused = g.frame_offscreen(|f| {
        f.pass(&color)
            .depth(&plain)
            .stencil_clear(1)
            .record(|_| Ok(()))
    });
    assert!(refused.is_err());

    unsafe {
        d.destroy_pipeline(mark, None);
        d.destroy_pipeline(masked, None);
        d.destroy_pipeline_layout(layout, None);
    }
    for t in [color, ds, plain] {
        t.destroy(d);
    }
    no_validation_errors();
}

#[test]
fn colour_and_alpha_blend_apart_and_masks_hold_channels() {
    let Some(g) = gfx() else { return };
    let d = &g.device;
    let a = g.create_target(SIZE, RGBA).unwrap();
    let b = g.create_target(SIZE, RGBA).unwrap();
    let layout = pipeline_layout(d, &[], vk::ShaderStageFlags::FRAGMENT, 16).unwrap();
    use vk::BlendFactor as F;
    // Colour adds; alpha is the source less what was there.
    let apart = Blend::Separate {
        color: BlendTerm::new(F::ONE, F::ONE),
        alpha: BlendTerm::new(F::ONE, F::ONE).op(vk::BlendOp::SUBTRACT),
    };
    let quarter = [0.25; 4];
    let src = [0.5f32, 0.25, 0.0, 1.0];

    let one = fill_pipeline(&g, layout, |p| p.color(RGBA).blend(apart));
    g.frame_offscreen(|f| {
        f.pass(&a).clear(quarter).record(|p| {
            bind(p, one, WHOLE);
            draw(p, layout, &src);
            Ok(())
        })
    })
    .unwrap();
    let got = g.read_target(&a).unwrap();
    assert!(
        near(px(&got, 1, 1), [191, 128, 64, 191]),
        "{:?}",
        px(&got, 1, 1)
    );

    // One mask for every target: green and blue keep the clear.
    let red_alpha = vk::ColorComponentFlags::R | vk::ColorComponentFlags::A;
    let held = fill_pipeline(&g, layout, |p| p.color(RGBA).write_mask(red_alpha));
    g.frame_offscreen(|f| {
        f.pass(&a).clear(quarter).record(|p| {
            bind(p, held, WHOLE);
            draw(p, layout, &src);
            Ok(())
        })
    })
    .unwrap();
    let got = g.read_target(&a).unwrap();
    assert!(
        near(px(&got, 2, 2), [128, 64, 64, 255]),
        "{:?}",
        px(&got, 2, 2)
    );

    // Each target its own blend and mask, where the device can.
    if g.features().independent_blend {
        let each = fill_pipeline(&g, layout, |p| {
            p.color(RGBA)
                .color(RGBA)
                .blend(apart)
                .blend_at(1, Blend::Disabled)
                .write_mask_at(1, red_alpha)
        });
        g.frame_offscreen(|f| {
            let pass = f.pass(&a).clear(quarter).also_clear(&b, [0.75; 4]);
            pass.record(|p| {
                bind(p, each, WHOLE);
                draw(p, layout, &src);
                Ok(())
            })
        })
        .unwrap();
        let got = g.read_targets(&[&a, &b]).unwrap();
        assert!(near(px(&got[0], 0, 3), [191, 128, 64, 191]));
        // The second output is the colour rotated, (0.25, 0, 0.5, 1), and
        // only its red and alpha land.
        assert!(
            near(px(&got[1], 0, 3), [64, 191, 191, 255]),
            "{:?}",
            px(&got[1], 0, 3)
        );
        unsafe { d.destroy_pipeline(each, None) };
    } else {
        eprintln!("skipped per-target blends: no independentBlend");
    }

    let outside = PipelineBuilder::new(layout)
        .vert(VERT)
        .frag(FILL)
        .color(RGBA)
        .blend_at(1, Blend::Additive)
        .build(d);
    assert!(outside.is_err(), "a blend for a target the pipeline lacks");

    unsafe {
        d.destroy_pipeline(one, None);
        d.destroy_pipeline(held, None);
        d.destroy_pipeline_layout(layout, None);
    }
    a.destroy(d);
    b.destroy(d);
    no_validation_errors();
}

#[test]
fn a_pass_draws_several_targets_and_drops_writes_it_lacks() {
    let Some(g) = gfx() else { return };
    let d = &g.device;
    let ts: Vec<Target> = (0..5)
        .map(|_| g.create_target(SIZE, RGBA).unwrap())
        .collect();
    let ds = g.create_depth_stencil_target(SIZE).unwrap();
    let layout = pipeline_layout(d, &[], vk::ShaderStageFlags::FRAGMENT, 16).unwrap();
    let three = fill_pipeline(&g, layout, |p| {
        p.color(RGBA)
            .color(RGBA)
            .color(RGBA)
            .depth_format(ds.format)
            .depth(Depth::TestWrite)
    });
    let src = [1.0f32, 0.5, 0.0, 1.0];
    g.frame_offscreen(|f| {
        let pass = f.pass(&ts[0]).also(&ts[1]).also_clear(&ts[2], BLUE);
        pass.depth(&ds).record(|p| {
            bind(p, three, LEFT);
            draw(p, layout, &src);
            Ok(())
        })
    })
    .unwrap();
    let got = g.read_targets(&[&ts[0], &ts[1], &ts[2]]).unwrap();
    assert!(near(px(&got[0], 0, 0), [255, 128, 0, 255]));
    assert!(near(px(&got[1], 0, 0), [128, 0, 255, 255]));
    assert!(near(px(&got[2], 0, 0), [0, 255, 128, 255]));
    // Outside the draw, each target holds its own clear.
    assert_eq!(px(&got[0], 3, 0), [0; 4]);
    assert_eq!(px(&got[2], 3, 0), [0, 0, 255, 255]);

    // The same shader into a pass with one target: its other two outputs
    // go nowhere, and the pipeline names only the target there is.
    let one = fill_pipeline(&g, layout, |p| p.color(RGBA));
    g.frame_offscreen(|f| {
        f.pass(&ts[3]).record(|p| {
            bind(p, one, WHOLE);
            draw(p, layout, &src);
            Ok(())
        })
    })
    .unwrap();
    let got = g.read_target(&ts[3]).unwrap();
    assert!(near(px(&got, 2, 1), [255, 128, 0, 255]));

    // Four targets beside depth/stencil is the most a pass takes.
    let four = fill_pipeline(&g, layout, |p| {
        p.color(RGBA)
            .color(RGBA)
            .color(RGBA)
            .color(RGBA)
            .depth_format(ds.format)
    });
    g.frame_offscreen(|f| {
        let pass = f.pass(&ts[0]).also(&ts[1]).also(&ts[2]).also(&ts[3]);
        pass.depth(&ds).record(|p| {
            bind(p, four, WHOLE);
            draw(p, layout, &src);
            Ok(())
        })
    })
    .unwrap();
    let refused = |f: &mut super::Frame<'_>, extra: &[&Target]| {
        let mut pass = f.pass(&ts[0]);
        for t in extra {
            pass = pass.also(t);
        }
        pass.record(|_| Ok(()))
    };
    let small = g
        .create_target(
            vk::Extent2D {
                width: 2,
                height: 2,
            },
            RGBA,
        )
        .unwrap();
    for extra in [
        &[&ts[1], &ts[2], &ts[3], &ts[4]][..],
        &[&ts[1], &ts[1]],
        &[&ts[0]],
        &[&small],
        &[&ds],
    ] {
        assert!(g.frame_offscreen(|f| refused(f, extra)).is_err());
    }

    unsafe {
        d.destroy_pipeline(three, None);
        d.destroy_pipeline(one, None);
        d.destroy_pipeline(four, None);
        d.destroy_pipeline_layout(layout, None);
    }
    for t in ts.into_iter().chain([ds, small]) {
        t.destroy(d);
    }
    no_validation_errors();
}

#[test]
fn array_layers_and_volume_slices_upload_and_sample() {
    let Some(g) = gfx() else { return };
    let d = &g.device;
    // Layer n of the array is all n * 40, slice n of the volume all n * 30.
    let filled = |count: u8, step: u8| -> Vec<u8> {
        (1..=count).flat_map(|n| [n * step; 4 * 4 * 4]).collect()
    };
    let array_desc = TextureDesc::array(4, 4, 3, RGBA);
    let array = g.upload_texture(array_desc, &filled(3, 40)).unwrap();
    let volume_desc = TextureDesc::volume(4, 4, 4, RGBA);
    let volume = g.upload_texture(volume_desc, &filled(4, 30)).unwrap();
    assert!(g.upload_texture(array_desc, &filled(2, 40)).is_err());

    // Replace the middle layer, and the lower rows of the third slice.
    let layer = BoxCopy {
        z: 1,
        depth: 1,
        ..BoxCopy::level(&array_desc, 0)
    };
    g.write_texture(&array, &array_desc, layer, &[200; 4 * 4 * 4])
        .unwrap();
    let rows = BoxCopy {
        y: 2,
        height: 2,
        z: 2,
        depth: 1,
        ..BoxCopy::level(&volume_desc, 0)
    };
    g.write_texture(&volume, &volume_desc, rows, &[250; 4 * 2 * 4])
        .unwrap();
    let outside = BoxCopy { z: 3, ..layer };
    assert!(g
        .write_texture(&array, &array_desc, outside, &[0; 64])
        .is_err());
    assert!(g
        .write_texture(&array, &array_desc, layer, &[0; 8])
        .is_err());

    let sampler = g
        .create_sampler(
            vk::Filter::NEAREST,
            vk::SamplerAddressMode::CLAMP_TO_EDGE,
            1,
        )
        .unwrap();
    let bindings: Vec<_> = (0..2)
        .map(|i| {
            vk::DescriptorSetLayoutBinding::default()
                .binding(i)
                .descriptor_type(vk::DescriptorType::COMBINED_IMAGE_SAMPLER)
                .descriptor_count(1)
                .stage_flags(vk::ShaderStageFlags::FRAGMENT)
        })
        .collect();
    let set_layout = unsafe {
        d.create_descriptor_set_layout(
            &vk::DescriptorSetLayoutCreateInfo::default().bindings(&bindings),
            None,
        )
    }
    .unwrap();
    let sizes = [vk::DescriptorPoolSize::default()
        .ty(vk::DescriptorType::COMBINED_IMAGE_SAMPLER)
        .descriptor_count(2)];
    let pool = unsafe {
        d.create_descriptor_pool(
            &vk::DescriptorPoolCreateInfo::default()
                .max_sets(1)
                .pool_sizes(&sizes),
            None,
        )
    }
    .unwrap();
    let set = unsafe {
        d.allocate_descriptor_sets(
            &vk::DescriptorSetAllocateInfo::default()
                .descriptor_pool(pool)
                .set_layouts(&[set_layout]),
        )
    }
    .unwrap()[0];
    let infos = [array.view, volume.view].map(|view| {
        [vk::DescriptorImageInfo::default()
            .sampler(sampler)
            .image_view(view)
            .image_layout(vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL)]
    });
    let writes: Vec<_> = (0..2)
        .map(|i| {
            vk::WriteDescriptorSet::default()
                .dst_set(set)
                .dst_binding(i as u32)
                .descriptor_type(vk::DescriptorType::COMBINED_IMAGE_SAMPLER)
                .image_info(&infos[i])
        })
        .collect();
    unsafe { d.update_descriptor_sets(&writes, &[]) };

    let layout = pipeline_layout(d, &[set_layout], vk::ShaderStageFlags::FRAGMENT, 8).unwrap();
    let pipeline = PipelineBuilder::new(layout)
        .vert(VERT)
        .frag(SAMPLE)
        .color(RGBA)
        .color(RGBA)
        .build(d)
        .unwrap();
    let from_array = g.create_target(SIZE, RGBA).unwrap();
    let from_volume = g.create_target(SIZE, RGBA).unwrap();
    // A layer by its index, and a slice by the depth of its middle.
    let sample = |layer: f32, slice: f32| {
        g.frame_offscreen(|f| {
            f.pass(&from_array).also(&from_volume).record(|p| {
                bind(p, pipeline, WHOLE);
                unsafe {
                    p.device.cmd_bind_descriptor_sets(
                        p.cmd,
                        vk::PipelineBindPoint::GRAPHICS,
                        layout,
                        0,
                        &[set],
                        &[],
                    );
                }
                draw(p, layout, &[layer, (slice + 0.5) / 4.0]);
                Ok(())
            })
        })
        .unwrap();
        g.read_targets(&[&from_array, &from_volume]).unwrap()
    };
    let got = sample(1.0, 2.0);
    assert!(got[0].iter().all(|&c| c == 200), "the replaced layer");
    assert_eq!(px(&got[1], 1, 0), [90; 4], "the slice's untouched rows");
    assert_eq!(px(&got[1], 1, 3), [250; 4], "the slice's replaced rows");
    let got = sample(2.0, 0.0);
    assert!(got[0].iter().all(|&c| c == 120));
    assert!(got[1].iter().all(|&c| c == 30));

    // Mip chains build for both shapes: every layer, and a halving depth.
    for desc in [array_desc.with_mips(), volume_desc.with_mips()] {
        let count = desc.kind.count_at(0) as u8;
        let mipped = g.upload_texture(desc, &filled(count, 10)).unwrap();
        assert_eq!(mipped.mip_levels, 3);
        unsafe { upload::destroy_texture(d, &mipped) };
    }

    unsafe {
        d.destroy_pipeline(pipeline, None);
        d.destroy_pipeline_layout(layout, None);
        d.destroy_descriptor_pool(pool, None);
        d.destroy_descriptor_set_layout(set_layout, None);
        d.destroy_sampler(sampler, None);
        upload::destroy_texture(d, &array);
        upload::destroy_texture(d, &volume);
    }
    from_array.destroy(d);
    from_volume.destroy(d);
    no_validation_errors();
}

#[test]
fn a_readback_hands_over_its_region_once_its_frame_has_run() {
    let Some(g) = gfx() else { return };
    let d = &g.device;
    let color = g.create_target(SIZE, RGBA).unwrap();
    let depth = g.create_depth_target(SIZE).unwrap();
    let layout = pipeline_layout(d, &[], vk::ShaderStageFlags::FRAGMENT, 16).unwrap();
    let fill = fill_pipeline(&g, layout, |p| p.color(RGBA).depth_format(depth.format));

    // A frame nobody waits for: red on the left, blue elsewhere.
    let fence = unsafe { d.create_fence(&vk::FenceCreateInfo::default(), None) }.unwrap();
    let mut ids = None;
    let submitted = g
        .frame_offscreen_async(0, fence, |f| {
            f.pass(&color)
                .clear(BLUE)
                .depth_clear(&depth, 0.25)
                .record(|p| {
                    bind(p, fill, LEFT);
                    draw(p, layout, &RED);
                    Ok(())
                })?;
            assert!(
                f.read_back(&color, rect(3, 0, 2, 1)).is_err(),
                "off the edge"
            );
            assert!(f.read_back(&color, rect(0, 0, 0, 1)).is_err(), "empty");
            ids = Some((
                f.read_back(&color, rect(1, 2, 2, 1))?,
                f.read_back(&depth, rect(3, 3, 1, 1))?,
            ));
            Ok(())
        })
        .unwrap();
    let (pixels, depths) = ids.unwrap();
    // Polling never waits, so it may come back pending until the fence
    // signals, and must be done after.
    let early = g.poll_readback(&pixels);
    assert!(
        matches!(early, Readback::Pending | Readback::Done(_)),
        "{early:?}"
    );
    unsafe { d.wait_for_fences(&[fence], true, 2_000_000_000) }.unwrap();
    let done = match early {
        Readback::Pending => g.poll_readback(&pixels),
        done => done,
    };
    assert_eq!(done, Readback::Done(vec![255, 0, 0, 255, 0, 0, 255, 255]));
    assert!(
        matches!(g.poll_readback(&pixels), Readback::Failed(_)),
        "taken once"
    );
    match g.poll_readback(&depths) {
        Readback::Done(bytes) if depth.format == vk::Format::D32_SFLOAT => {
            assert_eq!(bytes, 0.25f32.to_le_bytes());
        }
        Readback::Done(bytes) => assert_eq!(bytes.len(), 2),
        other => panic!("depth readback: {other:?}"),
    }
    g.release_submitted(submitted);
    unsafe { d.destroy_fence(fence, None) };

    // A frame that was waited for has its readback ready at once, and the
    // target draws again afterwards.
    let mut id = None;
    g.frame_offscreen(|f| {
        id = Some(f.read_back(&color, WHOLE)?);
        f.pass(&color).keep().record(|_| Ok(()))
    })
    .unwrap();
    match g.poll_readback(&id.unwrap()) {
        Readback::Done(all) => {
            assert_eq!(px(&all, 0, 0), [255, 0, 0, 255]);
            assert_eq!(px(&all, 3, 3), [0, 0, 255, 255]);
        }
        other => panic!("readback: {other:?}"),
    }

    // A finished readback's buffer serves the next of its size, so one
    // asked for every frame allocates once.
    assert_eq!(g.spare_reads.borrow().len(), 3);
    let kept = g.spare_reads.borrow()[2].buf;
    let mut again = None;
    g.frame_offscreen(|f| {
        again = Some(f.read_back(&color, WHOLE)?);
        f.read_back(&color, rect(0, 0, 3, 3)).map(|_| ())
    })
    .unwrap();
    let spare: Vec<_> = g.spare_reads.borrow().iter().map(|b| b.buf).collect();
    assert!(!spare.contains(&kept) && spare.len() == 2, "not used again");
    match g.poll_readback(&again.unwrap()) {
        Readback::Done(all) => assert_eq!(px(&all, 3, 3), [0, 0, 255, 255]),
        other => panic!("readback: {other:?}"),
    }
    assert!(g.spare_reads.borrow().iter().any(|b| b.buf == kept));

    // A handle dropped gives its readback up. The small one above was
    // dropped as it was made, and the next frame lets it go.
    assert_eq!(g.readbacks.borrow().len(), 1);
    g.frame_offscreen(|f| f.read_back(&color, WHOLE).map(|_| ()))
        .unwrap();
    assert_eq!(g.readbacks.borrow().len(), 1, "only the newest is left");
    assert_eq!(g.spare_reads.borrow().len(), 3, "its buffer was not kept");
    g.frame_offscreen(|_| Ok(())).unwrap();
    assert!(
        g.readbacks.borrow().is_empty(),
        "a given-up readback stayed"
    );

    // On a frame nobody waits for, one given up goes when the frame is
    // released, and one still held stays to be asked for.
    let fence = unsafe { d.create_fence(&vk::FenceCreateInfo::default(), None) }.unwrap();
    let mut held = None;
    let submitted = g
        .frame_offscreen_async(0, fence, |f| {
            held = Some(f.read_back(&color, WHOLE)?);
            f.read_back(&color, WHOLE).map(|_| ())
        })
        .unwrap();
    assert_eq!(g.readbacks.borrow().len(), 2, "let go while the GPU has it");
    unsafe { d.wait_for_fences(&[fence], true, 2_000_000_000) }.unwrap();
    g.release_submitted(submitted);
    unsafe { d.destroy_fence(fence, None) };
    assert_eq!(g.readbacks.borrow().len(), 1);
    assert!(matches!(g.poll_readback(&held.unwrap()), Readback::Done(_)));
    assert!(g.readbacks.borrow().is_empty());

    unsafe {
        d.destroy_pipeline(fill, None);
        d.destroy_pipeline_layout(layout, None);
    }
    color.destroy(d);
    depth.destroy(d);
    no_validation_errors();
}

#[test]
fn work_submitted_for_later_is_freed_released_or_dropped() {
    let Some(g) = gfx() else {
        return;
    };
    let idle = || unsafe { g.device.device_wait_idle() }.expect("wait");

    // Released by its owner once done.
    let kept = g.submit_later(|_, _| {}).expect("submit");
    idle();
    assert!(g.is_done(&kept));
    g.release(kept);
    assert!(g.later.borrow().is_empty());

    // Dropped, it is freed by the next submit or frame that finds it done.
    drop(g.submit_later(|_, _| {}).expect("submit"));
    assert_eq!(g.later.borrow().len(), 1, "freed while the GPU may have it");
    idle();
    let next = g.submit_later(|_, _| {}).expect("submit");
    assert_eq!(g.later.borrow().len(), 1, "work given up stayed");
    drop(next);
    idle();
    g.frame_offscreen(|_| Ok(())).expect("frame");
    assert!(g.later.borrow().is_empty(), "a frame did not sweep");

    // One never released goes with the context.
    drop(g.submit_later(|_, _| {}).expect("submit"));
    drop(g);
    no_validation_errors();
}
