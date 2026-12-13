//! glTF 2.0 into a [`Model`].

use std::collections::HashMap;

use gltf::animation::util::ReadOutputs;
use gltf::mesh::Mode;

use crate::math::{Mat3, Mat4, Quat, Vec3};

use super::clip::{Channel, Clip, Interpolation, Keys, MorphChannel};
use super::skeleton::{Joint, Skeleton, Transform};
use super::texture::{Filter, Texture, Wrap};
use super::{
    Aabb, AlphaMode, LoadOptions, Material, Mesh, Model, MorphDelta, MorphTarget, Primitive, Vertex,
};

type Reader<'r> = dyn FnMut(&str) -> Result<Vec<u8>, String> + 'r;

pub(super) fn load(
    bytes: &[u8],
    read: &mut Reader<'_>,
    options: &LoadOptions,
) -> Result<Model, String> {
    let gltf::Gltf { document, mut blob } =
        gltf::Gltf::from_slice(bytes).map_err(|e| format!("glTF: {e}"))?;

    let mut buffers = Vec::with_capacity(document.buffers().len());
    for b in document.buffers() {
        let data = match b.source() {
            gltf::buffer::Source::Bin => blob
                .take()
                .ok_or("glTF: buffer refers to a missing GLB chunk")?,
            gltf::buffer::Source::Uri(uri) => fetch(uri, read)?,
        };
        if data.len() < b.length() {
            return Err(format!(
                "glTF: buffer {} holds {} of {} bytes",
                b.index(),
                data.len(),
                b.length()
            ));
        }
        buffers.push(data);
    }

    let mut images = Images::new(&buffers, options);
    let materials = document
        .materials()
        .map(|m| material(&m, &mut images, read))
        .collect::<Vec<_>>();
    let Images { textures, .. } = images;

    let parents = parents(&document);
    let all_nodes: Vec<gltf::Node> = document.nodes().collect();
    let mut skeletons = Vec::new();
    let mut skin_maps = Vec::new();
    for skin in document.skins() {
        let (s, map) = skeleton(&skin, &all_nodes, &parents, &buffers)?;
        skeletons.push(s);
        skin_maps.push(map);
    }

    let mut meshes = Vec::new();
    let roots: Vec<gltf::Node> = match document
        .default_scene()
        .or_else(|| document.scenes().next())
    {
        Some(scene) => scene.nodes().collect(),
        None => document
            .nodes()
            .filter(|n| parents[n.index()].is_none())
            .collect(),
    };
    // Pushed in reverse so meshes come out in document order.
    let mut stack: Vec<(gltf::Node, Mat4)> = roots
        .into_iter()
        .rev()
        .map(|n| (n, Mat4::IDENTITY))
        .collect();
    while let Some((node, parent)) = stack.pop() {
        let world = parent * Mat4::from_cols_array_2d(&node.transform().matrix());
        if let Some(m) = node.mesh() {
            let skin = node.skin().map(|s| s.index());
            let map = skin.map(|s| skin_maps[s].as_slice());
            if let Some(mesh) = mesh(&node, &m, world, skin, map, &buffers)? {
                meshes.push(mesh);
            }
        }
        let children: Vec<gltf::Node> = node.children().collect();
        stack.extend(children.into_iter().rev().map(|c| (c, world)));
    }

    let materials = materials
        .into_iter()
        .enumerate()
        .map(|(i, m)| settle_alpha(i, m, &textures, &meshes))
        .collect();
    let clips = document.animations().map(|a| clip(&a, &buffers)).collect();

    Ok(Model {
        meshes,
        materials,
        textures,
        skeletons,
        clips,
    })
}

/// A node's name, or a stable stand-in so clips can still bind to it.
fn node_name(node: &gltf::Node) -> String {
    node.name()
        .map_or_else(|| format!("node{}", node.index()), str::to_owned)
}

fn parents(document: &gltf::Document) -> Vec<Option<usize>> {
    let mut parents = vec![None; document.nodes().len()];
    for n in document.nodes() {
        for c in n.children() {
            parents[c.index()] = Some(n.index());
        }
    }
    parents
}

/// Reads a URI's bytes: inline `data:` URIs here, everything else through
/// the caller.
fn fetch(uri: &str, read: &mut Reader<'_>) -> Result<Vec<u8>, String> {
    if let Some(rest) = uri.strip_prefix("data:") {
        let (_, data) = rest
            .split_once(";base64,")
            .ok_or_else(|| format!("glTF: unsupported data URI {:.40}", uri))?;
        return base64(data).ok_or_else(|| "glTF: bad base64 in data URI".to_owned());
    }
    read(&percent_decode(uri))
}

fn percent_decode(s: &str) -> String {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        let hex = |c: u8| (c as char).to_digit(16);
        if b[i] == b'%' && i + 2 < b.len() {
            if let (Some(h), Some(l)) = (hex(b[i + 1]), hex(b[i + 2])) {
                out.push((h * 16 + l) as u8);
                i += 3;
                continue;
            }
        }
        out.push(b[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn base64(s: &str) -> Option<Vec<u8>> {
    let value = |c: u8| -> Option<u32> {
        Some(match c {
            b'A'..=b'Z' => c - b'A',
            b'a'..=b'z' => c - b'a' + 26,
            b'0'..=b'9' => c - b'0' + 52,
            b'+' | b'-' => 62,
            b'/' | b'_' => 63,
            _ => return None,
        } as u32)
    };
    let mut out = Vec::with_capacity(s.len() * 3 / 4);
    let (mut acc, mut bits) = (0u32, 0);
    for c in s.bytes().filter(|c| !c.is_ascii_whitespace() && *c != b'=') {
        acc = (acc << 6) | value(c)?;
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            out.push((acc >> bits) as u8);
        }
    }
    Some(out)
}

/// Decodes images on first use, once per (texture, colour space).
struct Images<'a> {
    buffers: &'a [Vec<u8>],
    options: &'a LoadOptions,
    textures: Vec<Texture>,
    by_key: HashMap<(usize, bool), Option<usize>>,
}

impl<'a> Images<'a> {
    fn new(buffers: &'a [Vec<u8>], options: &'a LoadOptions) -> Self {
        Self {
            buffers,
            options,
            textures: Vec::new(),
            by_key: HashMap::new(),
        }
    }

    /// The model texture for a glTF texture, or `None` when it fails to
    /// decode; a missing texture should not lose the whole model.
    fn get(&mut self, texture: gltf::Texture, srgb: bool, read: &mut Reader<'_>) -> Option<usize> {
        let key = (texture.index(), srgb);
        if let Some(&slot) = self.by_key.get(&key) {
            return slot;
        }
        let slot = match self.decode(&texture, srgb, read) {
            Ok(t) => {
                self.textures.push(t);
                Some(self.textures.len() - 1)
            }
            Err(e) => {
                crate::log_w!("Model", "{e}");
                None
            }
        };
        self.by_key.insert(key, slot);
        slot
    }

    fn decode(
        &self,
        texture: &gltf::Texture,
        srgb: bool,
        read: &mut Reader<'_>,
    ) -> Result<Texture, String> {
        let image = texture.source();
        let name = image
            .name()
            .or(texture.name())
            .map_or_else(|| format!("image{}", image.index()), str::to_owned);
        let owned;
        let bytes: &[u8] = match image.source() {
            gltf::image::Source::View { view, .. } => {
                let buf = &self.buffers[view.buffer().index()];
                buf.get(view.offset()..view.offset() + view.length())
                    .ok_or_else(|| format!("texture {name:?}: view out of range"))?
            }
            gltf::image::Source::Uri { uri, .. } => {
                owned = fetch(uri, read)?;
                &owned
            }
        };
        let mut t = Texture::decode(name, bytes, srgb, self.options.max_texture_size)?;
        let s = texture.sampler();
        let wrap = |w| match w {
            gltf::texture::WrappingMode::ClampToEdge => Wrap::ClampToEdge,
            gltf::texture::WrappingMode::MirroredRepeat => Wrap::MirroredRepeat,
            gltf::texture::WrappingMode::Repeat => Wrap::Repeat,
        };
        use gltf::texture::{MagFilter, MinFilter};
        t.sampler.wrap_u = wrap(s.wrap_s());
        t.sampler.wrap_v = wrap(s.wrap_t());
        if s.mag_filter() == Some(MagFilter::Nearest) {
            t.sampler.mag = Filter::Nearest;
        }
        match s.min_filter() {
            Some(MinFilter::Nearest) => {
                (t.sampler.min, t.sampler.mipmaps) = (Filter::Nearest, false)
            }
            Some(MinFilter::Linear) => t.sampler.mipmaps = false,
            Some(MinFilter::NearestMipmapNearest | MinFilter::NearestMipmapLinear) => {
                t.sampler.min = Filter::Nearest
            }
            _ => {}
        }
        Ok(t)
    }
}

fn material(m: &gltf::Material, images: &mut Images, read: &mut Reader<'_>) -> Material {
    let pbr = m.pbr_metallic_roughness();
    let normal = m.normal_texture();
    Material {
        name: m.name().unwrap_or_default().to_owned(),
        base_color: pbr.base_color_factor(),
        base_color_texture: pbr
            .base_color_texture()
            .and_then(|t| images.get(t.texture(), true, read)),
        normal_texture: normal
            .as_ref()
            .and_then(|t| images.get(t.texture(), false, read)),
        normal_scale: normal.as_ref().map_or(1.0, |t| t.scale()),
        alpha: match m.alpha_mode() {
            gltf::material::AlphaMode::Opaque => AlphaMode::Opaque,
            gltf::material::AlphaMode::Mask => AlphaMode::Mask(m.alpha_cutoff().unwrap_or(0.5)),
            gltf::material::AlphaMode::Blend => AlphaMode::Blend,
        },
        double_sided: m.double_sided(),
    }
}

/// Exporters often mark every material blend. A blended surface that can
/// never be translucent only loses depth sorting, so it becomes opaque.
///
/// Texture atlases leave the space between UV islands transparent, so a
/// translucent texture still counts as opaque when every texel the
/// material's triangles cover is.
fn settle_alpha(index: usize, mut m: Material, textures: &[Texture], meshes: &[Mesh]) -> Material {
    if m.alpha != AlphaMode::Blend || m.base_color[3] < 1.0 {
        return m;
    }
    let opaque = match m.base_color_texture.map(|t| &textures[t]) {
        None => true,
        Some(t) if t.opaque => true,
        Some(t) => meshes.iter().all(|mesh| {
            mesh.primitives
                .iter()
                .filter(|p| p.material == Some(index))
                .all(|p| {
                    let range = p.first_index as usize..(p.first_index + p.index_count) as usize;
                    mesh.indices[range].chunks_exact(3).all(|tri| {
                        let uv = [tri[0], tri[1], tri[2]].map(|i| mesh.vertices[i as usize].uv);
                        covers_opaque(t, uv)
                    })
                })
        }),
    };
    if opaque {
        m.alpha = AlphaMode::Opaque;
    }
    m
}

/// Whether every texel whose centre lies inside a UV triangle is opaque
/// (alpha 250 or more, allowing for painting noise). A triangle too small to
/// cover a centre checks the texel under its centroid.
pub(super) fn covers_opaque(t: &Texture, uv: [[f32; 2]; 3]) -> bool {
    let (w, h) = (t.width as i64, t.height as i64);
    let alpha =
        |x: i64, y: i64| t.pixels[((y.rem_euclid(h) * w + x.rem_euclid(w)) * 4 + 3) as usize];
    // Texel centres sit at integer coordinates in this space.
    let p = uv.map(|[u, v]| (u * w as f32 - 0.5, v * h as f32 - 0.5));
    let (x0, x1) = (
        p.iter().map(|q| q.0).fold(f32::MAX, f32::min),
        p.iter().map(|q| q.0).fold(f32::MIN, f32::max),
    );
    let (y0, y1) = (
        p.iter().map(|q| q.1).fold(f32::MAX, f32::min),
        p.iter().map(|q| q.1).fold(f32::MIN, f32::max),
    );
    if !(x0.is_finite() && y0.is_finite()) || (x1 - x0) * (y1 - y0) > (w * h) as f32 {
        // Tiles the texture or worse; the texture was already not opaque.
        return false;
    }
    let edge = |a: (f32, f32), b: (f32, f32), x: f32, y: f32| {
        (b.0 - a.0) * (y - a.1) - (b.1 - a.1) * (x - a.0)
    };
    let area = edge(p[0], p[1], p[2].0, p[2].1);
    let sign = if area < 0.0 { -1.0 } else { 1.0 };
    let (cx, cy) = (
        (p[0].0 + p[1].0 + p[2].0) / 3.0,
        (p[0].1 + p[1].1 + p[2].1) / 3.0,
    );
    if alpha(cx.round() as i64, cy.round() as i64) < 250 {
        return false;
    }
    for y in y0.ceil() as i64..=y1.floor() as i64 {
        for x in x0.ceil() as i64..=x1.floor() as i64 {
            let (fx, fy) = (x as f32, y as f32);
            let inside = (0..3).all(|k| sign * edge(p[k], p[(k + 1) % 3], fx, fy) >= 0.0);
            if inside && alpha(x, y) < 250 {
                return false;
            }
        }
    }
    true
}

/// A skin's joints plus every ancestor up to the scene root. Ancestors that
/// are not joints (an armature node carrying an export's axis change, say)
/// still move the skin, so they join as joints no vertex references.
///
/// Returns the skeleton and, per skin joint, its skeleton index.
fn skeleton(
    skin: &gltf::Skin,
    all: &[gltf::Node],
    parents: &[Option<usize>],
    buffers: &[Vec<u8>],
) -> Result<(Skeleton, Vec<usize>), String> {
    let document_nodes: Vec<gltf::Node> = skin.joints().collect();
    let inverse_binds: Vec<Mat4> = skin
        .reader(|b| buffers.get(b.index()).map(Vec::as_slice))
        .read_inverse_bind_matrices()
        .map(|it| it.map(|m| Mat4::from_cols_array_2d(&m)).collect())
        .unwrap_or_default();

    // Node index -> position in `nodes`.
    let mut slot: HashMap<usize, usize> = HashMap::new();
    let mut nodes: Vec<gltf::Node> = Vec::new();
    for n in &document_nodes {
        slot.entry(n.index()).or_insert_with(|| {
            nodes.push(n.clone());
            nodes.len() - 1
        });
    }
    let mut i = 0;
    while i < nodes.len() {
        if let Some(p) = parents[nodes[i].index()] {
            if let std::collections::hash_map::Entry::Vacant(e) = slot.entry(p) {
                e.insert(nodes.len());
                nodes.push(all[p].clone());
            }
        }
        i += 1;
    }

    let mut ibm: HashMap<usize, Mat4> = HashMap::new();
    for (k, n) in document_nodes.iter().enumerate() {
        ibm.insert(
            n.index(),
            inverse_binds.get(k).copied().unwrap_or(Mat4::IDENTITY),
        );
    }
    let joints = nodes
        .iter()
        .map(|n| {
            let (t, r, s) = n.transform().decomposed();
            Joint {
                name: node_name(n),
                parent: parents[n.index()].map(|p| slot[&p]),
                rest: Transform {
                    translation: Vec3::from(t),
                    rotation: Quat::from_array(r).normalize(),
                    scale: Vec3::from(s),
                },
                inverse_bind: ibm.get(&n.index()).copied().unwrap_or(Mat4::IDENTITY),
            }
        })
        .collect();
    let name = skin.name().unwrap_or_default();
    let (skeleton, remap) =
        Skeleton::new(name, joints).map_err(|e| format!("skin {name:?}: {e}"))?;
    let map = document_nodes
        .iter()
        .map(|n| remap[slot[&n.index()]])
        .collect();
    Ok((skeleton, map))
}

/// One mesh instance. Unskinned meshes get `world` baked in, so a renderer
/// draws them without the scene graph; skinned ones stay in bind space,
/// placed by their joints.
fn mesh(
    node: &gltf::Node,
    m: &gltf::Mesh,
    world: Mat4,
    skin: Option<usize>,
    joint_map: Option<&[usize]>,
    buffers: &[Vec<u8>],
) -> Result<Option<Mesh>, String> {
    let get = |b: gltf::Buffer| buffers.get(b.index()).map(Vec::as_slice);
    let mut vertices: Vec<Vertex> = Vec::new();
    let mut indices: Vec<u32> = Vec::new();
    let mut primitives = Vec::new();
    let mut morphs: Vec<MorphTarget> = Vec::new();

    for p in m.primitives() {
        let r = p.reader(get);
        let Some(positions) = r.read_positions() else {
            continue;
        };
        let base = vertices.len() as u32;
        let start = vertices.len();
        vertices.extend(positions.map(|p| Vertex {
            position: p,
            ..Vertex::default()
        }));
        let count = vertices.len() - start;
        let verts = &mut vertices[start..];

        let mut local: Vec<u32> = match r.read_indices() {
            Some(i) => i.into_u32().collect(),
            None => (0..count as u32).collect(),
        };
        if local.iter().any(|&i| i as usize >= count) {
            return Err(format!(
                "mesh {:?}: index out of range",
                m.name().unwrap_or_default()
            ));
        }
        local = match p.mode() {
            Mode::Triangles => local,
            Mode::TriangleStrip => strip_to_list(&local),
            Mode::TriangleFan => fan_to_list(&local),
            other => {
                crate::log_w!(
                    "Model",
                    "mesh {:?}: skipping {other:?} primitive",
                    m.name().unwrap_or_default()
                );
                vertices.truncate(start);
                continue;
            }
        };
        local.truncate(local.len() / 3 * 3);

        match r.read_normals() {
            Some(n) => verts.iter_mut().zip(n).for_each(|(v, n)| v.normal = n),
            None => smooth_normals(verts, &local),
        }
        if let Some(uv) = r.read_tex_coords(0) {
            verts
                .iter_mut()
                .zip(uv.into_f32())
                .for_each(|(v, uv)| v.uv = uv);
        }
        if let Some(map) = joint_map {
            let joints = r.read_joints(0).map(|j| j.into_u16());
            let weights = r.read_weights(0).map(|w| w.into_f32());
            match (joints, weights) {
                (Some(j), Some(w)) => {
                    for ((v, j), w) in verts.iter_mut().zip(j).zip(w) {
                        let sum: f32 = w.iter().sum();
                        for k in 0..4 {
                            v.weights[k] = if sum > 0.0 { w[k] / sum } else { 0.0 };
                            v.joints[k] = match map.get(j[k] as usize) {
                                Some(&s) if v.weights[k] > 0.0 => s as u16,
                                _ => 0,
                            };
                        }
                    }
                }
                // A skinned node without weights follows the first joint.
                _ => verts.iter_mut().for_each(|v| {
                    v.joints = [map.first().map_or(0, |&s| s as u16), 0, 0, 0];
                    v.weights = [1.0, 0.0, 0.0, 0.0];
                }),
            }
        }

        for (t, (pos, nrm, _)) in r.read_morph_targets().enumerate() {
            if morphs.len() <= t {
                morphs.resize_with(t + 1, MorphTarget::default);
            }
            let pos: Vec<[f32; 3]> = pos.map(Iterator::collect).unwrap_or_default();
            let nrm: Vec<[f32; 3]> = nrm.map(Iterator::collect).unwrap_or_default();
            for i in 0..count {
                let dp = Vec3::from(pos.get(i).copied().unwrap_or_default());
                let dn = Vec3::from(nrm.get(i).copied().unwrap_or_default());
                if dp != Vec3::ZERO || dn != Vec3::ZERO {
                    morphs[t].deltas.push(MorphDelta {
                        vertex: base + i as u32,
                        position: dp,
                        normal: dn,
                    });
                }
            }
        }

        primitives.push(Primitive {
            first_index: indices.len() as u32,
            index_count: local.len() as u32,
            material: p.material().index(),
        });
        indices.extend(local.iter().map(|i| i + base));
    }
    if primitives.is_empty() {
        return Ok(None);
    }

    let names = target_names(m);
    let defaults = node.weights().or(m.weights()).unwrap_or_default();
    for (i, t) in morphs.iter_mut().enumerate() {
        t.name = names.get(i).cloned().unwrap_or_else(|| i.to_string());
        t.default_weight = defaults.get(i).copied().unwrap_or(0.0);
    }

    if skin.is_none() && world != Mat4::IDENTITY {
        bake(world, &mut vertices, &mut indices, &mut morphs);
    }

    Ok(Some(Mesh {
        name: m.name().unwrap_or_default().to_owned(),
        node: node_name(node),
        bounds: Aabb::from_points(vertices.iter().map(|v| Vec3::from(v.position))),
        vertices,
        indices,
        primitives,
        skin,
        morphs,
    }))
}

/// Morph target names from the mesh's `extras.targetNames`, the de facto
/// convention exporters follow since glTF itself leaves targets unnamed.
fn target_names(m: &gltf::Mesh) -> Vec<String> {
    let Some(raw) = m.extras() else {
        return Vec::new();
    };
    let Ok(v) = serde_json::from_str::<serde_json::Value>(raw.get()) else {
        return Vec::new();
    };
    v.get("targetNames")
        .and_then(|n| n.as_array())
        .map(|a| {
            a.iter()
                .map(|s| s.as_str().unwrap_or_default().to_owned())
                .collect()
        })
        .unwrap_or_default()
}

fn bake(world: Mat4, vertices: &mut [Vertex], indices: &mut [u32], morphs: &mut [MorphTarget]) {
    let linear = Mat3::from_mat4(world);
    let normal = linear.inverse().transpose();
    for v in vertices.iter_mut() {
        v.position = world.transform_point3(Vec3::from(v.position)).into();
        v.normal = (normal * Vec3::from(v.normal)).normalize_or_zero().into();
    }
    for d in morphs.iter_mut().flat_map(|m| m.deltas.iter_mut()) {
        d.position = linear * d.position;
        d.normal = normal * d.normal;
    }
    // A mirroring transform turns triangles inside out.
    if linear.determinant() < 0.0 {
        indices.chunks_exact_mut(3).for_each(|t| t.swap(1, 2));
    }
}

fn strip_to_list(s: &[u32]) -> Vec<u32> {
    let mut out = Vec::with_capacity(s.len().saturating_sub(2) * 3);
    for i in 2..s.len() {
        if i % 2 == 0 {
            out.extend([s[i - 2], s[i - 1], s[i]]);
        } else {
            out.extend([s[i - 1], s[i - 2], s[i]]);
        }
    }
    out
}

fn fan_to_list(s: &[u32]) -> Vec<u32> {
    let mut out = Vec::with_capacity(s.len().saturating_sub(2) * 3);
    for i in 2..s.len() {
        out.extend([s[0], s[i - 1], s[i]]);
    }
    out
}

/// Area-weighted vertex normals, for meshes exported without any.
pub(super) fn smooth_normals(verts: &mut [Vertex], indices: &[u32]) {
    let mut acc = vec![Vec3::ZERO; verts.len()];
    for t in indices.chunks_exact(3) {
        let [a, b, c] = [t[0], t[1], t[2]].map(|i| Vec3::from(verts[i as usize].position));
        let n = (b - a).cross(c - a);
        for &i in t {
            acc[i as usize] += n;
        }
    }
    for (v, n) in verts.iter_mut().zip(acc) {
        v.normal = n.normalize_or(Vec3::Y).into();
    }
}

fn clip(a: &gltf::Animation, buffers: &[Vec<u8>]) -> Clip {
    let get = |b: gltf::Buffer| buffers.get(b.index()).map(Vec::as_slice);
    let mut clip = Clip {
        name: a
            .name()
            .map_or_else(|| format!("animation{}", a.index()), str::to_owned),
        ..Clip::default()
    };
    for c in a.channels() {
        let r = c.reader(get);
        let (Some(times), Some(outputs)) = (r.read_inputs(), r.read_outputs()) else {
            continue;
        };
        let times: Vec<f32> = times.collect();
        let interpolation = match c.sampler().interpolation() {
            gltf::animation::Interpolation::Step => Interpolation::Step,
            gltf::animation::Interpolation::Linear => Interpolation::Linear,
            gltf::animation::Interpolation::CubicSpline => Interpolation::CubicSpline,
        };
        let per_key = if interpolation == Interpolation::CubicSpline {
            3
        } else {
            1
        };
        let node = c.target().node();
        let joint = node_name(&node);
        let keys = match outputs {
            ReadOutputs::Translations(t) => Keys::Translation(t.map(Vec3::from).collect()),
            ReadOutputs::Scales(s) => Keys::Scale(s.map(Vec3::from).collect()),
            ReadOutputs::Rotations(r) => {
                let tangents = interpolation == Interpolation::CubicSpline;
                Keys::Rotation(
                    r.into_f32()
                        .enumerate()
                        .map(|(i, q)| {
                            let q = Quat::from_array(q);
                            // Tangents are not unit quaternions.
                            if tangents && i % 3 != 1 {
                                q
                            } else {
                                q.normalize()
                            }
                        })
                        .collect(),
                )
            }
            ReadOutputs::MorphTargetWeights(w) => {
                let weights: Vec<f32> = w.into_f32().collect();
                let n = if times.is_empty() {
                    0
                } else {
                    weights.len() / (times.len() * per_key)
                };
                let names = node.mesh().map(|m| target_names(&m)).unwrap_or_default();
                let targets = (0..n)
                    .map(|i| names.get(i).cloned().unwrap_or_else(|| i.to_string()))
                    .collect();
                if n > 0 {
                    clip.morph_channels.push(MorphChannel {
                        targets,
                        interpolation,
                        times,
                        weights,
                    });
                }
                continue;
            }
        };
        let len = match &keys {
            Keys::Translation(k) | Keys::Scale(k) => k.len(),
            Keys::Rotation(k) => k.len(),
        };
        if times.is_empty() || len < times.len() * per_key {
            crate::log_w!(
                "Model",
                "clip {:?}: channel for {joint:?} has too few keys",
                clip.name
            );
            continue;
        }
        clip.channels.push(Channel {
            joint,
            interpolation,
            times,
            keys,
        });
    }
    clip.update_duration();
    clip
}
