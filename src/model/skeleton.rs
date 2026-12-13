//! Joint hierarchies, poses, and the skinning matrices a renderer uploads.

use std::collections::HashMap;

use crate::math::{Mat4, Quat, Vec3};

/// A translation, rotation and scale: the form animation channels write, and
/// the only one that blends cleanly (matrices do not interpolate).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Transform {
    pub translation: Vec3,
    pub rotation: Quat,
    pub scale: Vec3,
}

impl Transform {
    pub const IDENTITY: Self = Self {
        translation: Vec3::ZERO,
        rotation: Quat::IDENTITY,
        scale: Vec3::ONE,
    };

    /// Decomposes an affine matrix. Shear is lost, which glTF forbids anyway.
    pub fn from_matrix(m: Mat4) -> Self {
        let (scale, rotation, translation) = m.to_scale_rotation_translation();
        Self {
            translation,
            rotation,
            scale,
        }
    }

    /// The matrix that scales, then rotates, then translates.
    pub fn matrix(&self) -> Mat4 {
        Mat4::from_scale_rotation_translation(self.scale, self.rotation, self.translation)
    }

    /// Blends towards `other`: linear for translation and scale, shortest-arc
    /// slerp for rotation.
    pub fn lerp(&self, other: &Self, t: f32) -> Self {
        Self {
            translation: self.translation.lerp(other.translation, t),
            rotation: self.rotation.slerp(other.rotation, t),
            scale: self.scale.lerp(other.scale, t),
        }
    }
}

impl Default for Transform {
    fn default() -> Self {
        Self::IDENTITY
    }
}

/// One bone of a [`Skeleton`].
#[derive(Clone, Debug, PartialEq)]
pub struct Joint {
    /// The name clips bind to.
    pub name: String,
    /// Index of the parent joint, always lower than this joint's own index.
    pub parent: Option<usize>,
    /// The local transform when no clip drives the joint.
    pub rest: Transform,
    /// Takes a bind-space vertex into this joint's space.
    pub inverse_bind: Mat4,
}

/// A joint hierarchy in topological order: every parent comes before its
/// children, so world transforms resolve in one forward pass.
#[derive(Clone, Debug, Default)]
pub struct Skeleton {
    pub name: String,
    joints: Vec<Joint>,
    by_name: HashMap<String, usize>,
}

impl Skeleton {
    /// Builds a skeleton from joints in any order, where `parent` indexes the
    /// given list. Returns the skeleton and, for each given joint, its new
    /// index, so vertex joint indices can be remapped.
    ///
    /// glTF does not promise parents before children, hence the sort.
    pub fn new(name: impl Into<String>, joints: Vec<Joint>) -> Result<(Self, Vec<usize>), String> {
        let n = joints.len();
        let mut depth = vec![usize::MAX; n];
        for start in 0..n {
            // Walk up to a root or an already-placed joint, then place the chain.
            let mut chain = Vec::new();
            let mut j = start;
            let base = loop {
                if depth[j] != usize::MAX {
                    break depth[j] + 1;
                }
                if chain.len() >= n {
                    return Err(format!(
                        "joint {:?} is in a parent cycle",
                        joints[start].name
                    ));
                }
                chain.push(j);
                match joints[j].parent {
                    Some(p) if p >= n => {
                        return Err(format!(
                            "joint {:?} has parent {p} out of range",
                            joints[j].name
                        ))
                    }
                    Some(p) => j = p,
                    None => break 0,
                }
            };
            for (k, &c) in chain.iter().rev().enumerate() {
                depth[c] = base + k;
            }
        }

        let mut order: Vec<usize> = (0..n).collect();
        order.sort_by_key(|&i| depth[i]);
        let mut remap = vec![0; n];
        for (new, &old) in order.iter().enumerate() {
            remap[old] = new;
        }
        let mut slots: Vec<Option<Joint>> = joints.into_iter().map(Some).collect();
        let sorted: Vec<Joint> = order
            .iter()
            .map(|&old| {
                let mut j = slots[old].take().expect("each joint moves once");
                j.parent = j.parent.map(|p| remap[p]);
                j
            })
            .collect();

        let mut by_name = HashMap::with_capacity(n);
        for (i, j) in sorted.iter().enumerate() {
            by_name.entry(j.name.clone()).or_insert(i);
        }
        let skeleton = Self {
            name: name.into(),
            joints: sorted,
            by_name,
        };
        Ok((skeleton, remap))
    }

    /// Joints in topological order.
    pub fn joints(&self) -> &[Joint] {
        &self.joints
    }

    pub fn len(&self) -> usize {
        self.joints.len()
    }

    pub fn is_empty(&self) -> bool {
        self.joints.is_empty()
    }

    /// The first joint with this name.
    pub fn find(&self, name: &str) -> Option<usize> {
        self.by_name.get(name).copied()
    }

    /// Every joint at its rest transform.
    pub fn rest_pose(&self) -> Pose {
        Pose {
            joints: self.joints.iter().map(|j| j.rest).collect(),
        }
    }

    /// Model-space transform of each joint. `out` must hold one per joint.
    pub fn world_matrices(&self, pose: &Pose, out: &mut [Mat4]) {
        for (i, j) in self.joints.iter().enumerate() {
            let local = pose.joints[i].matrix();
            out[i] = match j.parent {
                Some(p) => out[p] * local,
                None => local,
            };
        }
    }

    /// The per-joint matrices a skinning shader multiplies bind-space
    /// vertices by. `out` must hold one per joint.
    pub fn skinning_matrices(&self, pose: &Pose, out: &mut [Mat4]) {
        self.world_matrices(pose, out);
        for (m, j) in out.iter_mut().zip(&self.joints) {
            *m *= j.inverse_bind;
        }
    }

    /// Marks `root` and all its descendants, for masking a layer to a limb.
    pub fn subtree(&self, root: usize) -> Vec<bool> {
        let mut mask = vec![false; self.joints.len()];
        mask[root] = true;
        for i in root + 1..self.joints.len() {
            if let Some(p) = self.joints[i].parent {
                mask[i] = mask[p];
            }
        }
        mask
    }
}

/// The local transform of every joint of a skeleton, by joint index.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Pose {
    pub joints: Vec<Transform>,
}

#[cfg(test)]
mod tests {
    use super::*;

    fn joint(name: &str, parent: Option<usize>, t: Vec3) -> Joint {
        Joint {
            name: name.into(),
            parent,
            rest: Transform {
                translation: t,
                ..Transform::IDENTITY
            },
            inverse_bind: Mat4::IDENTITY,
        }
    }

    #[test]
    fn sorts_parents_before_children() {
        // Given as grandchild, child, root.
        let joints = vec![
            joint("hand", Some(1), Vec3::X),
            joint("arm", Some(2), Vec3::X),
            joint("root", None, Vec3::ZERO),
            joint("head", Some(2), Vec3::Y),
        ];
        let (s, remap) = Skeleton::new("s", joints).unwrap();
        for (i, j) in s.joints().iter().enumerate() {
            if let Some(p) = j.parent {
                assert!(p < i, "{} parent {p} after it at {i}", j.name);
            }
        }
        assert_eq!(s.joints()[remap[2]].name, "root");
        assert_eq!(s.joints()[remap[0]].name, "hand");
        assert_eq!(s.joints()[remap[0]].parent, Some(remap[1]));
        assert_eq!(s.find("head"), Some(remap[3]));
    }

    #[test]
    fn rejects_cycles() {
        let joints = vec![joint("a", Some(1), Vec3::X), joint("b", Some(0), Vec3::X)];
        assert!(Skeleton::new("s", joints).is_err());
    }

    /// With inverse binds taken from the rest pose, skinning at rest must not
    /// move a vertex.
    #[test]
    fn rest_pose_skins_to_identity() {
        let joints = vec![
            joint("root", None, Vec3::new(0.0, 1.0, 0.0)),
            Joint {
                rest: Transform {
                    translation: Vec3::new(0.0, 2.0, 0.0),
                    rotation: Quat::from_rotation_z(0.7),
                    scale: Vec3::splat(1.5),
                },
                ..joint("spine", Some(0), Vec3::ZERO)
            },
        ];
        let (mut s, _) = Skeleton::new("s", joints).unwrap();
        let mut world = vec![Mat4::IDENTITY; s.len()];
        s.world_matrices(&s.rest_pose(), &mut world);
        for (j, w) in s.joints.iter_mut().zip(&world) {
            j.inverse_bind = w.inverse();
        }
        let mut skin = vec![Mat4::ZERO; s.len()];
        s.skinning_matrices(&s.rest_pose(), &mut skin);
        for m in skin {
            assert!(m.abs_diff_eq(Mat4::IDENTITY, 1e-5), "{m}");
        }
    }

    #[test]
    fn subtree_masks_descendants_only() {
        let joints = vec![
            joint("root", None, Vec3::ZERO),
            joint("spine", Some(0), Vec3::Y),
            joint("arm", Some(1), Vec3::X),
            joint("hand", Some(2), Vec3::X),
            joint("leg", Some(0), -Vec3::Y),
        ];
        let (s, _) = Skeleton::new("s", joints).unwrap();
        let mask = s.subtree(s.find("arm").unwrap());
        let names: Vec<&str> = (0..s.len())
            .filter(|&i| mask[i])
            .map(|i| s.joints()[i].name.as_str())
            .collect();
        assert_eq!(names, ["arm", "hand"]);
    }
}
