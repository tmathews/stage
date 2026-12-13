//! 3D models and animation on the CPU, in plain data a renderer uploads.
//!
//! Nothing here touches a graphics API or a window, so a model loads and
//! animates the same on any backend and in tests.
//!
//! | Term | Meaning |
//! | --- | --- |
//! | glTF | The Khronos 3D asset format; GLB is its single-file binary form |
//! | Primitive | A run of a mesh's indices drawn with one material |
//! | Skin | Vertices weighted to joints, deformed by skinning matrices |
//! | Bind space | The space a skinned mesh was modelled in, before posing |
//! | Morph target | A named per-vertex offset (a blend shape) mixed by weight |
//! | Clip | A keyframed animation of joint transforms and morph weights |
//!
//! A loaded [`Model`] holds meshes, materials, decoded textures, skeletons
//! and clips. An [`Animator`] plays clips on a skeleton and yields the
//! skinning matrices and morph weights for a frame.

mod animator;
mod clip;
mod load;
mod morph;
mod shapes;
mod skeleton;
mod texture;

#[cfg(test)]
mod tests;

pub use animator::{Animator, Layer};
pub use clip::{Channel, Clip, ClipBinding, Interpolation, Keys, MorphChannel};
pub use morph::{apply_morphs, MorphDelta, MorphTarget, MorphWeights};
pub use shapes::{capsule, cube, ico_sphere, plane, uv_sphere};
pub use skeleton::{Joint, Pose, Skeleton, Transform};
pub use texture::{Filter, Sampler, Texture, Wrap};

use bytemuck::{Pod, Zeroable};

use crate::math::Vec3;

/// One vertex as a renderer uploads it: 56 bytes, tightly packed.
///
/// | Field | Offset | Format |
/// | --- | --- | --- |
/// | `position` | 0 | 3 x f32 |
/// | `normal` | 12 | 3 x f32 |
/// | `uv` | 24 | 2 x f32 |
/// | `joints` | 32 | 4 x u16 |
/// | `weights` | 40 | 4 x f32 |
///
/// Unskinned vertices carry zero weights, so one vertex format and one
/// buffer layout serve every mesh.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Pod, Zeroable)]
pub struct Vertex {
    pub position: [f32; 3],
    pub normal: [f32; 3],
    pub uv: [f32; 2],
    /// Indices into the mesh's skeleton.
    pub joints: [u16; 4],
    /// Joint weights, summing to 1 on skinned meshes.
    pub weights: [f32; 4],
}

impl Vertex {
    pub const POSITION_OFFSET: u32 = std::mem::offset_of!(Vertex, position) as u32;
    pub const NORMAL_OFFSET: u32 = std::mem::offset_of!(Vertex, normal) as u32;
    pub const UV_OFFSET: u32 = std::mem::offset_of!(Vertex, uv) as u32;
    pub const JOINTS_OFFSET: u32 = std::mem::offset_of!(Vertex, joints) as u32;
    pub const WEIGHTS_OFFSET: u32 = std::mem::offset_of!(Vertex, weights) as u32;
    pub const SIZE: u32 = std::mem::size_of::<Vertex>() as u32;

    /// An unskinned vertex.
    pub fn new(position: Vec3, normal: Vec3, uv: [f32; 2]) -> Self {
        Self {
            position: position.into(),
            normal: normal.into(),
            uv,
            ..Self::default()
        }
    }
}

/// A run of a mesh's index buffer drawn with one material.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Primitive {
    pub first_index: u32,
    pub index_count: u32,
    /// Index into [`Model::materials`]; `None` draws with
    /// [`Material::default`].
    pub material: Option<usize>,
}

/// An axis-aligned box.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Aabb {
    pub min: Vec3,
    pub max: Vec3,
}

impl Aabb {
    /// The box around `points`, or a zero box at the origin when empty.
    pub fn from_points(points: impl IntoIterator<Item = Vec3>) -> Self {
        let mut it = points.into_iter();
        let Some(first) = it.next() else {
            return Self {
                min: Vec3::ZERO,
                max: Vec3::ZERO,
            };
        };
        let (min, max) = it.fold((first, first), |(lo, hi), p| (lo.min(p), hi.max(p)));
        Self { min, max }
    }

    pub fn union(&self, other: &Self) -> Self {
        Self {
            min: self.min.min(other.min),
            max: self.max.max(other.max),
        }
    }

    pub fn center(&self) -> Vec3 {
        (self.min + self.max) * 0.5
    }

    pub fn size(&self) -> Vec3 {
        self.max - self.min
    }
}

/// Vertices and indices sharing one buffer pair, split into primitives.
#[derive(Clone, Debug, PartialEq)]
pub struct Mesh {
    /// The mesh's own name.
    pub name: String,
    /// The scene node that placed it; morph clips and pickers refer to it.
    pub node: String,
    pub vertices: Vec<Vertex>,
    /// Indices into `vertices`, three per counter-clockwise triangle.
    pub indices: Vec<u32>,
    pub primitives: Vec<Primitive>,
    /// Index into [`Model::skeletons`]. Skinned meshes stay in bind space;
    /// all others have their node transforms baked in.
    pub skin: Option<usize>,
    pub morphs: Vec<MorphTarget>,
    /// Bounds of the vertices as stored (bind space when skinned).
    pub bounds: Aabb,
}

impl Mesh {
    /// A mesh drawn as one primitive with the default material.
    pub fn new(name: impl Into<String>, vertices: Vec<Vertex>, indices: Vec<u32>) -> Self {
        let name = name.into();
        let bounds = Aabb::from_points(vertices.iter().map(|v| Vec3::from(v.position)));
        Self {
            node: name.clone(),
            name,
            primitives: vec![Primitive {
                first_index: 0,
                index_count: indices.len() as u32,
                material: None,
            }],
            vertices,
            indices,
            skin: None,
            morphs: Vec::new(),
            bounds,
        }
    }

    /// The morph target with this name.
    pub fn morph(&self, name: &str) -> Option<&MorphTarget> {
        self.morphs.iter().find(|m| m.name == name)
    }
}

/// How a material's alpha is used.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum AlphaMode {
    /// Alpha is ignored.
    Opaque,
    /// Fragments below the cutoff are discarded; the rest are opaque.
    Mask(f32),
    /// Alpha blends, which needs back-to-front drawing after opaque.
    Blend,
}

/// The surface of a primitive: a base colour and normal map, without
/// physically based lighting terms yet.
#[derive(Clone, Debug, PartialEq)]
pub struct Material {
    pub name: String,
    /// Linear RGBA, multiplied with the base colour texture.
    pub base_color: [f32; 4],
    /// Index into [`Model::textures`], sRGB.
    pub base_color_texture: Option<usize>,
    /// Index into [`Model::textures`], linear.
    pub normal_texture: Option<usize>,
    pub normal_scale: f32,
    pub alpha: AlphaMode,
    /// Draw back faces too, with flipped normals.
    pub double_sided: bool,
}

impl Default for Material {
    fn default() -> Self {
        Self {
            name: String::new(),
            base_color: [1.0; 4],
            base_color_texture: None,
            normal_texture: None,
            normal_scale: 1.0,
            alpha: AlphaMode::Opaque,
            double_sided: false,
        }
    }
}

/// Settings for loading a model.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct LoadOptions {
    /// Downscales any texture whose larger side exceeds this, keeping aspect.
    pub max_texture_size: Option<u32>,
}

/// Everything a glTF file holds that Stage draws or animates.
#[derive(Clone, Debug, Default)]
pub struct Model {
    pub meshes: Vec<Mesh>,
    pub materials: Vec<Material>,
    pub textures: Vec<Texture>,
    pub skeletons: Vec<Skeleton>,
    pub clips: Vec<Clip>,
}

impl Model {
    /// Loads a self-contained GLB (or a glTF with only embedded data).
    pub fn from_glb(bytes: &[u8]) -> Result<Self, String> {
        Self::from_glb_with(bytes, &LoadOptions::default())
    }

    /// [`Model::from_glb`] with options.
    pub fn from_glb_with(bytes: &[u8], options: &LoadOptions) -> Result<Self, String> {
        load::load(
            bytes,
            &mut |uri: &str| Err(format!("external file {uri:?} in a GLB load")),
            options,
        )
    }

    /// Loads a glTF or GLB, reading external buffers and images by their
    /// URI (relative, percent-decoded) through `read`. Going through the
    /// caller keeps file access (a virtual file system, an archive) its
    /// choice.
    pub fn from_gltf(
        bytes: &[u8],
        read: impl FnMut(&str) -> Result<Vec<u8>, String>,
    ) -> Result<Self, String> {
        Self::from_gltf_with(bytes, read, &LoadOptions::default())
    }

    /// [`Model::from_gltf`] with options.
    pub fn from_gltf_with(
        bytes: &[u8],
        mut read: impl FnMut(&str) -> Result<Vec<u8>, String>,
        options: &LoadOptions,
    ) -> Result<Self, String> {
        load::load(bytes, &mut read, options)
    }

    /// Bounds of all meshes as stored.
    pub fn bounds(&self) -> Option<Aabb> {
        self.meshes
            .iter()
            .map(|m| m.bounds)
            .reduce(|a, b| a.union(&b))
    }

    /// The clip with this name.
    pub fn clip(&self, name: &str) -> Option<&Clip> {
        self.clips.iter().find(|c| c.name == name)
    }
}
