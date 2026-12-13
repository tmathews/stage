//! Loader tests: a small glTF built in code, and real files named by
//! environment variables.

use std::sync::Arc;

use serde_json::{json, Value};

use super::*;
use crate::math::{Mat4, Quat, Vec3};

/// Builds one buffer and its views and accessors.
#[derive(Default)]
struct Bin {
    data: Vec<u8>,
    views: Vec<Value>,
    accessors: Vec<Value>,
}

impl Bin {
    fn add<T: bytemuck::Pod>(
        &mut self,
        items: &[T],
        component: u32,
        ty: &str,
        extra: Value,
    ) -> usize {
        while !self.data.len().is_multiple_of(4) {
            self.data.push(0);
        }
        let bytes: &[u8] = bytemuck::cast_slice(items);
        let per = match ty {
            "SCALAR" => 1,
            "VEC2" => 2,
            "VEC3" => 3,
            "VEC4" => 4,
            "MAT4" => 16,
            _ => unreachable!(),
        };
        let size = match component {
            5123 => 2,
            _ => 4,
        };
        self.views
            .push(json!({"buffer": 0, "byteOffset": self.data.len(), "byteLength": bytes.len()}));
        self.data.extend_from_slice(bytes);
        let mut a = json!({
            "bufferView": self.views.len() - 1,
            "componentType": component,
            "count": bytes.len() / (per * size),
            "type": ty,
        });
        if let Value::Object(e) = extra {
            a.as_object_mut().unwrap().extend(e);
        }
        self.accessors.push(a);
        self.accessors.len() - 1
    }
}

fn base64(bytes: &[u8]) -> String {
    const A: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut s = String::new();
    for c in bytes.chunks(3) {
        let n = (c[0] as u32) << 16
            | (*c.get(1).unwrap_or(&0) as u32) << 8
            | *c.get(2).unwrap_or(&0) as u32;
        for k in 0..4 {
            s.push(if k <= c.len() {
                A[(n >> (18 - 6 * k) & 63) as usize] as char
            } else {
                '='
            });
        }
    }
    s
}

fn png_2x2() -> Vec<u8> {
    let img = image::RgbaImage::from_pixel(2, 2, image::Rgba([200, 100, 50, 255]));
    let mut out = std::io::Cursor::new(Vec::new());
    img.write_to(&mut out, image::ImageFormat::Png).unwrap();
    out.into_inner()
}

/// One skinned triangle with a morph target under an armature node scaled
/// by 0.01, an unskinned copy offset by a node transform, three materials
/// and one animation. Returns the glTF JSON (with `buffer_uri`) and the
/// buffer bytes.
fn tiny_gltf(buffer_uri: Option<&str>) -> (Vec<u8>, Vec<u8>) {
    let mut b = Bin::default();
    let pos = b.add(
        &[[0.0f32, 0.0, 0.0], [1.0, 0.0, 0.0], [0.0, 1.0, 0.0]],
        5126,
        "VEC3",
        json!({"min": [0, 0, 0], "max": [1, 1, 0]}),
    );
    let nrm = b.add(&[[0.0f32, 0.0, 1.0]; 3], 5126, "VEC3", json!({}));
    let uv = b.add(
        &[[0.0f32, 0.0], [1.0, 0.0], [0.0, 1.0]],
        5126,
        "VEC2",
        json!({}),
    );
    let joints = b.add(&[[0u16, 1, 0, 0]; 3], 5123, "VEC4", json!({}));
    let weights = b.add(&[[2.0f32, 2.0, 0.0, 0.0]; 3], 5126, "VEC4", json!({}));
    let idx = b.add(&[0u16, 1, 2], 5123, "SCALAR", json!({}));
    let smile = b.add(
        &[[0.0f32, 0.0, 0.0], [0.0, 1.0, 0.0], [0.0, 0.0, 0.0]],
        5126,
        "VEC3",
        json!({"min": [0, 0, 0], "max": [0, 1, 0]}),
    );
    // Skin joints listed child first, so the loader has to sort them.
    let armature = Mat4::from_scale(Vec3::splat(0.01));
    let root = armature * Mat4::from_translation(Vec3::Y);
    let bone = root * Mat4::from_translation(Vec3::Y);
    let ibm = b.add(
        &[
            bone.inverse().to_cols_array(),
            root.inverse().to_cols_array(),
        ],
        5126,
        "MAT4",
        json!({}),
    );
    let times = b.add(
        &[0.0f32, 1.0],
        5126,
        "SCALAR",
        json!({"min": [0], "max": [1]}),
    );
    let turn = Quat::from_rotation_z(std::f32::consts::FRAC_PI_2);
    let rots = b.add(
        &[Quat::IDENTITY.to_array(), turn.to_array()],
        5126,
        "VEC4",
        json!({}),
    );
    let morph_w = b.add(&[0.0f32, 1.0], 5126, "SCALAR", json!({}));

    let png = format!("data:image/png;base64,{}", base64(&png_2x2()));
    let attributes = json!({"POSITION": pos, "NORMAL": nrm, "TEXCOORD_0": uv});
    let mut skinned = attributes.clone();
    skinned["JOINTS_0"] = json!(joints);
    skinned["WEIGHTS_0"] = json!(weights);
    let uri = buffer_uri.map_or_else(
        || format!("data:application/octet-stream;base64,{}", base64(&b.data)),
        str::to_owned,
    );
    let doc = json!({
        "asset": {"version": "2.0"},
        "scene": 0,
        "scenes": [{"nodes": [0, 4]}],
        "nodes": [
            {"name": "Armature", "scale": [0.01, 0.01, 0.01], "children": [1, 3]},
            {"name": "root", "translation": [0, 1, 0], "children": [2]},
            {"name": "bone", "translation": [0, 1, 0]},
            {"name": "Body", "mesh": 0, "skin": 0},
            {"name": "Prop", "mesh": 1, "translation": [5, 0, 0]},
        ],
        "meshes": [
            {
                "name": "body",
                "primitives": [{"attributes": skinned, "indices": idx, "material": 0, "targets": [{"POSITION": smile}]}],
                "extras": {"targetNames": ["smile"]},
            },
            {"name": "prop", "primitives": [{"attributes": attributes, "indices": idx, "material": 1}]},
        ],
        "skins": [{"joints": [2, 1], "inverseBindMatrices": ibm}],
        "materials": [
            {"name": "skin", "alphaMode": "BLEND"},
            {
                "name": "glass",
                "alphaMode": "BLEND",
                "pbrMetallicRoughness": {"baseColorFactor": [1, 1, 1, 0.5], "baseColorTexture": {"index": 0}},
                "normalTexture": {"index": 0, "scale": 0.5},
            },
            {"name": "leaf", "alphaMode": "MASK", "alphaCutoff": 0.3, "doubleSided": true},
        ],
        "textures": [{"source": 0, "sampler": 0}],
        "samplers": [{"magFilter": 9728, "wrapS": 33071}],
        "images": [{"uri": png}],
        "animations": [{
            "name": "wave",
            "samplers": [
                {"input": times, "output": rots, "interpolation": "LINEAR"},
                {"input": times, "output": morph_w},
            ],
            "channels": [
                {"sampler": 0, "target": {"node": 2, "path": "rotation"}},
                {"sampler": 1, "target": {"node": 3, "path": "weights"}},
            ],
        }],
        "buffers": [{"uri": uri, "byteLength": b.data.len()}],
        "bufferViews": b.views,
        "accessors": b.accessors,
    });
    (serde_json::to_vec(&doc).unwrap(), b.data)
}

#[test]
fn vertex_layout_is_packed() {
    assert_eq!(Vertex::POSITION_OFFSET, 0);
    assert_eq!(Vertex::NORMAL_OFFSET, 12);
    assert_eq!(Vertex::UV_OFFSET, 24);
    assert_eq!(Vertex::JOINTS_OFFSET, 32);
    assert_eq!(Vertex::WEIGHTS_OFFSET, 40);
    assert_eq!(Vertex::SIZE, 56);
}

#[test]
fn loads_a_tiny_gltf() {
    let (json, _) = tiny_gltf(None);
    let model = Model::from_glb(&json).unwrap();
    check_tiny(&model);
}

#[test]
fn reads_external_buffers_through_the_caller() {
    let (json, bin) = tiny_gltf(Some("tiny%20mesh.bin"));
    let mut asked = Vec::new();
    let model = Model::from_gltf(&json, |uri| {
        asked.push(uri.to_owned());
        Ok(bin.clone())
    })
    .unwrap();
    assert_eq!(asked, ["tiny mesh.bin"]);
    check_tiny(&model);
    assert!(Model::from_glb(&json).is_err());
}

fn check_tiny(model: &Model) {
    assert_eq!(model.meshes.len(), 2);
    let body = model.meshes.iter().find(|m| m.node == "Body").unwrap();
    let prop = model.meshes.iter().find(|m| m.node == "Prop").unwrap();

    // Skinned: bind space, joints remapped to the sorted skeleton.
    let s = &model.skeletons[body.skin.unwrap()];
    let names: Vec<&str> = s.joints().iter().map(|j| j.name.as_str()).collect();
    assert_eq!(names, ["Armature", "root", "bone"]);
    assert_eq!(body.vertices[1].position, [1.0, 0.0, 0.0]);
    assert_eq!(body.vertices[0].joints, [2, 1, 0, 0]);
    assert_eq!(body.vertices[0].weights, [0.5, 0.5, 0.0, 0.0]);
    assert_eq!(
        body.primitives,
        [Primitive {
            first_index: 0,
            index_count: 3,
            material: Some(0)
        }]
    );

    // The armature's scale reaches the skin through the extra root joint.
    let mut skin = vec![Mat4::ZERO; s.len()];
    s.skinning_matrices(&s.rest_pose(), &mut skin);
    assert!(skin[1].abs_diff_eq(Mat4::IDENTITY, 1e-4), "{}", skin[1]);
    assert!(skin[2].abs_diff_eq(Mat4::IDENTITY, 1e-4), "{}", skin[2]);

    let smile = body.morph("smile").unwrap();
    assert_eq!(smile.deltas.len(), 1);
    assert_eq!(
        (smile.deltas[0].vertex, smile.deltas[0].position),
        (1, Vec3::Y)
    );

    // Unskinned: the node transform is baked in.
    assert_eq!(prop.skin, None);
    assert_eq!(prop.vertices[1].position, [6.0, 0.0, 0.0]);
    assert_eq!(prop.bounds.min, Vec3::new(5.0, 0.0, 0.0));
    assert_eq!(prop.vertices[0].weights, [0.0; 4]);

    let m = &model.materials;
    assert_eq!(
        m[0].alpha,
        AlphaMode::Opaque,
        "blend with nothing translucent"
    );
    assert_eq!(m[1].alpha, AlphaMode::Blend);
    assert_eq!(m[2].alpha, AlphaMode::Mask(0.3));
    assert!(m[2].double_sided && !m[0].double_sided);
    let base = &model.textures[m[1].base_color_texture.unwrap()];
    let normal = &model.textures[m[1].normal_texture.unwrap()];
    assert!(base.srgb && !normal.srgb);
    assert_eq!(
        (base.width, base.height, &base.pixels[..4]),
        (2, 2, &[200, 100, 50, 255][..])
    );
    assert_eq!(base.sampler.mag, Filter::Nearest);
    assert_eq!(base.sampler.wrap_u, Wrap::ClampToEdge);
    assert_eq!(m[1].normal_scale, 0.5);

    let clip = Arc::new(model.clip("wave").unwrap().clone());
    assert_eq!(clip.duration, 1.0);
    assert_eq!(clip.morph_channels[0].targets, ["smile"]);
    let mut anim = Animator::new(s);
    anim.play(&clip, 0.0);
    anim.update(0.5);
    let bone = anim.pose().joints[2].rotation;
    assert!(bone.abs_diff_eq(Quat::from_rotation_z(std::f32::consts::FRAC_PI_4), 1e-5));
    assert!((anim.morph_weights().get("smile").unwrap() - 0.5).abs() < 1e-6);
}

fn load_env(var: &str) -> Option<Model> {
    let path = std::env::var(var).ok()?;
    let bytes = std::fs::read(&path).unwrap_or_else(|e| panic!("{var}: {e}"));
    let dir = std::path::Path::new(&path).parent().unwrap().to_owned();
    let start = std::time::Instant::now();
    let model = Model::from_gltf_with(
        &bytes,
        |uri| std::fs::read(dir.join(uri)).map_err(|e| e.to_string()),
        &LoadOptions {
            max_texture_size: Some(1024),
        },
    )
    .unwrap();
    eprintln!("{var}: loaded in {:?}", start.elapsed());
    Some(model)
}

/// Loads the file at `STAGE_TEST_GLB` and checks what a renderer relies on.
#[test]
#[ignore = "needs STAGE_TEST_GLB"]
fn real_file_loads() {
    let model = load_env("STAGE_TEST_GLB").expect("set STAGE_TEST_GLB to a .glb path");
    let morphs: usize = model.meshes.iter().map(|m| m.morphs.len()).sum();
    let joints: usize = model.skeletons.iter().map(Skeleton::len).sum();
    let vertices: usize = model.meshes.iter().map(|m| m.vertices.len()).sum();
    eprintln!(
        "meshes {} vertices {vertices} materials {} textures {} skeletons {} joints {joints} morphs {morphs} clips {}",
        model.meshes.len(),
        model.materials.len(),
        model.textures.len(),
        model.skeletons.len(),
        model.clips.len(),
    );
    for m in &model.meshes {
        let names: Vec<&str> = m.morphs.iter().map(|t| t.name.as_str()).collect();
        eprintln!("  mesh {:?} skin {:?} morphs {names:?}", m.node, m.skin);
        assert!(m.indices.iter().all(|&i| (i as usize) < m.vertices.len()));
        let last = m.primitives.last().unwrap();
        assert_eq!(
            (last.first_index + last.index_count) as usize,
            m.indices.len()
        );
        if let Some(s) = m.skin {
            let n = model.skeletons[s].len();
            for v in &m.vertices {
                assert!(v.joints.iter().all(|&j| (j as usize) < n));
                let sum: f32 = v.weights.iter().sum();
                assert!((sum - 1.0).abs() < 1e-3, "weights sum {sum}");
            }
        }
    }
    for m in &model.materials {
        // Share of texels below full alpha, to judge the blend-to-opaque check.
        let translucent = m.base_color_texture.map(|t| {
            let px = &model.textures[t].pixels;
            px.chunks_exact(4).filter(|p| p[3] < 255).count() as f32 / (px.len() / 4) as f32
        });
        eprintln!(
            "  material {:?} {:?} alpha {:?} translucent texels {translucent:?}",
            m.name, m.alpha, m.base_color[3]
        );
    }
    for c in &model.clips {
        eprintln!(
            "  clip {:?} {:.2}s channels {} morph channels {}",
            c.name,
            c.duration,
            c.channels.len(),
            c.morph_channels.len()
        );
    }
    assert!(!model.meshes.is_empty() || !model.clips.is_empty());
}

/// Plays every clip of `STAGE_TEST_CLIP_GLB` on the first skeleton of
/// `STAGE_TEST_GLB`, binding by joint name across the two files.
#[test]
#[ignore = "needs STAGE_TEST_GLB and STAGE_TEST_CLIP_GLB"]
fn real_clips_retarget() {
    let model = load_env("STAGE_TEST_GLB").expect("set STAGE_TEST_GLB");
    let library = load_env("STAGE_TEST_CLIP_GLB").expect("set STAGE_TEST_CLIP_GLB");
    let skeleton = model.skeletons.first().expect("a skinned model");
    assert!(!library.clips.is_empty());
    let mut anim = Animator::new(skeleton);
    let mut skin = Vec::new();
    for clip in &library.clips {
        let binding = clip.bind(skeleton);
        eprintln!(
            "clip {:?}: {} of {} channels bound",
            clip.name,
            binding.bound(),
            clip.channels.len()
        );
        anim.play(&Arc::new(clip.clone()), 0.2);
        for _ in 0..30 {
            anim.update(1.0 / 30.0);
        }
        anim.skinning_matrices(&mut skin);
        assert!(skin.iter().all(|m| m.is_finite()));
    }
}

/// An atlas whose right half is empty still reads opaque for triangles
/// that stay in the left half.
#[test]
fn blend_check_looks_only_at_covered_texels() {
    let mut img = image::RgbaImage::from_pixel(8, 8, image::Rgba([255, 255, 255, 255]));
    for y in 0..8 {
        for x in 4..8 {
            img.put_pixel(x, y, image::Rgba([0, 0, 0, 0]));
        }
    }
    let t = Texture::from_rgba8("atlas".into(), img, true, None);
    assert!(!t.opaque);
    let covers = super::load::covers_opaque;
    assert!(covers(&t, [[0.0, 0.0], [0.5, 0.0], [0.0, 1.0]]));
    assert!(
        covers(&t, [[0.0, 0.0], [0.0, 1.0], [0.5, 0.0]]),
        "either winding"
    );
    assert!(!covers(&t, [[0.0, 0.0], [0.9, 0.0], [0.0, 1.0]]));
    assert!(
        covers(&t, [[0.1, 0.1], [0.11, 0.1], [0.1, 0.11]]),
        "smaller than a texel"
    );
    assert!(!covers(&t, [[0.0, 0.0], [10.0, 0.0], [0.0, 10.0]]), "tiled");
}
