//! 3D linear algebra, and Vulkan's clip-space conventions.
//!
//! [`glam`] is re-exported wholesale, so `use stage::math::{Mat4, Vec3}` and a
//! consumer cannot end up holding a second, incompatible copy of it.
//!
//! On top of that sit the projection matrices, which are the part worth naming.
//! Vulkan's clip space differs from the OpenGL one most examples assume in two
//! ways — depth runs 0..1 rather than -1..1, and +Y points *down*. Miss the
//! second and a scene renders perfectly, upside down, with every winding order
//! inverted, which then reads as a back-face culling bug rather than a
//! projection one.
//!
//! glam handles both in `glam::camera::rh::proj::vulkan`. These are thin
//! forwards to it: shorter to reach for, and one place to fix when glam moves
//! them again — it deprecated the previous spelling in 0.33. All of them take a
//! right-handed, Y-up view space, which is what [`look_at`] produces.
//!
//! [`crate::geom`] is the unrelated 2D leaf — `Point` and `Rect`, in logical
//! pixels, with no dependency on this or on glam.

pub use glam::*;

use glam::camera::rh::proj::vulkan;
use glam::camera::rh::view;

/// Right-handed perspective projection for Vulkan. `fov_y` is in radians,
/// `aspect` is width/height.
pub fn perspective(fov_y: f32, aspect: f32, near: f32, far: f32) -> Mat4 {
    vulkan::perspective(fov_y, aspect, near, far)
}

/// [`perspective`] with the depth range reversed: `near` maps to 1.0, and the
/// far plane — at infinity — to 0.0.
///
/// Worth preferring for a 3D scene. Floating-point depth carries most of its
/// precision near zero, and a conventional projection spends that precision on
/// the far plane where it is least useful; reversing it puts the fine
/// resolution close to the camera and largely removes distant z-fighting. It
/// costs nothing here — [`Gfx::depth_format`](crate::Gfx::depth_format) is
/// already `D32_SFLOAT`.
///
/// Pair it with [`Depth::ReverseTestWrite`](crate::Depth::ReverseTestWrite) and
/// a depth clear of 0.0:
///
/// ```ignore
/// f.pass(Screen).depth_clear(&depth, 0.0).record(..)
/// ```
pub fn perspective_reverse(fov_y: f32, aspect: f32, near: f32) -> Mat4 {
    vulkan::perspective_infinite_reverse(fov_y, aspect, near)
}

/// Right-handed view matrix looking from `eye` towards `center`.
///
/// The companion to the projections above: they expect a right-handed, Y-up
/// view space, and this is what produces one.
pub fn look_at(eye: Vec3, center: Vec3, up: Vec3) -> Mat4 {
    view::look_at_mat4(eye, center, up)
}

/// [`look_at`] by direction rather than target — for a camera that carries an
/// orientation instead of a focus point.
pub fn look_to(eye: Vec3, dir: Vec3, up: Vec3) -> Mat4 {
    view::look_to_mat4(eye, dir, up)
}

/// Right-handed orthographic projection for Vulkan.
pub fn orthographic(left: f32, right: f32, bottom: f32, top: f32, near: f32, far: f32) -> Mat4 {
    vulkan::orthographic(left, right, bottom, top, near, far)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Guards the two conventions this module exists to pin down, so a glam
    /// upgrade that changed either would fail here rather than in a renderer.
    #[test]
    fn perspective_maps_vulkan_clip_space() {
        let proj = perspective(60f32.to_radians(), 16.0 / 9.0, 0.1, 100.0);
        let near = proj * Vec4::new(0.0, 0.0, -0.1, 1.0);
        let far = proj * Vec4::new(0.0, 0.0, -100.0, 1.0);
        assert!(
            (near.z / near.w).abs() < 1e-4,
            "near -> {}",
            near.z / near.w
        );
        assert!(
            (far.z / far.w - 1.0).abs() < 1e-4,
            "far -> {}",
            far.z / far.w
        );

        // A point above the camera axis must land in negative (upper) clip Y.
        let up = proj * Vec4::new(0.0, 1.0, -1.0, 1.0);
        assert!(
            up.y / up.w < 0.0,
            "+Y should map downward, got {}",
            up.y / up.w
        );
    }

    #[test]
    fn reverse_perspective_puts_near_at_one() {
        let proj = perspective_reverse(60f32.to_radians(), 1.0, 0.1);
        let near = proj * Vec4::new(0.0, 0.0, -0.1, 1.0);
        assert!(
            (near.z / near.w - 1.0).abs() < 1e-4,
            "near -> {}",
            near.z / near.w
        );
        let far = proj * Vec4::new(0.0, 0.0, -10_000.0, 1.0);
        assert!(far.z / far.w < 1e-3, "far -> {}", far.z / far.w);
    }

    /// A camera on +Z looking at the origin puts a point on -Z in front of it,
    /// which in a right-handed view space means negative view-space Z.
    #[test]
    fn look_at_builds_a_right_handed_view() {
        let v = look_at(Vec3::new(0.0, 0.0, 4.0), Vec3::ZERO, Vec3::Y);
        let p = v * Vec4::new(0.0, 0.0, 0.0, 1.0);
        assert!(
            (p.z + 4.0).abs() < 1e-4,
            "origin should sit at z = -4, got {}",
            p.z
        );
    }

    #[test]
    fn orthographic_flips_y_too() {
        let proj = orthographic(-1.0, 1.0, -1.0, 1.0, 0.0, 1.0);
        let up = proj * Vec4::new(0.0, 1.0, 0.0, 1.0);
        assert!(up.y < 0.0, "+Y should map downward, got {}", up.y);
    }
}
