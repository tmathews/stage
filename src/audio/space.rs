//! Where a sound is, and how that sounds to whoever listens.
//!
//! Placing a sound is arithmetic on the control side: from where the
//! listener and the sound are, work out how loud it is in each ear and how
//! its pitch shifts, and tell the mixer. The mixer stays what it was, a
//! thing that plays voices at the gains it's given, which keeps what runs
//! on the real-time thread simple.

use crate::math::Vec3;

/// The speed of sound in air, in metres a second: what makes a passing
/// sound's pitch fall. A world in other units scales it to match.
pub const SPEED_OF_SOUND: f32 = 343.0;

/// Whoever hears the world's sounds: usually the camera.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Listener {
    pub position: Vec3,
    /// The way it faces, and which way is up for it: together they say
    /// which side a sound is on.
    pub forward: Vec3,
    pub up: Vec3,
    /// How it moves, in units a second, for the pitch of what it passes.
    pub velocity: Vec3,
}

impl Default for Listener {
    fn default() -> Listener {
        Listener {
            position: Vec3::ZERO,
            forward: Vec3::NEG_Z,
            up: Vec3::Y,
            velocity: Vec3::ZERO,
        }
    }
}

impl From<&crate::camera::Camera> for Listener {
    /// A listener where a camera is, facing as it does, and still.
    fn from(camera: &crate::camera::Camera) -> Listener {
        Listener {
            position: camera.position,
            forward: camera.forward(),
            up: camera.up(),
            velocity: Vec3::ZERO,
        }
    }
}

/// A sound's place in the world.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Emitter {
    pub position: Vec3,
    /// How it moves, in units a second: a sound coming closer is higher.
    pub velocity: Vec3,
    /// Within this distance it plays as mastered; beyond, it falls away
    /// as its distance grows.
    pub near: f32,
    /// At this distance and beyond it is silent.
    pub far: f32,
}

impl Emitter {
    /// A still sound at `position`, full within a unit and gone by fifty.
    pub fn at(position: Vec3) -> Emitter {
        Emitter {
            position,
            velocity: Vec3::ZERO,
            near: 1.0,
            far: 50.0,
        }
    }
}

/// How a placed sound reaches the listener: the gain in each ear, and how
/// much faster or slower it plays.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct Heard {
    pub left: f32,
    pub right: f32,
    pub rate: f32,
}

/// Hear `emitter` from `listener`, with sound travelling `speed` units a
/// second; zero or less leaves the pitch alone.
pub(super) fn hear(listener: &Listener, emitter: &Emitter, speed: f32) -> Heard {
    let to = emitter.position - listener.position;
    let dist = to.length();
    let near = emitter.near.max(1e-3);
    let far = emitter.far.max(near + 1e-3);
    // Half as loud at twice the distance, and eased to nothing by `far`
    // so it doesn't cut off there.
    let fall = near / dist.max(near);
    let reach = ((far - dist) / (far - near)).clamp(0.0, 1.0);
    let gain = fall * reach;

    // Which side: how far along the listener's right it lies. A sound at
    // the listener's own place is in the middle.
    let right = listener.forward.cross(listener.up).normalize_or_zero();
    let side = if dist > 1e-4 {
        (to / dist).dot(right).clamp(-1.0, 1.0)
    } else {
        0.0
    };
    // Equal power: the two ears' loudness together stays the same as a
    // sound crosses, which a straight balance would dip in the middle.
    let angle = (side + 1.0) * std::f32::consts::FRAC_PI_4;

    // Closing speed along the line between them raises the pitch.
    let mut rate = 1.0;
    if speed > 0.0 && dist > 1e-4 {
        let toward = -to / dist;
        let closing_emitter = emitter.velocity.dot(toward);
        let closing_listener = -listener.velocity.dot(toward);
        // Kept below the speed of sound: past it the sum has no meaning.
        let limit = speed * 0.9;
        let e = closing_emitter.clamp(-limit, limit);
        let l = closing_listener.clamp(-limit, limit);
        rate = (speed + l) / (speed - e);
    }
    Heard {
        // Never below nothing: a quarter turn's cosine rounds a hair under.
        left: (gain * angle.cos()).max(0.0),
        right: (gain * angle.sin()).max(0.0),
        rate,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn close(a: f32, b: f32) -> bool {
        (a - b).abs() < 1e-4
    }

    fn at(x: f32, y: f32, z: f32) -> Emitter {
        Emitter::at(Vec3::new(x, y, z))
    }

    #[test]
    fn a_sound_ahead_is_even_and_one_beside_is_in_that_ear() {
        let l = Listener::default();
        let ahead = hear(&l, &at(0.0, 0.0, -1.0), 0.0);
        assert!(close(ahead.left, ahead.right));
        assert!(close(ahead.left, std::f32::consts::FRAC_1_SQRT_2));
        let right = hear(&l, &at(1.0, 0.0, 0.0), 0.0);
        assert!(close(right.left, 0.0) && close(right.right, 1.0));
        let left = hear(&l, &at(-1.0, 0.0, 0.0), 0.0);
        assert!(close(left.left, 1.0) && close(left.right, 0.0));
        // Turn round, and what was on the right is on the left.
        let turned = Listener {
            forward: Vec3::Z,
            ..l
        };
        let now = hear(&turned, &at(1.0, 0.0, 0.0), 0.0);
        assert!(close(now.left, 1.0) && close(now.right, 0.0));
    }

    #[test]
    fn it_fades_with_distance_and_is_gone_by_far() {
        let l = Listener::default();
        let power = |h: Heard| h.left * h.left + h.right * h.right;
        let e = |z: f32| Emitter {
            near: 2.0,
            far: 10.0,
            ..at(0.0, 0.0, -z)
        };
        assert!(
            close(power(hear(&l, &e(1.0), 0.0)), 1.0),
            "full within near"
        );
        assert!(close(power(hear(&l, &e(2.0), 0.0)), 1.0));
        let mid = power(hear(&l, &e(4.0), 0.0));
        assert!(mid < 0.25 && mid > 0.0, "{mid}");
        assert_eq!(power(hear(&l, &e(10.0), 0.0)), 0.0);
        assert_eq!(power(hear(&l, &e(99.0), 0.0)), 0.0);
        // At the listener's own place it is in the middle, not lost.
        let here = hear(&l, &e(0.0), 0.0);
        assert!(close(here.left, here.right) && here.left > 0.0);
    }

    #[test]
    fn closing_raises_the_pitch_and_parting_lowers_it() {
        let l = Listener::default();
        let moving = |vz: f32| Emitter {
            velocity: Vec3::new(0.0, 0.0, vz),
            ..at(0.0, 0.0, -10.0)
        };
        let still = hear(&l, &moving(0.0), SPEED_OF_SOUND);
        assert_eq!(still.rate, 1.0);
        // Towards the listener, at a tenth of the speed of sound.
        let closing = hear(&l, &moving(34.3), SPEED_OF_SOUND);
        assert!(close(closing.rate, 1.0 / 0.9), "{}", closing.rate);
        let parting = hear(&l, &moving(-34.3), SPEED_OF_SOUND);
        assert!(close(parting.rate, 1.0 / 1.1), "{}", parting.rate);
        // Across the line of sight changes nothing.
        let across = Emitter {
            velocity: Vec3::X * 50.0,
            ..at(0.0, 0.0, -10.0)
        };
        assert_eq!(hear(&l, &across, SPEED_OF_SOUND).rate, 1.0);
        // With no speed of sound, pitch is left alone.
        assert_eq!(hear(&l, &moving(34.3), 0.0).rate, 1.0);
        // Faster than sound is held to a pitch that still means something.
        assert!(hear(&l, &moving(5000.0), SPEED_OF_SOUND).rate.is_finite());
    }
}
