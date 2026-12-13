//! Procedural meshes for debugging, placeholders and collision previews.
//!
//! All are centred on the origin, Y up, with counter-clockwise outward
//! triangles, in the same vertex format as loaded models.

use std::collections::HashMap;
use std::f32::consts::{PI, TAU};

use crate::math::{Vec2, Vec3};

use super::{Mesh, Vertex};

/// A cube with edges of `size`, with flat faces (24 vertices).
pub fn cube(size: f32) -> Mesh {
    let h = size * 0.5;
    let mut vertices = Vec::with_capacity(24);
    let mut indices = Vec::with_capacity(36);
    for axis in [Vec3::X, Vec3::Y, Vec3::Z] {
        for n in [axis, -axis] {
            // Two edges spanning the face, ordered so u x v = n.
            let u = n.any_orthogonal_vector().normalize();
            let v = n.cross(u);
            let base = vertices.len() as u32;
            for (su, sv) in [(-1.0, -1.0), (1.0, -1.0), (1.0, 1.0), (-1.0, 1.0)] {
                let p = (n + u * su + v * sv) * h;
                vertices.push(Vertex::new(p, n, [(su + 1.0) * 0.5, (1.0 - sv) * 0.5]));
            }
            indices.extend([0, 1, 2, 0, 2, 3].map(|i| base + i));
        }
    }
    Mesh::new("cube", vertices, indices)
}

/// A flat `width` by `depth` rectangle on the XZ plane facing +Y, split into
/// `divisions` squares per side so it can be lit or displaced per vertex.
pub fn plane(width: f32, depth: f32, divisions: u32) -> Mesh {
    let n = divisions.max(1);
    let mut vertices = Vec::with_capacity(((n + 1) * (n + 1)) as usize);
    for z in 0..=n {
        for x in 0..=n {
            let (u, v) = (x as f32 / n as f32, z as f32 / n as f32);
            let p = Vec3::new((u - 0.5) * width, 0.0, (v - 0.5) * depth);
            vertices.push(Vertex::new(p, Vec3::Y, [u, v]));
        }
    }
    let mut indices = Vec::with_capacity((n * n * 6) as usize);
    let at = |x: u32, z: u32| z * (n + 1) + x;
    for z in 0..n {
        for x in 0..n {
            let (a, b, c, d) = (at(x, z), at(x + 1, z), at(x + 1, z + 1), at(x, z + 1));
            indices.extend([a, d, c, a, c, b]);
        }
    }
    Mesh::new("plane", vertices, indices)
}

/// A latitude-longitude sphere. Its UVs map an equirectangular image
/// without distortion at the equator; detail bunches at the poles.
pub fn uv_sphere(radius: f32, segments: u32, rings: u32) -> Mesh {
    let rings = rings.max(2);
    let profile = (0..=rings)
        .map(|i| {
            let a = i as f32 / rings as f32 * PI;
            let n = Vec2::new(a.sin(), a.cos());
            (n * radius, n, i as f32 / rings as f32)
        })
        .collect::<Vec<_>>();
    let mut mesh = revolve(&profile, segments.max(3));
    mesh.name = "uv_sphere".into();
    mesh.node = mesh.name.clone();
    mesh
}

/// A pill: a cylinder of `height` between its cap centres, capped with
/// hemispheres of `radius`. Total height is `height + 2 * radius`.
pub fn capsule(radius: f32, height: f32, segments: u32, rings: u32) -> Mesh {
    let half_rings = rings.max(2).div_ceil(2);
    let h = height * 0.5;
    let total = height + PI * radius;
    let mut profile = Vec::with_capacity(2 * half_rings as usize + 2);
    // Arc length along the profile drives V, so the texture does not stretch.
    for (cap, y) in [(0, h), (1, -h)] {
        for i in 0..=half_rings {
            let a = (cap * half_rings + i) as f32 / (2 * half_rings) as f32 * PI;
            let n = Vec2::new(a.sin(), a.cos());
            let s = a * radius + if cap == 1 { height } else { 0.0 };
            profile.push((n * radius + Vec2::new(0.0, y), n, s / total));
        }
    }
    let mut mesh = revolve(&profile, segments.max(3));
    mesh.name = "capsule".into();
    mesh.node = mesh.name.clone();
    mesh
}

/// Spins a top-to-bottom profile of (radius-height point, normal, v) about
/// Y. The first and last points must sit on the axis: they close as fans,
/// avoiding the zero-area triangles a plain grid puts at the poles.
fn revolve(profile: &[(Vec2, Vec2, f32)], segments: u32) -> Mesh {
    let cols = segments + 1;
    let mut vertices = Vec::with_capacity(profile.len() * cols as usize);
    for &(p, n, v) in profile {
        for s in 0..=segments {
            let u = s as f32 / segments as f32;
            let (sin, cos) = (u * TAU).sin_cos();
            // Turning from +Z towards +X keeps the triangles below outward.
            let dir = Vec3::new(sin, 0.0, cos);
            let pos = dir * p.x + Vec3::Y * p.y;
            let nrm = dir * n.x + Vec3::Y * n.y;
            vertices.push(Vertex::new(
                pos,
                nrm.normalize_or(Vec3::Y * n.y.signum()),
                [u, v],
            ));
        }
    }
    let rows = profile.len() as u32 - 1;
    let at = |r: u32, s: u32| r * cols + s;
    let mut indices = Vec::new();
    for r in 0..rows {
        for s in 0..segments {
            let (a, b, c, d) = (at(r, s), at(r, s + 1), at(r + 1, s + 1), at(r + 1, s));
            if r != 0 {
                indices.extend([a, d, b]);
            }
            if r != rows - 1 {
                indices.extend([b, d, c]);
            }
        }
    }
    Mesh::new("revolved", vertices, indices)
}

/// A geodesic sphere: an icosahedron with each triangle split into four
/// `subdivisions` times. Triangles stay near-equal in area, unlike
/// [`uv_sphere`]. Vertices are shared, so texture coordinates wrap badly
/// across one seam; it is meant for untextured use.
pub fn ico_sphere(radius: f32, subdivisions: u32) -> Mesh {
    let t = (1.0 + 5f32.sqrt()) * 0.5;
    let mut points: Vec<Vec3> = [
        (-1.0, t, 0.0),
        (1.0, t, 0.0),
        (-1.0, -t, 0.0),
        (1.0, -t, 0.0),
        (0.0, -1.0, t),
        (0.0, 1.0, t),
        (0.0, -1.0, -t),
        (0.0, 1.0, -t),
        (t, 0.0, -1.0),
        (t, 0.0, 1.0),
        (-t, 0.0, -1.0),
        (-t, 0.0, 1.0),
    ]
    .into_iter()
    .map(|(x, y, z)| Vec3::new(x, y, z).normalize())
    .collect();
    let mut faces: Vec<[u32; 3]> = vec![
        [0, 11, 5],
        [0, 5, 1],
        [0, 1, 7],
        [0, 7, 10],
        [0, 10, 11],
        [1, 5, 9],
        [5, 11, 4],
        [11, 10, 2],
        [10, 7, 6],
        [7, 1, 8],
        [3, 9, 4],
        [3, 4, 2],
        [3, 2, 6],
        [3, 6, 8],
        [3, 8, 9],
        [4, 9, 5],
        [2, 4, 11],
        [6, 2, 10],
        [8, 6, 7],
        [9, 8, 1],
    ];
    for _ in 0..subdivisions {
        let mut mid: HashMap<(u32, u32), u32> = HashMap::new();
        let mut split = |a: u32, b: u32, points: &mut Vec<Vec3>| {
            *mid.entry((a.min(b), a.max(b))).or_insert_with(|| {
                points.push(((points[a as usize] + points[b as usize]) * 0.5).normalize());
                points.len() as u32 - 1
            })
        };
        faces = faces
            .iter()
            .flat_map(|&[a, b, c]| {
                let ab = split(a, b, &mut points);
                let bc = split(b, c, &mut points);
                let ca = split(c, a, &mut points);
                [[a, ab, ca], [b, bc, ab], [c, ca, bc], [ab, bc, ca]]
            })
            .collect();
    }
    let vertices = points
        .iter()
        .map(|&n| {
            let uv = [0.5 + n.x.atan2(n.z) / TAU, n.y.acos() / PI];
            Vertex::new(n * radius, n, uv)
        })
        .collect();
    Mesh::new("ico_sphere", vertices, faces.concat())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Welds vertices by position, then checks every edge is shared by
    /// exactly two triangles running it in opposite directions: a closed,
    /// consistently wound surface. Also checks each triangle faces away
    /// from the centre, which holds for these convex shapes.
    fn assert_closed(m: &Mesh) {
        assert_eq!(m.indices.len() % 3, 0);
        assert!(m.indices.iter().all(|&i| (i as usize) < m.vertices.len()));
        let key = |i: u32| {
            Vec3::from(m.vertices[i as usize].position)
                .to_array()
                .map(|c| (c * 1e4).round() as i64)
        };
        let mut ids: HashMap<[i64; 3], u32> = HashMap::new();
        let welded: Vec<u32> = m
            .indices
            .iter()
            .map(|&i| {
                let n = ids.len() as u32;
                *ids.entry(key(i)).or_insert(n)
            })
            .collect();
        let mut edges: HashMap<(u32, u32), i32> = HashMap::new();
        for (t, w) in m.indices.chunks_exact(3).zip(welded.chunks_exact(3)) {
            assert!(
                w[0] != w[1] && w[1] != w[2] && w[2] != w[0],
                "degenerate triangle in {}",
                m.name
            );
            for k in 0..3 {
                *edges.entry((w[k], w[(k + 1) % 3])).or_default() += 1;
            }
            let [a, b, c] = [t[0], t[1], t[2]].map(|i| Vec3::from(m.vertices[i as usize].position));
            let n = (b - a).cross(c - a);
            assert!(
                n.dot((a + b + c) / 3.0) > 0.0,
                "inward triangle in {}",
                m.name
            );
        }
        for (&(a, b), &count) in &edges {
            assert_eq!(count, 1, "edge used twice the same way in {}", m.name);
            assert_eq!(edges.get(&(b, a)), Some(&1), "open edge in {}", m.name);
        }
        for v in &m.vertices {
            assert!((Vec3::from(v.normal).length() - 1.0).abs() < 1e-4);
        }
    }

    #[test]
    fn shapes_are_closed_and_outward() {
        assert_closed(&cube(2.0));
        assert_closed(&uv_sphere(1.0, 16, 8));
        assert_closed(&ico_sphere(1.0, 2));
        assert_closed(&capsule(0.5, 1.0, 12, 6));
    }

    #[test]
    fn shape_sizes() {
        let c = cube(2.0);
        assert_eq!((c.vertices.len(), c.indices.len()), (24, 36));
        assert_eq!(c.bounds.size(), Vec3::splat(2.0));
        assert_eq!(ico_sphere(1.0, 1).indices.len(), 80 * 3);
        let cap = capsule(0.5, 1.0, 12, 6);
        assert!((cap.bounds.size().y - 2.0).abs() < 1e-5);
        assert!((cap.bounds.size().x - 1.0).abs() < 1e-5);
    }

    #[test]
    fn plane_faces_up() {
        let p = plane(4.0, 2.0, 3);
        assert_eq!(p.indices.len(), 3 * 3 * 6);
        for t in p.indices.chunks_exact(3) {
            let [a, b, c] = [t[0], t[1], t[2]].map(|i| Vec3::from(p.vertices[i as usize].position));
            assert!((b - a).cross(c - a).y > 0.0);
        }
        assert_eq!(p.bounds.size(), Vec3::new(4.0, 0.0, 2.0));
    }
}
