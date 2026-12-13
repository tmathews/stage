//! Gyroscope drift correction.
//!
//! Every gyroscope reads a little off zero at rest, and the error shifts as
//! the pad warms up. Summed into an aim, a few tenths of a degree a second
//! become a slow creep. The error is measured whenever the pad lies still:
//! the gyroscope steady around its recent average, and gravity not moving
//! across the accelerometer's axes. A second of that is one measurement.
//! The first measurement is taken at once and later ones blended in, so the
//! correction follows the error as it shifts without jumping.
//!
//! A steady turn on a flat table looks still to both sensors. A reading or
//! measurement larger than any real error is taken for such a turn and
//! thrown away, so only a turn slower than 5°/s can pass for error.

/// How far the gyroscope may stray from its recent average and still count
/// as at rest, in radians a second (about 3°/s): above a pad's noise.
const GYRO_STILL: f32 = 0.05;
/// How far gravity may move across the accelerometer during a measurement,
/// in m/s²: about a degree of tilt.
const ACCEL_STILL: f32 = 0.2;
/// How long a measurement is, in seconds of the pad at rest.
const WINDOW: f32 = 1.0;
/// The largest error taken as real, in radians a second (5°/s).
const MAX_ERROR: f32 = 0.0873;
/// How the gyroscope's recent average follows it, in seconds.
const AVERAGE_TIME: f32 = 0.25;
/// How later measurements are blended in, in seconds.
const SETTLE_TIME: f32 = 3.0;

/// One pad's measured gyroscope error.
#[derive(Clone, Debug, Default)]
pub struct Calibration {
    accel: Option<[f32; 3]>,
    average: Option<[f32; 3]>,
    /// Gravity when the current measurement began.
    start: Option<[f32; 3]>,
    /// Time at rest so far in this measurement, and the readings over it.
    time: f32,
    sum: [f32; 3],
    error: [f32; 3],
    measured: bool,
    still: bool,
}

fn distance(a: [f32; 3], b: [f32; 3]) -> f32 {
    a.iter()
        .zip(b)
        .map(|(a, b)| (a - b) * (a - b))
        .sum::<f32>()
        .sqrt()
}

impl Calibration {
    /// The gyroscope's error, in radians a second: zero until measured.
    pub fn error(&self) -> [f32; 3] {
        self.error
    }

    /// Whether an error has been measured since the pad connected, or since
    /// [`restart`](Self::restart).
    pub fn measured(&self) -> bool {
        self.measured
    }

    /// Whether the pad lies still enough to measure.
    pub fn still(&self) -> bool {
        self.still
    }

    /// Takes the next measurement as it is, rather than blending it in:
    /// for a player calibrating by hand.
    pub fn restart(&mut self) {
        self.measured = false;
        self.begin(self.accel);
    }

    pub fn accel(&mut self, value: [f32; 3]) {
        self.accel = Some(value);
    }

    /// A gyroscope reading, held for `seconds`.
    pub fn gyro(&mut self, value: [f32; 3], seconds: f32) {
        // Without gravity to check against, a steady turn can't be told
        // from rest.
        let Some(accel) = self.accel else {
            self.still = false;
            return;
        };
        let average = match self.average {
            None => value,
            Some(a) => {
                let k = 1.0 - (-seconds / AVERAGE_TIME).exp();
                [0, 1, 2].map(|i| a[i] + (value[i] - a[i]) * k)
            }
        };
        self.average = Some(average);
        let start = *self.start.get_or_insert(accel);
        // Faster than any error can only be turning, however steadily.
        self.still = distance(value, average) < GYRO_STILL
            && distance(value, [0.0; 3]) < MAX_ERROR + GYRO_STILL
            && distance(accel, start) < ACCEL_STILL;
        if !self.still {
            self.begin(Some(accel));
            return;
        }
        self.time += seconds;
        for (s, v) in self.sum.iter_mut().zip(value) {
            *s += v * seconds;
        }
        if self.time < WINDOW {
            return;
        }
        let measured = self.sum.map(|s| s / self.time);
        if distance(measured, [0.0; 3]) <= MAX_ERROR {
            if self.measured {
                let k = 1.0 - (-self.time / SETTLE_TIME).exp();
                for (e, m) in self.error.iter_mut().zip(measured) {
                    *e += (m - *e) * k;
                }
            } else {
                self.error = measured;
                self.measured = true;
            }
        }
        self.begin(Some(accel));
    }

    /// Starts a measurement over.
    fn begin(&mut self, accel: Option<[f32; 3]>) {
        self.start = accel;
        self.time = 0.0;
        self.sum = [0.0; 3];
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const DT: f32 = 1.0 / 200.0;
    const FLAT: [f32; 3] = [0.0, 9.8, 0.0];

    /// `seconds` of readings at 200 a second, each with a little noise.
    fn run(c: &mut Calibration, seconds: f32, gyro: [f32; 3], accel: impl Fn(f32) -> [f32; 3]) {
        let n = (seconds / DT) as usize;
        for i in 0..n {
            let noise = if i % 2 == 0 { 0.01 } else { -0.01 };
            c.accel(accel(i as f32 * DT));
            c.gyro(gyro.map(|g| g + noise), DT);
        }
    }

    #[test]
    fn rest_measures_the_error_after_a_second() {
        let mut c = Calibration::default();
        let error = [0.01, -0.02, 0.005];
        run(&mut c, 0.9, error, |_| FLAT);
        assert!(c.still() && !c.measured());
        run(&mut c, 0.2, error, |_| FLAT);
        assert!(c.measured());
        assert!(distance(c.error(), error) < 1e-3, "{:?}", c.error());
    }

    #[test]
    fn later_measurements_blend_in() {
        let mut c = Calibration::default();
        run(&mut c, 1.05, [0.02, 0.0, 0.0], |_| FLAT);
        run(&mut c, 1.0, [0.04, 0.0, 0.0], |_| FLAT);
        let x = c.error()[0];
        assert!(x > 0.022 && x < 0.035, "{x}");
        // Restarting takes the next one as it is.
        c.restart();
        run(&mut c, 1.05, [0.04, 0.0, 0.0], |_| FLAT);
        assert!((c.error()[0] - 0.04).abs() < 1e-3);
    }

    #[test]
    fn movement_is_not_measured() {
        let mut c = Calibration::default();
        // Waved about: the gyroscope swings.
        let mut c2 = c.clone();
        for i in 0..400 {
            c2.accel(FLAT);
            c2.gyro([(i as f32 * 0.3).sin() * 2.0, 0.0, 0.0], DT);
        }
        assert!(!c2.measured());
        // Tipped slowly over: gravity moves across the axes.
        run(&mut c, 2.0, [0.05, 0.0, 0.0], |t| {
            [0.0, 9.8 * (0.05 * t).cos(), 9.8 * (0.05 * t).sin()]
        });
        assert!(!c.measured());
    }

    #[test]
    fn a_steady_turn_on_a_table_is_thrown_away() {
        let mut c = Calibration::default();
        // 10°/s about the vertical: gravity doesn't move.
        run(&mut c, 2.0, [0.0, 0.1745, 0.0], |_| FLAT);
        assert!(!c.measured());
    }

    #[test]
    fn no_accelerometer_no_measurement() {
        let mut c = Calibration::default();
        for _ in 0..400 {
            c.gyro([0.01, 0.0, 0.0], DT);
        }
        assert!(!c.measured() && !c.still());
    }
}
