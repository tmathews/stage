//! Draws [`crate::scene`] instances with Vulkan: models uploaded once,
//! skinned on the GPU, morphed on the CPU, lit by one light.
//!
//! Opaque and cut-out geometry draws first with depth writes; blended
//! geometry follows, farthest first, testing depth without writing it, so
//! hair and glass layer over what's behind them. Depth runs reversed (near
//! is 1), which keeps distant surfaces from fighting.

use std::collections::HashMap;
use std::sync::Arc;

use ash::vk;

use crate::gpu::pipeline::{self, Blend, Depth, PipelineBuilder, VertexLayout};
use crate::gpu::upload::{self, Buffer, Texture, TextureDesc};
use crate::math::{Mat4, Vec3};
use crate::model::{self, AlphaMode, Model, MorphWeights};
use crate::scene::{Instance, Scene3d};
use crate::{Gfx, FRAMES_IN_FLIGHT};

static MESH_VERT: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/mesh.vert.spv"));
static MESH_FRAG: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/mesh.frag.spv"));

/// The scene block: view-projection, light direction, light colour,
/// ambient.
#[repr(C)]
#[derive(Clone, Copy, bytemuck::Pod, bytemuck::Zeroable)]
struct SceneBlock {
    view_proj: [f32; 16],
    light_dir: [f32; 4],
    light_color: [f32; 4],
    ambient: [f32; 4],
}

/// Per draw: the model matrix, tint, where its joints start, whether it's
/// skinned, and the alpha cut-off (0 for none).
#[repr(C)]
#[derive(Clone, Copy, bytemuck::Pod, bytemuck::Zeroable)]
struct DrawBlock {
    model: [f32; 16],
    tint: [f32; 4],
    joint_base: u32,
    skinned: u32,
    cutoff: f32,
    pad: f32,
}

/// Bytes between scene blocks in a frame's scene buffer: the largest
/// uniform offset alignment Vulkan allows, so it suits every GPU.
const SCENE_STRIDE: u64 = 256;

/// Bytes of morphed position and normal a vertex.
const MORPH_STRIDE: u64 = 24;

struct GpuMaterial {
    set: vk::DescriptorSet,
    /// The pool its own set came from, to free it to; `None` for the
    /// white set every untextured material shares.
    pool: Option<vk::DescriptorPool>,
    base_color: [f32; 4],
    alpha: AlphaMode,
    double_sided: bool,
}

struct GpuMesh {
    /// Byte offset of its vertices, and first index, in the model's buffers.
    vertex_offset: u64,
    first_index: u32,
    primitives: Vec<model::Primitive>,
    skin: Option<usize>,
    morphed: bool,
}

struct GpuModel {
    vertices: Buffer,
    indices: Buffer,
    textures: Vec<Texture>,
    materials: Vec<GpuMaterial>,
    meshes: Vec<GpuMesh>,
}

/// Host-visible buffers rewritten each frame.
struct FrameData {
    scene: Buffer,
    joints: Buffer,
    morphs: Buffer,
    set: vk::DescriptorSet,
}

/// Which pipeline a primitive needs.
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
struct Variant {
    morphed: bool,
    blended: bool,
    double_sided: bool,
}

/// One primitive to draw this frame.
struct Item {
    /// Which of the frame's scenes it's in.
    scene: usize,
    model: usize,
    mesh: usize,
    prim: usize,
    draw: DrawBlock,
    /// Byte offset of its morphed stream, if morphed.
    morph: Option<u64>,
    variant: Variant,
    material: vk::DescriptorSet,
    /// Distance from the camera, for ordering blended draws.
    depth: f32,
}

pub struct Renderer3d {
    scene_layout: vk::DescriptorSetLayout,
    material_layout: vk::DescriptorSetLayout,
    layout: vk::PipelineLayout,
    pools: Vec<vk::DescriptorPool>,
    sampler: vk::Sampler,
    white: Texture,
    white_set: vk::DescriptorSet,
    frames: Vec<FrameData>,
    pipelines: HashMap<Variant, vk::Pipeline>,
    color_format: vk::Format,
    depth_format: vk::Format,
    models: Vec<Option<GpuModel>>,
    /// Freed models a frame in flight may still draw, with the frame they
    /// were freed on.
    retired: Vec<(u64, GpuModel)>,
    items: Vec<Item>,
}

impl Renderer3d {
    pub fn new(gfx: &Gfx) -> Result<Renderer3d, String> {
        let device = &gfx.device;
        let binding = |b: u32, ty: vk::DescriptorType, stages: vk::ShaderStageFlags| {
            vk::DescriptorSetLayoutBinding::default()
                .binding(b)
                .descriptor_type(ty)
                .descriptor_count(1)
                .stage_flags(stages)
        };
        let both = vk::ShaderStageFlags::VERTEX | vk::ShaderStageFlags::FRAGMENT;
        let scene_bindings = [
            // One block per scene, picked by offset as each is drawn.
            binding(0, vk::DescriptorType::UNIFORM_BUFFER_DYNAMIC, both),
            binding(
                1,
                vk::DescriptorType::STORAGE_BUFFER,
                vk::ShaderStageFlags::VERTEX,
            ),
        ];
        let material_bindings = [binding(
            0,
            vk::DescriptorType::COMBINED_IMAGE_SAMPLER,
            vk::ShaderStageFlags::FRAGMENT,
        )];
        let make_layout = |b: &[vk::DescriptorSetLayoutBinding]| unsafe {
            device
                .create_descriptor_set_layout(
                    &vk::DescriptorSetLayoutCreateInfo::default().bindings(b),
                    None,
                )
                .map_err(|e| format!("3D set layout: {e}"))
        };
        let scene_layout = make_layout(&scene_bindings)?;
        let material_layout = make_layout(&material_bindings)?;
        let layout = pipeline::pipeline_layout(
            device,
            &[scene_layout, material_layout],
            both,
            std::mem::size_of::<DrawBlock>(),
        )?;
        // Mip levels well past any texture's, so the sampler never caps them.
        let sampler = gfx.create_sampler(vk::Filter::LINEAR, vk::SamplerAddressMode::REPEAT, 16)?;
        let white = gfx.upload_texture(
            TextureDesc::color(1, 1, vk::Format::R8G8B8A8_SRGB),
            &[255, 255, 255, 255],
        )?;
        let mut r = Renderer3d {
            scene_layout,
            material_layout,
            layout,
            pools: Vec::new(),
            sampler,
            white,
            white_set: vk::DescriptorSet::null(),
            frames: Vec::new(),
            pipelines: HashMap::new(),
            color_format: gfx.format(),
            depth_format: gfx.depth_format(),
            models: Vec::new(),
            retired: Vec::new(),
            items: Vec::new(),
        };
        r.white_set = r.material_set(device, r.white.view)?.1;
        for _ in 0..FRAMES_IN_FLIGHT {
            let host =
                |size, usage| upload::create_host_buffer(device, &gfx.mem_props, size, usage);
            let scene = host(SCENE_STRIDE * 4, vk::BufferUsageFlags::UNIFORM_BUFFER)?;
            let joints = host(64 * 256, vk::BufferUsageFlags::STORAGE_BUFFER)?;
            let morphs = host(1 << 20, vk::BufferUsageFlags::VERTEX_BUFFER)?;
            let (_, set) = r.alloc(device, r.scene_layout)?;
            let frame = FrameData {
                scene,
                joints,
                morphs,
                set,
            };
            r.write_scene_set(device, &frame);
            r.frames.push(frame);
        }
        Ok(r)
    }

    fn alloc(
        &mut self,
        device: &ash::Device,
        layout: vk::DescriptorSetLayout,
    ) -> Result<(vk::DescriptorPool, vk::DescriptorSet), String> {
        let layouts = [layout];
        let try_alloc = |pool| unsafe {
            device.allocate_descriptor_sets(
                &vk::DescriptorSetAllocateInfo::default()
                    .descriptor_pool(pool)
                    .set_layouts(&layouts),
            )
        };
        // Newest first; an older pool has room again once models are freed.
        for &pool in self.pools.iter().rev() {
            if let Ok(sets) = try_alloc(pool) {
                return Ok((pool, sets[0]));
            }
        }
        let sizes = [
            vk::DescriptorPoolSize {
                ty: vk::DescriptorType::COMBINED_IMAGE_SAMPLER,
                descriptor_count: 256,
            },
            vk::DescriptorPoolSize {
                ty: vk::DescriptorType::UNIFORM_BUFFER_DYNAMIC,
                descriptor_count: 8,
            },
            vk::DescriptorPoolSize {
                ty: vk::DescriptorType::STORAGE_BUFFER,
                descriptor_count: 8,
            },
        ];
        let pool = unsafe {
            device.create_descriptor_pool(
                &vk::DescriptorPoolCreateInfo::default()
                    .flags(vk::DescriptorPoolCreateFlags::FREE_DESCRIPTOR_SET)
                    .max_sets(256)
                    .pool_sizes(&sizes),
                None,
            )
        }
        .map_err(|e| format!("3D descriptor pool: {e}"))?;
        self.pools.push(pool);
        try_alloc(pool)
            .map(|s| (pool, s[0]))
            .map_err(|e| format!("3D descriptor set: {e}"))
    }

    fn material_set(
        &mut self,
        device: &ash::Device,
        view: vk::ImageView,
    ) -> Result<(vk::DescriptorPool, vk::DescriptorSet), String> {
        let (pool, set) = self.alloc(device, self.material_layout)?;
        let info = [vk::DescriptorImageInfo::default()
            .sampler(self.sampler)
            .image_view(view)
            .image_layout(vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL)];
        let write = vk::WriteDescriptorSet::default()
            .dst_set(set)
            .dst_binding(0)
            .descriptor_type(vk::DescriptorType::COMBINED_IMAGE_SAMPLER)
            .image_info(&info);
        unsafe { device.update_descriptor_sets(&[write], &[]) };
        Ok((pool, set))
    }

    fn write_scene_set(&self, device: &ash::Device, f: &FrameData) {
        let ubo = [vk::DescriptorBufferInfo::default()
            .buffer(f.scene.buf)
            .range(std::mem::size_of::<SceneBlock>() as u64)];
        let joints = [vk::DescriptorBufferInfo::default()
            .buffer(f.joints.buf)
            .range(vk::WHOLE_SIZE)];
        let writes = [
            vk::WriteDescriptorSet::default()
                .dst_set(f.set)
                .dst_binding(0)
                .descriptor_type(vk::DescriptorType::UNIFORM_BUFFER_DYNAMIC)
                .buffer_info(&ubo),
            vk::WriteDescriptorSet::default()
                .dst_set(f.set)
                .dst_binding(1)
                .descriptor_type(vk::DescriptorType::STORAGE_BUFFER)
                .buffer_info(&joints),
        ];
        unsafe { device.update_descriptor_sets(&writes, &[]) };
    }

    /// Put a model's meshes and textures on the GPU.
    fn upload(&mut self, gfx: &Gfx, m: &Model) -> Result<GpuModel, String> {
        let mut vertices: Vec<u8> = Vec::new();
        let mut indices: Vec<u32> = Vec::new();
        let mut meshes = Vec::new();
        for mesh in &m.meshes {
            meshes.push(GpuMesh {
                vertex_offset: vertices.len() as u64,
                first_index: indices.len() as u32,
                primitives: mesh.primitives.clone(),
                skin: mesh.skin,
                morphed: !mesh.morphs.is_empty(),
            });
            vertices.extend_from_slice(bytemuck::cast_slice(&mesh.vertices));
            indices.extend_from_slice(&mesh.indices);
        }
        if vertices.is_empty() || indices.is_empty() {
            return Err("model has no geometry".into());
        }
        let vbuf = gfx.upload_buffer(&vertices, vk::BufferUsageFlags::VERTEX_BUFFER)?;
        let ibuf = gfx.upload_buffer(
            bytemuck::cast_slice(&indices),
            vk::BufferUsageFlags::INDEX_BUFFER,
        )?;
        let mut textures = Vec::new();
        let mut views = Vec::new();
        for t in &m.textures {
            let format = if t.srgb {
                vk::Format::R8G8B8A8_SRGB
            } else {
                vk::Format::R8G8B8A8_UNORM
            };
            let mut desc = TextureDesc::color(t.width, t.height, format);
            if t.sampler.mipmaps {
                desc = desc.with_mips();
            }
            match gfx.upload_texture(desc, &t.pixels) {
                Ok(tex) => {
                    views.push(Some(tex.view));
                    textures.push(tex);
                }
                Err(e) => {
                    crate::log_w!("Render", "texture {}: {e}", t.name);
                    views.push(None);
                }
            }
        }
        let mut materials = Vec::new();
        for mat in &m.materials {
            let view = mat
                .base_color_texture
                .and_then(|i| views.get(i).copied().flatten());
            let (pool, set) = match view {
                Some(v) => {
                    let (pool, set) = self.material_set(&gfx.device, v)?;
                    (Some(pool), set)
                }
                None => (None, self.white_set),
            };
            materials.push(GpuMaterial {
                set,
                pool,
                base_color: mat.base_color,
                alpha: mat.alpha,
                double_sided: mat.double_sided,
            });
        }
        Ok(GpuModel {
            vertices: vbuf,
            indices: ibuf,
            textures,
            materials,
            meshes,
        })
    }

    /// The pipeline for a variant, built on first use.
    fn pipeline(&mut self, device: &ash::Device, v: Variant) -> Result<vk::Pipeline, String> {
        if let Some(&p) = self.pipelines.get(&v) {
            return Ok(p);
        }
        let stride = model::Vertex::SIZE;
        let layout = if v.morphed {
            VertexLayout::new()
                .buffer(0, stride)
                .attr(2, vk::Format::R32G32_SFLOAT, model::Vertex::UV_OFFSET)
                .attr(
                    3,
                    vk::Format::R16G16B16A16_UINT,
                    model::Vertex::JOINTS_OFFSET,
                )
                .attr(
                    4,
                    vk::Format::R32G32B32A32_SFLOAT,
                    model::Vertex::WEIGHTS_OFFSET,
                )
                .buffer(1, MORPH_STRIDE as u32)
                .attr(0, vk::Format::R32G32B32_SFLOAT, 0)
                .attr(1, vk::Format::R32G32B32_SFLOAT, 12)
        } else {
            VertexLayout::new()
                .buffer(0, stride)
                .attr(
                    0,
                    vk::Format::R32G32B32_SFLOAT,
                    model::Vertex::POSITION_OFFSET,
                )
                .attr(
                    1,
                    vk::Format::R32G32B32_SFLOAT,
                    model::Vertex::NORMAL_OFFSET,
                )
                .attr(2, vk::Format::R32G32_SFLOAT, model::Vertex::UV_OFFSET)
                .attr(
                    3,
                    vk::Format::R16G16B16A16_UINT,
                    model::Vertex::JOINTS_OFFSET,
                )
                .attr(
                    4,
                    vk::Format::R32G32B32A32_SFLOAT,
                    model::Vertex::WEIGHTS_OFFSET,
                )
        };
        let p = PipelineBuilder::new(self.layout)
            .vert(MESH_VERT)
            .frag(MESH_FRAG)
            .color(self.color_format)
            .depth_format(self.depth_format)
            .vertex(layout)
            .depth(if v.blended {
                Depth::ReverseTestOnly
            } else {
                Depth::ReverseTestWrite
            })
            .blend(if v.blended {
                Blend::Premultiplied
            } else {
                Blend::Disabled
            })
            .cull(if v.double_sided {
                vk::CullModeFlags::NONE
            } else {
                vk::CullModeFlags::BACK
            })
            .front_face(vk::FrontFace::COUNTER_CLOCKWISE)
            .build(device)?;
        self.pipelines.insert(v, p);
        Ok(p)
    }

    /// Upload new models and fill this frame's buffers. Runs before the
    /// frame records, after its fence, so nothing in flight reads them.
    /// Upload the models added since the last frame. Runs outside a frame:
    /// uploads submit work of their own.
    ///
    /// Models freed since then stop drawing here, and are destroyed
    /// `keep` frames after `frame`, when no frame in flight draws them.
    pub fn sync_models(&mut self, gfx: &Gfx, models: &[Option<Arc<Model>>], frame: u64, keep: u64) {
        while self.models.len() < models.len() {
            let i = self.models.len();
            let up = models[i].as_ref().map(|m| self.upload(gfx, m));
            if let Some(Err(e)) = &up {
                crate::log_e!("Render", "model {i}: {e}");
            }
            self.models.push(up.and_then(Result::ok));
        }
        for (mine, theirs) in self.models.iter_mut().zip(models) {
            if theirs.is_none() {
                self.retired.extend(mine.take().map(|m| (frame, m)));
            }
        }
        let mut i = 0;
        while i < self.retired.len() {
            if frame < self.retired[i].0 + keep {
                i += 1;
                continue;
            }
            let (_, model) = self.retired.swap_remove(i);
            unsafe { destroy_model(&gfx.device, &model) };
        }
    }

    /// Fill this frame's buffers and choose its draws: each scene's
    /// instances, seen by its camera at its viewport's `aspect`. Runs
    /// inside the frame, after its fence, so nothing in flight reads them.
    pub fn prepare(
        &mut self,
        device: &ash::Device,
        mem: &vk::PhysicalDeviceMemoryProperties,
        frame_idx: usize,
        models: &[Option<Arc<Model>>],
        scenes: &[(Scene3d, &[Instance], f32)],
    ) -> Result<(), String> {
        let mut blocks = Vec::with_capacity(scenes.len());
        let mut joints: Vec<[f32; 16]> = Vec::new();
        let mut morphs: Vec<u8> = Vec::new();
        let mut items = std::mem::take(&mut self.items);
        items.clear();
        for (si, (scene, instances, aspect)) in scenes.iter().enumerate() {
            let view_proj = scene.camera.projection(*aspect) * scene.camera.view();
            let light = &scene.light;
            blocks.push(SceneBlock {
                view_proj: view_proj.to_cols_array(),
                light_dir: light.direction.normalize_or_zero().extend(0.0).to_array(),
                light_color: [light.color[0], light.color[1], light.color[2], 1.0],
                ambient: [light.ambient[0], light.ambient[1], light.ambient[2], 1.0],
            });
            let eye = scene.camera.position;
            for inst in instances.iter() {
                self.gather(si, inst, eye, models, &mut joints, &mut morphs, &mut items);
            }
        }
        // By scene; in each, opaque first in any order, then blended,
        // farthest first.
        items.sort_by(|a, b| {
            a.scene
                .cmp(&b.scene)
                .then(a.variant.blended.cmp(&b.variant.blended))
                .then(if a.variant.blended {
                    b.depth.total_cmp(&a.depth)
                } else {
                    std::cmp::Ordering::Equal
                })
        });
        self.items = items;

        let grow = |buf: &mut Buffer, need: u64, usage| -> Result<bool, String> {
            if need <= buf.size {
                return Ok(false);
            }
            unsafe { upload::destroy_buffer(device, buf) };
            *buf = upload::create_host_buffer(device, mem, need.next_power_of_two(), usage)?;
            Ok(true)
        };
        let f = &mut self.frames[frame_idx];
        let joint_bytes: &[u8] = bytemuck::cast_slice(&joints);
        let mut regrew = grow(
            &mut f.scene,
            SCENE_STRIDE * blocks.len().max(1) as u64,
            vk::BufferUsageFlags::UNIFORM_BUFFER,
        )?;
        regrew |= grow(
            &mut f.joints,
            joint_bytes.len().max(64) as u64,
            vk::BufferUsageFlags::STORAGE_BUFFER,
        )?;
        grow(
            &mut f.morphs,
            morphs.len().max(1) as u64,
            vk::BufferUsageFlags::VERTEX_BUFFER,
        )?;
        for (i, block) in blocks.iter().enumerate() {
            f.scene
                .write_at(SCENE_STRIDE * i as u64, bytemuck::bytes_of(block))?;
        }
        if !joint_bytes.is_empty() {
            f.joints.write_at(0, joint_bytes)?;
        }
        if !morphs.is_empty() {
            f.morphs.write_at(0, &morphs)?;
        }
        if regrew {
            let f = &self.frames[frame_idx];
            self.write_scene_set(device, f);
        }
        for v in self.items.iter().map(|i| i.variant).collect::<Vec<_>>() {
            self.pipeline(device, v)?;
        }
        Ok(())
    }

    /// Add an instance's primitives to `items`, in scene `scene` seen from
    /// `eye`, its joints and morphs to the frame's.
    #[allow(clippy::too_many_arguments)]
    fn gather(
        &self,
        scene: usize,
        inst: &Instance,
        eye: Vec3,
        models: &[Option<Arc<Model>>],
        joints: &mut Vec<[f32; 16]>,
        morphs: &mut Vec<u8>,
        items: &mut Vec<Item>,
    ) {
        let (Some(Some(gm)), Some(Some(m))) =
            (self.models.get(inst.model.0), models.get(inst.model.0))
        else {
            return;
        };
        // Each skeleton's matrices go in once per instance.
        let skin_base: Vec<u32> = inst
            .joints
            .iter()
            .map(|js| {
                let base = joints.len() as u32;
                joints.extend(js.iter().map(Mat4::to_cols_array));
                base
            })
            .collect();
        let centre = inst
            .transform
            .transform_point3(m.bounds().map_or(Vec3::ZERO, |b| b.center()));
        let depth = (centre - eye).length();
        for (mi, mesh) in gm.meshes.iter().enumerate() {
            let morph = match (&inst.morphs, mesh.morphed) {
                (Some(w), true) if has_weight(w) => {
                    let src = &m.meshes[mi];
                    let n = src.vertices.len();
                    let mut pos = vec![[0.0f32; 3]; n];
                    let mut nrm = vec![[0.0f32; 3]; n];
                    model::apply_morphs(&src.vertices, &src.morphs, w, &mut pos, &mut nrm);
                    let at = morphs.len() as u64;
                    for (p, q) in pos.iter().zip(&nrm) {
                        morphs.extend_from_slice(bytemuck::cast_slice(p));
                        morphs.extend_from_slice(bytemuck::cast_slice(q));
                    }
                    Some(at)
                }
                _ => None,
            };
            let skin = mesh.skin.and_then(|s| skin_base.get(s).copied());
            for (pi, prim) in mesh.primitives.iter().enumerate() {
                let mat = prim.material.and_then(|i| gm.materials.get(i));
                let (set, base, alpha, double_sided) = match mat {
                    Some(m) => (m.set, m.base_color, m.alpha, m.double_sided),
                    None => (self.white_set, [1.0; 4], AlphaMode::Opaque, false),
                };
                let tint = [
                    base[0] * inst.tint[0],
                    base[1] * inst.tint[1],
                    base[2] * inst.tint[2],
                    base[3] * inst.tint[3],
                ];
                let blended = matches!(alpha, AlphaMode::Blend) || inst.tint[3] < 1.0;
                items.push(Item {
                    scene,
                    model: inst.model.0,
                    mesh: mi,
                    prim: pi,
                    draw: DrawBlock {
                        model: inst.transform.to_cols_array(),
                        tint,
                        joint_base: skin.unwrap_or(0),
                        skinned: skin.is_some() as u32,
                        cutoff: match alpha {
                            AlphaMode::Mask(c) => c.max(1e-3),
                            _ => 0.0,
                        },
                        pad: 0.0,
                    },
                    morph,
                    variant: Variant {
                        morphed: morph.is_some(),
                        blended,
                        double_sided,
                    },
                    material: set,
                    depth,
                });
            }
        }
    }

    /// Draw what [`prepare`](Self::prepare) gathered, inside a pass with a
    /// depth attachment: each scene into its viewport (physical pixels),
    /// its depth cleared there first so scenes that overlap don't hide
    /// each other.
    pub fn record(
        &self,
        device: &ash::Device,
        cmd: vk::CommandBuffer,
        frame_idx: usize,
        viewports: &[vk::Rect2D],
        scenes: &std::ops::Range<usize>,
    ) {
        if self.items.is_empty() {
            return;
        }
        let f = &self.frames[frame_idx];
        unsafe {
            let mut bound = vk::Pipeline::null();
            let mut scene = usize::MAX;
            let mut shown = false;
            for item in &self.items {
                if item.scene != scene {
                    scene = item.scene;
                    shown = match viewports.get(scene).filter(|_| scenes.contains(&scene)) {
                        Some(&viewport) => {
                            self.begin_scene(device, cmd, f, scene, viewport);
                            true
                        }
                        None => false,
                    };
                }
                if !shown {
                    continue;
                }
                let Some(gm) = self.models[item.model].as_ref() else {
                    continue;
                };
                let Some(&pipe) = self.pipelines.get(&item.variant) else {
                    continue;
                };
                if pipe != bound {
                    device.cmd_bind_pipeline(cmd, vk::PipelineBindPoint::GRAPHICS, pipe);
                    bound = pipe;
                }
                let mesh = &gm.meshes[item.mesh];
                let prim = &mesh.primitives[item.prim];
                device.cmd_bind_descriptor_sets(
                    cmd,
                    vk::PipelineBindPoint::GRAPHICS,
                    self.layout,
                    1,
                    &[item.material],
                    &[],
                );
                device.cmd_push_constants(
                    cmd,
                    self.layout,
                    vk::ShaderStageFlags::VERTEX | vk::ShaderStageFlags::FRAGMENT,
                    0,
                    bytemuck::bytes_of(&item.draw),
                );
                match item.morph {
                    Some(at) => device.cmd_bind_vertex_buffers(
                        cmd,
                        0,
                        &[gm.vertices.buf, f.morphs.buf],
                        &[mesh.vertex_offset, at],
                    ),
                    None => device.cmd_bind_vertex_buffers(
                        cmd,
                        0,
                        &[gm.vertices.buf],
                        &[mesh.vertex_offset],
                    ),
                }
                device.cmd_bind_index_buffer(cmd, gm.indices.buf, 0, vk::IndexType::UINT32);
                device.cmd_draw_indexed(
                    cmd,
                    prim.index_count,
                    1,
                    mesh.first_index + prim.first_index,
                    0,
                    0,
                );
            }
        }
    }

    /// Point drawing at scene `scene`: its viewport, its block in the
    /// frame's scene buffer, and its depth cleared.
    unsafe fn begin_scene(
        &self,
        device: &ash::Device,
        cmd: vk::CommandBuffer,
        f: &FrameData,
        scene: usize,
        viewport: vk::Rect2D,
    ) {
        device.cmd_set_viewport(
            cmd,
            0,
            &[vk::Viewport {
                x: viewport.offset.x as f32,
                y: viewport.offset.y as f32,
                width: viewport.extent.width as f32,
                height: viewport.extent.height as f32,
                min_depth: 0.0,
                max_depth: 1.0,
            }],
        );
        device.cmd_set_scissor(cmd, 0, &[viewport]);
        device.cmd_bind_descriptor_sets(
            cmd,
            vk::PipelineBindPoint::GRAPHICS,
            self.layout,
            0,
            &[f.set],
            &[(SCENE_STRIDE * scene as u64) as u32],
        );
        // Reverse-Z: far is 0.
        let clear = vk::ClearAttachment {
            aspect_mask: vk::ImageAspectFlags::DEPTH,
            color_attachment: 0,
            clear_value: vk::ClearValue {
                depth_stencil: vk::ClearDepthStencilValue {
                    depth: 0.0,
                    stencil: 0,
                },
            },
        };
        let rect = vk::ClearRect {
            rect: viewport,
            base_array_layer: 0,
            layer_count: 1,
        };
        device.cmd_clear_attachments(cmd, &[clear], &[rect]);
    }

    /// Whether this frame has anything to draw.
    pub fn is_empty(&self) -> bool {
        self.items.is_empty()
    }

    /// Whether any of these scenes has something to draw: a frame's scenes
    /// are split between the surfaces they are on.
    pub fn draws_in(&self, scenes: &std::ops::Range<usize>) -> bool {
        self.items.iter().any(|i| scenes.contains(&i.scene))
    }

    pub fn destroy(&mut self, device: &ash::Device) {
        unsafe {
            let retired = self.retired.drain(..).map(|(_, m)| m);
            for m in self.models.drain(..).flatten().chain(retired) {
                destroy_model(device, &m);
            }
            for f in self.frames.drain(..) {
                upload::destroy_buffer(device, &f.scene);
                upload::destroy_buffer(device, &f.joints);
                upload::destroy_buffer(device, &f.morphs);
            }
            for (_, p) in self.pipelines.drain() {
                device.destroy_pipeline(p, None);
            }
            upload::destroy_texture(device, &self.white);
            device.destroy_sampler(self.sampler, None);
            for pool in self.pools.drain(..) {
                device.destroy_descriptor_pool(pool, None);
            }
            device.destroy_pipeline_layout(self.layout, None);
            device.destroy_descriptor_set_layout(self.scene_layout, None);
            device.destroy_descriptor_set_layout(self.material_layout, None);
        }
    }
}

/// Free a model's buffers, textures and material sets. Only once no frame
/// in flight draws it.
unsafe fn destroy_model(device: &ash::Device, m: &GpuModel) {
    unsafe {
        upload::destroy_buffer(device, &m.vertices);
        upload::destroy_buffer(device, &m.indices);
        for mat in &m.materials {
            if let Some(pool) = mat.pool {
                device.free_descriptor_sets(pool, &[mat.set]).ok();
            }
        }
        for t in &m.textures {
            upload::destroy_texture(device, t);
        }
    }
}

fn has_weight(w: &MorphWeights) -> bool {
    w.iter().any(|(_, v)| v.abs() > 1e-4)
}
