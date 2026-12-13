//! 3D cameras: view and reverse-Z projection matrices, orbit and fly
//! controls, and the inverse mapping from screen to world for picking.
//!
//! Screen points are in pixels from the top-left corner, Y down, which is
//! also the direction of Vulkan's clip-space Y, so no flip sits between them.
//! Depth is the reverse-Z value the projection writes: 1 at the near plane,
//! falling towards 0 at infinity.

use crate::math::{self, Mat4, Quat, Vec2, Vec3, Vec4};

/// A ray, for picking.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Ray {
    pub origin: Vec3,
    /// Unit length.
    pub direction: Vec3,
}

impl Ray {
    /// The point `t` units along the ray.
    pub fn at(&self, t: f32) -> Vec3 {
        self.origin + self.direction * t
    }

    /// Distance along the ray to the plane through `point` with `normal`,
    /// or `None` when parallel or behind.
    pub fn intersect_plane(&self, point: Vec3, normal: Vec3) -> Option<f32> {
        let d = self.direction.dot(normal);
        if d.abs() < 1e-8 {
            return None;
        }
        let t = (point - self.origin).dot(normal) / d;
        (t >= 0.0).then_some(t)
    }
}

/// A perspective camera: where it is, which way it faces, and its lens.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Camera {
    pub position: Vec3,
    pub rotation: Quat,
    /// Vertical field of view in radians.
    pub fov_y: f32,
    /// Distance to the near plane. Reverse-Z keeps depth precise even with
    /// a small value, and there is no far plane.
    pub near: f32,
}

impl Default for Camera {
    fn default() -> Self {
        Self {
            position: Vec3::new(0.0, 0.0, 5.0),
            rotation: Quat::IDENTITY,
            fov_y: 60f32.to_radians(),
            near: 0.05,
        }
    }
}

impl Camera {
    /// A camera at `eye` facing `target`, Y up.
    pub fn looking_at(eye: Vec3, target: Vec3) -> Self {
        let view = math::look_at(eye, target, Vec3::Y);
        Self {
            position: eye,
            rotation: Quat::from_mat4(&view.inverse()),
            ..Self::default()
        }
    }

    /// The direction the camera faces (its -Z axis).
    pub fn forward(&self) -> Vec3 {
        self.rotation * Vec3::NEG_Z
    }

    pub fn right(&self) -> Vec3 {
        self.rotation * Vec3::X
    }

    pub fn up(&self) -> Vec3 {
        self.rotation * Vec3::Y
    }

    /// World to view space.
    pub fn view(&self) -> Mat4 {
        Mat4::from_rotation_translation(self.rotation, self.position).inverse()
    }

    /// View to clip space, reverse-Z with an infinite far plane. Pair it with
    /// a depth clear of 0 and a greater-than depth test.
    pub fn projection(&self, aspect: f32) -> Mat4 {
        math::perspective_reverse(self.fov_y, aspect, self.near)
    }

    /// World to clip space for a viewport of `size` pixels.
    pub fn view_projection(&self, size: Vec2) -> Mat4 {
        self.projection(size.x / size.y) * self.view()
    }

    /// Where a world point lands: screen pixels and depth. `None` when it is
    /// behind the camera.
    pub fn project(&self, world: Vec3, size: Vec2) -> Option<Vec3> {
        let clip = self.view_projection(size) * world.extend(1.0);
        if clip.w <= 0.0 {
            return None;
        }
        let ndc = clip.truncate() / clip.w;
        Some(Vec3::new(
            (ndc.x + 1.0) * 0.5 * size.x,
            (ndc.y + 1.0) * 0.5 * size.y,
            ndc.z,
        ))
    }

    /// The world point at a screen pixel and depth, as read back from a
    /// depth buffer. Depth 0 is infinitely far and has no point.
    pub fn unproject(&self, screen: Vec2, depth: f32, size: Vec2) -> Vec3 {
        let ndc = Vec4::new(
            screen.x / size.x * 2.0 - 1.0,
            screen.y / size.y * 2.0 - 1.0,
            depth,
            1.0,
        );
        let p = self.view_projection(size).inverse() * ndc;
        p.truncate() / p.w
    }

    /// The ray from the near plane through a screen pixel.
    pub fn ray(&self, screen: Vec2, size: Vec2) -> Ray {
        let near = self.unproject(screen, 1.0, size);
        let far = self.unproject(screen, 0.5, size);
        Ray {
            origin: near,
            direction: (far - near).normalize(),
        }
    }
}

/// A camera circling a target, as in model viewers and editors.
///
/// Yaw 0 and pitch 0 put the camera on the target's +Z side; positive pitch
/// raises it to look down.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct OrbitCamera {
    pub target: Vec3,
    /// Radians about Y.
    pub yaw: f32,
    /// Radians above the horizon, kept short of straight up or down.
    pub pitch: f32,
    pub distance: f32,
    pub min_distance: f32,
    pub fov_y: f32,
    pub near: f32,
}

impl Default for OrbitCamera {
    fn default() -> Self {
        let lens = Camera::default();
        Self {
            target: Vec3::ZERO,
            yaw: 0.0,
            pitch: 0.3,
            distance: 5.0,
            min_distance: 0.01,
            fov_y: lens.fov_y,
            near: lens.near,
        }
    }
}

/// Stops pitch just short of the poles, where yaw would lose meaning.
const PITCH_LIMIT: f32 = std::f32::consts::FRAC_PI_2 - 0.001;

impl OrbitCamera {
    /// Turns around the target by radians.
    pub fn rotate(&mut self, yaw: f32, pitch: f32) {
        self.yaw += yaw;
        self.pitch = (self.pitch + pitch).clamp(-PITCH_LIMIT, PITCH_LIMIT);
    }

    /// Slides the target along the view's right and up axes. Amounts scale
    /// with distance, so a drag of the same size moves the view the same at
    /// any zoom.
    pub fn pan(&mut self, right: f32, up: f32) {
        let c = self.camera();
        self.target += (c.right() * right + c.up() * up) * self.distance;
    }

    /// Multiplies the distance: below 1 moves in, above 1 moves out.
    pub fn zoom(&mut self, factor: f32) {
        self.distance = (self.distance * factor).max(self.min_distance);
    }

    /// Centres and backs off to fit a sphere in view.
    pub fn frame(&mut self, center: Vec3, radius: f32) {
        self.target = center;
        self.distance = (radius / (self.fov_y * 0.5).sin()).max(self.min_distance);
    }

    pub fn eye(&self) -> Vec3 {
        let (sy, cy) = self.yaw.sin_cos();
        let (sp, cp) = self.pitch.sin_cos();
        self.target + Vec3::new(cp * sy, sp, cp * cy) * self.distance
    }

    pub fn camera(&self) -> Camera {
        Camera {
            position: self.eye(),
            rotation: Quat::from_euler(math::EulerRot::YXZ, self.yaw, -self.pitch, 0.0),
            fov_y: self.fov_y,
            near: self.near,
        }
    }
}

/// A free camera steered by yaw and pitch, as in a first-person view.
///
/// Yaw 0 faces -Z; positive pitch looks up.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct FlyCamera {
    pub position: Vec3,
    pub yaw: f32,
    pub pitch: f32,
    pub fov_y: f32,
    pub near: f32,
}

impl Default for FlyCamera {
    fn default() -> Self {
        let lens = Camera::default();
        Self {
            position: lens.position,
            yaw: 0.0,
            pitch: 0.0,
            fov_y: lens.fov_y,
            near: lens.near,
        }
    }
}

impl FlyCamera {
    /// Turns by radians, as a mouse look does.
    pub fn look(&mut self, yaw: f32, pitch: f32) {
        self.yaw += yaw;
        self.pitch = (self.pitch + pitch).clamp(-PITCH_LIMIT, PITCH_LIMIT);
    }

    /// Moves along the view's own axes: forward where it looks, right, and
    /// world up, so climbing does not depend on the pitch.
    pub fn fly(&mut self, forward: f32, right: f32, up: f32) {
        let c = self.camera();
        self.position += c.forward() * forward + c.right() * right + Vec3::Y * up;
    }

    pub fn camera(&self) -> Camera {
        Camera {
            position: self.position,
            rotation: Quat::from_euler(math::EulerRot::YXZ, self.yaw, self.pitch, 0.0),
            fov_y: self.fov_y,
            near: self.near,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SIZE: Vec2 = Vec2::new(800.0, 600.0);

    #[test]
    fn unproject_inverts_project() {
        let cam = Camera::looking_at(Vec3::new(3.0, 2.0, 6.0), Vec3::new(0.0, 0.5, 0.0));
        for p in [
            Vec3::ZERO,
            Vec3::new(1.0, -0.5, 2.0),
            Vec3::new(-4.0, 3.0, -20.0),
        ] {
            let s = cam.project(p, SIZE).unwrap();
            assert!(s.z > 0.0 && s.z <= 1.0, "depth {}", s.z);
            let back = cam.unproject(s.truncate(), s.z, SIZE);
            assert!(
                back.abs_diff_eq(p, 1e-3 * (1.0 + p.length())),
                "{p} -> {s} -> {back}"
            );
        }
        assert!(cam.project(Vec3::new(6.0, 4.0, 12.0), SIZE).is_none());
    }

    #[test]
    fn screen_y_points_down() {
        let cam = Camera::default();
        let above = cam.project(Vec3::new(0.0, 1.0, 0.0), SIZE).unwrap();
        assert!(above.y < SIZE.y * 0.5);
        let centre = cam.project(Vec3::ZERO, SIZE).unwrap();
        assert!(centre.truncate().abs_diff_eq(SIZE * 0.5, 1e-3));
    }

    #[test]
    fn centre_ray_hits_the_target() {
        let orbit = OrbitCamera {
            target: Vec3::new(1.0, 0.0, -2.0),
            yaw: 0.8,
            pitch: 0.5,
            ..OrbitCamera::default()
        };
        let cam = orbit.camera();
        assert!(cam
            .forward()
            .abs_diff_eq((orbit.target - orbit.eye()).normalize(), 1e-5));
        let ray = cam.ray(SIZE * 0.5, SIZE);
        let t = (orbit.target - ray.origin).dot(ray.direction);
        assert!(ray.at(t).abs_diff_eq(orbit.target, 1e-3));
        let hit = ray.intersect_plane(Vec3::ZERO, Vec3::Y).unwrap();
        assert!(ray.at(hit).abs_diff_eq(orbit.target, 1e-3));
    }

    #[test]
    fn orbit_controls() {
        let mut o = OrbitCamera::default();
        o.rotate(0.0, 10.0);
        assert!(o.pitch < std::f32::consts::FRAC_PI_2);
        o.zoom(0.5);
        assert_eq!(o.distance, 2.5);
        let before = o.camera();
        o.pan(1.0, 0.0);
        assert!((o.target - before.right() * 2.5).length() < 1e-5);
    }

    #[test]
    fn fly_moves_where_it_looks() {
        let mut f = FlyCamera::default();
        let start = f.position;
        f.fly(1.0, 0.0, 0.0);
        assert!((f.position - start).abs_diff_eq(Vec3::NEG_Z, 1e-6));
        f.look(std::f32::consts::FRAC_PI_2, 0.0);
        // Yawing left a quarter turn faces -X.
        assert!(f.camera().forward().abs_diff_eq(Vec3::NEG_X, 1e-5));
        f.look(0.0, 0.3);
        assert!(f.camera().forward().y > 0.0);
    }
}
