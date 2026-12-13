//! A 2D camera that follows a target smoothly, eases its zoom, and keeps
//! inside the world's bounds.
//!
//! A camera snapped to the player each frame jitters with every step and
//! stops dead with them, so it trails instead: by a critically damped
//! spring, which settles as fast as it can without overshooting, or by a
//! plain exponential ease. Insets keep the target clear of a HUD by
//! centring it in what the HUD leaves visible.

use crate::app::View2d;

/// How the camera closes on its target.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Follow {
    /// Snap to it.
    Locked,
    /// Close a fraction of the gap per second: 0.9 covers 90% of it each
    /// second. Starts fast and slows into place.
    Ease(f32),
    /// A critically damped spring settling in about this many seconds.
    /// Eases in as well as out, so a sudden move doesn't jerk it.
    Spring(f32),
}

/// A 2D camera, in world units.
#[derive(Clone, Debug)]
pub struct Camera2d {
    /// The world point at the centre of the view.
    pub x: f32,
    pub y: f32,
    pub zoom: f32,
    pub follow: Follow,
    /// How fast the zoom eases to its target, as [`Follow::Ease`] does.
    pub zoom_ease: f32,
    /// The world's edges (left, top, right, bottom) the view stays inside.
    pub bounds: Option<[f32; 4]>,
    /// App pixels the HUD covers on each side (left, top, right, bottom).
    pub insets: [f32; 4],
    /// The app's size in its own pixels.
    pub screen: [f32; 2],
    target: [f32; 2],
    target_zoom: f32,
    velocity: [f32; 2],
}

impl Camera2d {
    /// A camera over a screen `width` x `height` app pixels, centred on the
    /// world's origin.
    pub fn new(width: f32, height: f32) -> Camera2d {
        Camera2d {
            x: 0.0,
            y: 0.0,
            zoom: 1.0,
            follow: Follow::Spring(0.3),
            zoom_ease: 0.95,
            bounds: None,
            insets: [0.0; 4],
            screen: [width, height],
            target: [0.0, 0.0],
            target_zoom: 1.0,
            velocity: [0.0, 0.0],
        }
    }

    /// Head for a world point.
    pub fn look_at(&mut self, x: f32, y: f32) {
        self.target = [x, y];
    }

    pub fn zoom_to(&mut self, zoom: f32) {
        self.target_zoom = zoom.max(1e-3);
    }

    /// Jump to the target and zoom at once: after a level loads or a cut.
    pub fn snap(&mut self) {
        self.zoom = self.target_zoom;
        [self.x, self.y] = self.clamp(self.target);
        self.velocity = [0.0, 0.0];
    }

    /// Move toward the target by `dt` seconds.
    pub fn update(&mut self, dt: f32) {
        let ease = |rate: f32| 1.0 - (1.0 - rate.clamp(0.0, 0.9999)).powf(dt);
        self.zoom += (self.target_zoom - self.zoom) * ease(self.zoom_ease);
        let goal = self.clamp(self.target);
        match self.follow {
            Follow::Locked => [self.x, self.y] = goal,
            Follow::Ease(rate) => {
                let t = ease(rate);
                self.x += (goal[0] - self.x) * t;
                self.y += (goal[1] - self.y) * t;
            }
            Follow::Spring(settle) => {
                // A critically damped spring with angular frequency w settles
                // to within 2% in about 5.8 / w seconds.
                let w = 5.8 / settle.max(1e-3);
                for (i, p) in [&mut self.x, &mut self.y].into_iter().enumerate() {
                    let v = &mut self.velocity[i];
                    let x = *p - goal[i];
                    // The exact step of x'' = -w^2 x - 2w x', stable at any dt.
                    let e = (-w * dt).exp();
                    let c = *v + w * x;
                    *p = goal[i] + (x + c * dt) * e;
                    *v = (c - w * (x + c * dt)) * e;
                }
            }
        }
        [self.x, self.y] = self.clamp([self.x, self.y]);
    }

    /// The visible area's centre in app pixels, inside the insets.
    fn focus(&self) -> [f32; 2] {
        let [l, t, r, b] = self.insets;
        [
            l + (self.screen[0] - l - r) / 2.0,
            t + (self.screen[1] - t - b) / 2.0,
        ]
    }

    /// A centre kept so the view stays inside the bounds. A world smaller
    /// than the view is centred in it.
    fn clamp(&self, p: [f32; 2]) -> [f32; 2] {
        let Some([left, top, right, bottom]) = self.bounds else {
            return p;
        };
        let f = self.focus();
        let axis = |v: f32, lo: f32, hi: f32, before: f32, after: f32| {
            let (min, max) = (lo + before / self.zoom, hi - after / self.zoom);
            if min > max {
                (lo + hi) / 2.0
            } else {
                v.clamp(min, max)
            }
        };
        [
            axis(p[0], left, right, f[0], self.screen[0] - f[0]),
            axis(p[1], top, bottom, f[1], self.screen[1] - f[1]),
        ]
    }

    /// The view to draw through: [`crate::Draw::View`].
    pub fn view(&self) -> View2d {
        let f = self.focus();
        View2d {
            zoom: self.zoom,
            offset: [f[0] - self.x * self.zoom, f[1] - self.y * self.zoom],
        }
    }

    /// The world point under an app pixel, such as the pointer.
    pub fn to_world(&self, x: f32, y: f32) -> (f32, f32) {
        let v = self.view();
        ((x - v.offset[0]) / v.zoom, (y - v.offset[1]) / v.zoom)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_spring_settles_without_overshoot() {
        let mut c = Camera2d::new(320.0, 180.0);
        c.follow = Follow::Spring(0.5);
        c.look_at(100.0, 0.0);
        let mut last = 0.0;
        for _ in 0..60 {
            c.update(1.0 / 60.0);
            assert!(c.x >= last - 1e-4 && c.x <= 100.0 + 1e-3, "{}", c.x);
            last = c.x;
        }
        assert!((c.x - 100.0).abs() < 2.5, "{}", c.x);
    }

    #[test]
    fn the_view_centres_the_camera_and_maps_back() {
        let mut c = Camera2d::new(320.0, 180.0);
        c.look_at(50.0, 20.0);
        c.zoom_to(2.0);
        c.snap();
        let v = c.view();
        assert_eq!(v.apply(50.0, 20.0), (160.0, 90.0));
        assert_eq!(c.to_world(160.0, 90.0), (50.0, 20.0));
    }

    #[test]
    fn bounds_and_insets_hold_the_view_in() {
        let mut c = Camera2d::new(100.0, 100.0);
        c.bounds = Some([0.0, 0.0, 1000.0, 1000.0]);
        c.look_at(0.0, 0.0);
        c.snap();
        assert_eq!((c.x, c.y), (50.0, 50.0));
        // A HUD down the left: the target sits centred in the rest.
        c.insets = [20.0, 0.0, 0.0, 0.0];
        c.look_at(500.0, 500.0);
        c.snap();
        assert_eq!(c.view().apply(500.0, 500.0), (60.0, 50.0));
        // A world narrower than the view sits in its middle.
        c.bounds = Some([0.0, 0.0, 10.0, 1000.0]);
        c.snap();
        assert_eq!(c.x, 5.0);
    }
}
