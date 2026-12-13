//! What an app hands the engine to draw in 3D: models placed in the world,
//! posed and shaped, seen through a camera under a light.
//!
//! The engine keeps each [`Model`] once and draws it by [`ModelId`] as many
//! times as the app places it, so a crowd of one character costs one upload.
//! Animation stays on the app's side: it steps an
//! [`Animator`](crate::model::Animator) and passes the pose it produces with
//! each [`Instance`]. 3D draws sit behind the frame's 2D draws, inside the
//! letterboxed app area.

use crate::camera::Camera;
use crate::math::{Mat4, Vec3};
use crate::model::{AlphaMode, Material, Mesh, Model, MorphWeights};

/// A model the engine holds, by the order it was added.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct ModelId(pub usize);

/// One directional light, like the sun, and the light that fills shadows.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Light {
    /// Which way the light travels.
    pub direction: Vec3,
    /// Linear RGB, 1.0 as bright as white.
    pub color: [f32; 3],
    pub ambient: [f32; 3],
}

impl Default for Light {
    /// Afternoon sun from over the viewer's left shoulder.
    fn default() -> Light {
        Light {
            direction: Vec3::new(0.4, -1.0, -0.5).normalize(),
            color: [1.0, 0.97, 0.92],
            ambient: [0.22, 0.24, 0.3],
        }
    }
}

/// The frame's camera and light, and where on screen the 3D goes.
#[derive(Clone, Copy, Debug)]
pub struct Scene3d {
    pub camera: Camera,
    pub light: Light,
    /// The box the 3D is drawn into, as x, y, width and height in app
    /// pixels, at that box's shape: such as an editor's viewport among its
    /// panels. `None` is the app's whole space.
    pub viewport: Option<[f32; 4]>,
}

/// A model placed in the world for one frame.
#[derive(Clone, Debug)]
pub struct Instance {
    pub model: ModelId,
    pub transform: Mat4,
    /// Skinning matrices for each of the model's skeletons, as an
    /// [`Animator`](crate::model::Animator) produces them. Empty draws the
    /// bind pose.
    pub joints: Vec<Vec<Mat4>>,
    /// Morph target weights by name; meshes without them draw unmorphed.
    pub morphs: Option<MorphWeights>,
    /// Multiplies every material's colour, with alpha: linear RGBA.
    pub tint: [f32; 4],
}

impl Instance {
    pub fn new(model: ModelId, transform: Mat4) -> Instance {
        Instance {
            model,
            transform,
            joints: Vec::new(),
            morphs: None,
            tint: [1.0; 4],
        }
    }
}

/// A model of one mesh in one flat colour: for procedural shapes, debug
/// markers and placeholders.
pub fn solid(mesh: Mesh, color: [f32; 4]) -> Model {
    let mut mesh = mesh;
    for p in &mut mesh.primitives {
        p.material = Some(0);
    }
    Model {
        meshes: vec![mesh],
        materials: vec![Material {
            name: "solid".into(),
            base_color: color,
            base_color_texture: None,
            normal_texture: None,
            normal_scale: 1.0,
            alpha: if color[3] < 1.0 {
                AlphaMode::Blend
            } else {
                AlphaMode::Opaque
            },
            double_sided: false,
        }],
        textures: Vec::new(),
        skeletons: Vec::new(),
        clips: Vec::new(),
    }
}

/// A model read from the app's files: `.glb`, or `.gltf` with its buffers
/// and images beside it.
pub fn load(vfs: &crate::vfs::Vfs, name: &str) -> Result<Model, String> {
    let bytes = vfs.read(name)?;
    let lower = name.to_ascii_lowercase();
    if lower.ends_with(".gltf") {
        let dir = name.rsplit_once('/').map_or("", |(d, _)| d);
        Model::from_gltf(&bytes, |uri| {
            let path = if dir.is_empty() {
                uri.to_string()
            } else {
                format!("{dir}/{uri}")
            };
            vfs.read(&path)
        })
    } else {
        Model::from_glb(&bytes)
    }
    .map_err(|e| format!("{name}: {e}"))
}
