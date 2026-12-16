//! Time as an app sees it: per-frame elapsed time, fixed ticks, and a game
//! clock.
//!
//! Every clock here reads [`now`], which leaves out time the window spent
//! hidden. A game whose window was minimised for a minute shouldn't step a
//! minute's worth on its return, nor have its timers run out while unseen.
//! A headless run can make [`now`] virtual, advancing by a fixed step per
//! frame, so a scripted run steps the same way however fast the machine is.

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::OnceLock;
use std::time::{Duration, Instant};

static EPOCH: OnceLock<Instant> = OnceLock::new();
/// Nanoseconds spent hidden, left out of [`now`].
static HIDDEN: AtomicU64 = AtomicU64::new(0);
/// Nonzero: time is virtual, and this is the nanoseconds it has reached.
static VIRTUAL: AtomicU64 = AtomicU64::new(0);

/// Time since the process first asked, less time spent hidden.
pub fn now() -> Duration {
    let v = VIRTUAL.load(Ordering::Relaxed);
    if v != 0 {
        return Duration::from_nanos(v);
    }
    let epoch = *EPOCH.get_or_init(Instant::now);
    epoch
        .elapsed()
        .saturating_sub(Duration::from_nanos(HIDDEN.load(Ordering::Relaxed)))
}

/// Leave `d` out of [`now`]: the window was hidden that long.
pub fn add_hidden(d: Duration) {
    HIDDEN.fetch_add(d.as_nanos() as u64, Ordering::Relaxed);
}

/// Switch [`now`] to virtual time, which moves only by [`advance_virtual`].
pub fn start_virtual() {
    // Starts past zero, since zero means real time.
    let _ = VIRTUAL.compare_exchange(0, 1, Ordering::Relaxed, Ordering::Relaxed);
}

/// Whether [`now`] is virtual: a headless run. Work an app does in the
/// background has to be waited for then, since the run doesn't wait for
/// the wall clock.
pub fn is_virtual() -> bool {
    VIRTUAL.load(Ordering::Relaxed) != 0
}

/// Move virtual time on by `d`.
pub fn advance_virtual(d: Duration) {
    VIRTUAL.fetch_add(d.as_nanos() as u64, Ordering::Relaxed);
}

/// Measures each frame's elapsed time, for an app that scales its motion
/// and timers by it.
pub struct Clock {
    last: Option<Duration>,
}

impl Clock {
    /// After a stall, such as a dragged window, step this far at most so
    /// the app doesn't leap.
    const MAX_DT: f32 = 0.1;

    pub fn new() -> Clock {
        Clock { last: None }
    }

    /// Seconds since the previous call, at most a tenth of a second. The
    /// first call returns 0.
    pub fn dt(&mut self) -> f32 {
        let t = now();
        let dt = self
            .last
            .map_or(0.0, |last| t.saturating_sub(last).as_secs_f32());
        self.last = Some(t);
        dt.min(Self::MAX_DT)
    }
}

impl Default for Clock {
    fn default() -> Clock {
        Clock::new()
    }
}

/// Counts the fixed-length ticks a frame owes, so an app runs at the same
/// speed however fast the display is.
pub struct FixedStep {
    step: f64,
    pending: f64,
    last: Option<Duration>,
}

impl FixedStep {
    /// After a stall, catch up at most this many ticks rather than racing.
    const MAX_TICKS: u32 = 5;

    pub fn hz(rate: f64) -> FixedStep {
        FixedStep {
            step: 1.0 / rate,
            pending: 0.0,
            last: None,
        }
    }

    /// Seconds per tick.
    pub fn step(&self) -> f64 {
        self.step
    }

    /// How many ticks the time since the previous call holds. The first
    /// call returns 0.
    pub fn ticks(&mut self) -> u32 {
        let t = now();
        let elapsed = self
            .last
            .map_or(0.0, |last| t.saturating_sub(last).as_secs_f64());
        self.last = Some(t);
        self.pending = (self.pending + elapsed).min(self.step * Self::MAX_TICKS as f64);
        // A hair of slack so float error doesn't drop a tick that is due.
        let n = ((self.pending + 1e-9) / self.step) as u32;
        self.pending = (self.pending - n as f64 * self.step).max(0.0);
        n
    }

    /// How far into the next tick time has run, 0 to 1: for drawing
    /// between two ticks' states.
    pub fn alpha(&self) -> f32 {
        (self.pending / self.step) as f32
    }
}

/// A clock for the game's own timers that stops while paused, as well as
/// while the window is hidden.
#[derive(Clone, Debug, Default)]
pub struct GameClock {
    /// Game time at the last pause or resume.
    base: Duration,
    /// When it last resumed, by [`now`]; `None` while paused.
    since: Option<Duration>,
}

impl GameClock {
    /// A running clock at zero.
    pub fn new() -> GameClock {
        GameClock {
            base: Duration::ZERO,
            since: Some(now()),
        }
    }

    /// Game seconds.
    pub fn time(&self) -> f64 {
        self.elapsed().as_secs_f64()
    }

    pub fn elapsed(&self) -> Duration {
        self.base
            + self
                .since
                .map_or(Duration::ZERO, |s| now().saturating_sub(s))
    }

    pub fn paused(&self) -> bool {
        self.since.is_none()
    }

    pub fn pause(&mut self) {
        if self.since.is_some() {
            self.base = self.elapsed();
            self.since = None;
        }
    }

    pub fn resume(&mut self) {
        if self.since.is_none() {
            self.since = Some(now());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // One test touches the process-wide virtual time, so the others can't
    // race it.
    #[test]
    fn virtual_time_drives_every_clock() {
        start_virtual();
        let mut clock = Clock::new();
        let mut fixed = FixedStep::hz(60.0);
        let mut game = GameClock::new();
        assert_eq!(clock.dt(), 0.0);
        assert_eq!(fixed.ticks(), 0);

        advance_virtual(Duration::from_millis(50));
        assert!((clock.dt() - 0.05).abs() < 1e-6);
        assert_eq!(fixed.ticks(), 3);

        game.pause();
        let paused_at = game.time();
        advance_virtual(Duration::from_secs(1));
        assert_eq!(game.time(), paused_at);
        // A long stall is capped.
        assert!((clock.dt() - Clock::MAX_DT).abs() < 1e-6);
        assert_eq!(fixed.ticks(), FixedStep::MAX_TICKS);

        game.resume();
        advance_virtual(Duration::from_millis(250));
        assert!((game.time() - paused_at - 0.25).abs() < 1e-9);
    }
}
