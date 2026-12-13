//! Morph targets (blend shapes): named per-vertex offsets mixed by weight.

use std::collections::HashMap;

use crate::math::Vec3;

use super::Vertex;

/// One vertex's offset under a [`MorphTarget`] at full weight.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct MorphDelta {
    /// Index into the mesh's vertices.
    pub vertex: u32,
    pub position: Vec3,
    pub normal: Vec3,
}

/// A named shape, stored sparsely: a face shape moves a few hundred vertices
/// of a mesh with tens of thousands, so dense storage is mostly zeros.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct MorphTarget {
    pub name: String,
    /// The weight when nothing sets one.
    pub default_weight: f32,
    pub deltas: Vec<MorphDelta>,
}

/// Morph weights by target name, so one set drives every mesh that shares
/// the names (a face and its teeth, say).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct MorphWeights {
    map: HashMap<String, f32>,
}

impl MorphWeights {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn set(&mut self, name: &str, weight: f32) {
        match self.map.get_mut(name) {
            Some(w) => *w = weight,
            None => {
                self.map.insert(name.to_owned(), weight);
            }
        }
    }

    pub fn get(&self, name: &str) -> Option<f32> {
        self.map.get(name).copied()
    }

    /// Moves the named weight towards `weight` by `t`, from 0 when unset.
    pub fn blend(&mut self, name: &str, weight: f32, t: f32) {
        let old = self.get(name).unwrap_or(0.0);
        self.set(name, old + (weight - old) * t);
    }

    pub fn iter(&self) -> impl Iterator<Item = (&str, f32)> {
        self.map.iter().map(|(k, &v)| (k.as_str(), v))
    }

    pub fn clear(&mut self) {
        self.map.clear();
    }
}

/// Applies weighted targets to a mesh's vertices on the CPU, writing the
/// morphed positions and renormalised normals. A target missing from
/// `weights` uses its default weight.
///
/// `positions` and `normals` must hold one entry per vertex.
pub fn apply_morphs(
    vertices: &[Vertex],
    targets: &[MorphTarget],
    weights: &MorphWeights,
    positions: &mut [[f32; 3]],
    normals: &mut [[f32; 3]],
) {
    for ((p, n), v) in positions.iter_mut().zip(normals.iter_mut()).zip(vertices) {
        *p = v.position;
        *n = v.normal;
    }
    let mut touched = false;
    for t in targets {
        let w = weights.get(&t.name).unwrap_or(t.default_weight);
        if w == 0.0 {
            continue;
        }
        touched = true;
        for d in &t.deltas {
            let i = d.vertex as usize;
            positions[i] = (Vec3::from(positions[i]) + d.position * w).into();
            normals[i] = (Vec3::from(normals[i]) + d.normal * w).into();
        }
    }
    if touched {
        for n in normals.iter_mut() {
            *n = Vec3::from(*n).normalize_or_zero().into();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn applies_named_weights_sparsely() {
        let vertices = vec![
            Vertex {
                normal: [0.0, 1.0, 0.0],
                ..Vertex::default()
            };
            3
        ];
        let targets = vec![
            MorphTarget {
                name: "smile".into(),
                default_weight: 0.0,
                deltas: vec![MorphDelta {
                    vertex: 1,
                    position: Vec3::new(2.0, 0.0, 0.0),
                    normal: Vec3::new(1.0, -1.0, 0.0),
                }],
            },
            MorphTarget {
                name: "blink".into(),
                default_weight: 1.0,
                deltas: vec![MorphDelta {
                    vertex: 2,
                    position: Vec3::new(0.0, 0.0, -1.0),
                    normal: Vec3::ZERO,
                }],
            },
        ];
        let mut weights = MorphWeights::new();
        weights.set("smile", 0.5);
        weights.set("unrelated", 1.0);
        let mut pos = vec![[9.0; 3]; 3];
        let mut nrm = vec![[9.0; 3]; 3];
        apply_morphs(&vertices, &targets, &weights, &mut pos, &mut nrm);
        assert_eq!(pos[0], [0.0, 0.0, 0.0]);
        assert_eq!(pos[1], [1.0, 0.0, 0.0]);
        // Unset "blink" falls back to its default weight of 1.
        assert_eq!(pos[2], [0.0, 0.0, -1.0]);
        let n = Vec3::from(nrm[1]);
        assert!((n.length() - 1.0).abs() < 1e-5);
        assert!(
            n.abs_diff_eq(Vec3::new(1.0, 1.0, 0.0).normalize(), 1e-5),
            "{n}"
        );
    }
}
