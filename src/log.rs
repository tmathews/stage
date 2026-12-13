//! Leveled, categorised logging to stderr, and optionally a file.
//!
//! ```text
//! stage::log::init();
//! stage::log_w!("Audio", "no output: {e}");
//! ```
//!
//! A line reads `HH:MM:SS.mmm LEVEL [Category] msg`, written in one call so
//! threads cannot interleave mid-line. Categories are TitleCase topic names
//! such as `[Render]` or `[Audio]`.
//!
//! INFO and up are shown by default. The `STAGE_LOG` environment variable
//! raises or lowers that, globally or per category, case-insensitively:
//! `debug`, `Render=debug`, `warn,Audio=debug`. A call below its threshold
//! returns before formatting, so a `log_d!` in a hot path is cheap.
//!
//! [`to_file`] copies every line to a file as well, because players can
//! send a log file but rarely a terminal's output. [`init`] also logs a
//! panic with its backtrace, so a crash in the field leaves its cause in
//! that file.

use std::io::Write;
use std::sync::atomic::{AtomicU8, Ordering};
use std::sync::{Mutex, RwLock};

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
#[repr(u8)]
pub enum Level {
    Error = 0,
    Warn = 1,
    Info = 2,
    Debug = 3,
}

impl Level {
    fn name(self) -> &'static str {
        match self {
            Level::Error => "ERROR",
            Level::Warn => "WARN",
            Level::Info => "INFO",
            Level::Debug => "DEBUG",
        }
    }

    fn parse(s: &str) -> Option<Level> {
        match s.trim().to_ascii_lowercase().as_str() {
            "error" | "e" => Some(Level::Error),
            "warn" | "warning" | "w" => Some(Level::Warn),
            "info" | "i" => Some(Level::Info),
            "debug" | "d" | "verbose" => Some(Level::Debug),
            _ => None,
        }
    }
}

/// A parsed `STAGE_LOG` spec: the default threshold plus per-category ones.
#[derive(Clone, Debug, PartialEq)]
struct Spec {
    base: Level,
    cats: Vec<(String, Level)>,
}

impl Spec {
    const DEFAULT: Spec = Spec {
        base: Level::Info,
        cats: Vec::new(),
    };

    /// Unknown words are skipped, not fatal: a typo in an env var must not
    /// silence an app.
    fn parse(s: &str) -> Spec {
        let mut spec = Spec::DEFAULT;
        for part in s.split(',').map(str::trim).filter(|p| !p.is_empty()) {
            match part.split_once('=') {
                Some((cat, lvl)) => {
                    if let Some(l) = Level::parse(lvl) {
                        spec.cats.push((cat.trim().to_ascii_lowercase(), l));
                    }
                }
                None => {
                    if let Some(l) = Level::parse(part) {
                        spec.base = l;
                    }
                }
            }
        }
        spec
    }

    fn threshold(&self, category: &str) -> Level {
        self.cats
            .iter()
            .rev()
            .find(|(c, _)| c.eq_ignore_ascii_case(category))
            .map_or(self.base, |&(_, l)| l)
    }

    /// The most verbose level anything is allowed — the fast-path gate.
    fn max(&self) -> Level {
        self.cats.iter().map(|&(_, l)| l).fold(self.base, Ord::max)
    }
}

impl std::fmt::Display for Spec {
    /// The canonical spelling: `info`, `warn,focus=debug`.
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.base.name().to_ascii_lowercase())?;
        for (c, l) in &self.cats {
            write!(f, ",{c}={}", l.name().to_ascii_lowercase())?;
        }
        Ok(())
    }
}

static SPEC: RwLock<Spec> = RwLock::new(Spec::DEFAULT);
/// `SPEC.max()`, readable without the lock.
static MAX: AtomicU8 = AtomicU8::new(Level::Info as u8);

/// Read `STAGE_LOG`. Call once, first thing; without it every category logs
/// at INFO.
pub fn init() {
    if let Ok(s) = std::env::var("STAGE_LOG") {
        set_spec(&s);
    }
    // Replaces the default hook, whose report would repeat this one.
    std::panic::set_hook(Box::new(move |info| {
        let trace = std::backtrace::Backtrace::force_capture();
        let thread = std::thread::current();
        let name = thread.name().unwrap_or("unnamed");
        write_line(
            Level::Error,
            "Panic",
            &format!("thread '{name}': {info}\n{trace}"),
        );
    }));
}

static FILE: Mutex<Option<std::fs::File>> = Mutex::new(None);

/// Copy every line to a file as well as stderr, replacing what it held.
pub fn to_file(path: &std::path::Path) -> Result<(), String> {
    if let Some(dir) = path.parent() {
        let _ = std::fs::create_dir_all(dir);
    }
    let f = std::fs::File::create(path).map_err(|e| format!("{}: {e}", path.display()))?;
    *FILE.lock().unwrap_or_else(|e| e.into_inner()) = Some(f);
    Ok(())
}

/// Replace the thresholds at runtime (see the module doc for the syntax).
pub fn set_spec(s: &str) {
    let spec = Spec::parse(s);
    MAX.store(spec.max() as u8, Ordering::Relaxed);
    *SPEC.write().unwrap_or_else(|e| e.into_inner()) = spec;
}

/// The threshold for `category`.
pub fn threshold(category: &str) -> Level {
    SPEC.read()
        .unwrap_or_else(|e| e.into_inner())
        .threshold(category)
}

/// The most verbose level any category allows.
pub fn max() -> Level {
    match MAX.load(Ordering::Relaxed) {
        0 => Level::Error,
        1 => Level::Warn,
        2 => Level::Info,
        _ => Level::Debug,
    }
}

/// The thresholds in force, canonically: `warn,focus=debug`.
pub fn spec_string() -> String {
    SPEC.read().unwrap_or_else(|e| e.into_inner()).to_string()
}

/// Whether a line at `level` in `category` would be emitted.
pub fn enabled(level: Level, category: &str) -> bool {
    if level as u8 > MAX.load(Ordering::Relaxed) {
        return false;
    }
    level
        <= SPEC
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .threshold(category)
}

/// Format and emit one line. Prefer the `log_*!` macros: they check
/// [`enabled`] before any formatting and fill in the source location.
pub fn emit(level: Level, category: &str, file: &str, line: u32, args: std::fmt::Arguments<'_>) {
    if !enabled(level, category) {
        return;
    }
    let _ = (file, line);
    write_line(level, category, &args.to_string());
}

/// One line to stderr, with no threshold check.
fn write_line(level: Level, category: &str, msg: &str) {
    let (h, m, s, ms) = local_clock();
    let out = format!(
        "{h:02}:{m:02}:{s:02}.{ms:03} {:<5} [{category}] {msg}\n",
        level.name()
    );
    let _ = std::io::stderr().write_all(out.as_bytes());
    if let Some(f) = FILE.lock().unwrap_or_else(|e| e.into_inner()).as_mut() {
        let _ = f.write_all(out.as_bytes());
    }
}

/// Local wall clock as (hour, minute, second, millisecond) — local, not UTC,
/// so a line matches the clock on the wall.
#[cfg(unix)]
fn local_clock() -> (i32, i32, i32, u32) {
    let mut ts: libc::timespec = unsafe { std::mem::zeroed() };
    unsafe { libc::clock_gettime(libc::CLOCK_REALTIME, &mut ts) };
    let mut tm: libc::tm = unsafe { std::mem::zeroed() };
    unsafe { libc::localtime_r(&ts.tv_sec, &mut tm) };
    (
        tm.tm_hour,
        tm.tm_min,
        tm.tm_sec,
        (ts.tv_nsec / 1_000_000) as u32,
    )
}

/// Local wall clock, from Windows itself.
#[cfg(windows)]
fn local_clock() -> (i32, i32, i32, u32) {
    let mut t: windows_sys::Win32::Foundation::SYSTEMTIME = unsafe { std::mem::zeroed() };
    unsafe { windows_sys::Win32::System::SystemInformation::GetLocalTime(&mut t) };
    (
        t.wHour as i32,
        t.wMinute as i32,
        t.wSecond as i32,
        t.wMilliseconds as u32,
    )
}

/// UTC where the platform's local time zone isn't reachable.
#[cfg(not(any(unix, windows)))]
fn local_clock() -> (i32, i32, i32, u32) {
    let d = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default();
    let s = d.as_secs() % 86_400;
    (
        (s / 3600) as i32,
        (s / 60 % 60) as i32,
        (s % 60) as i32,
        d.subsec_millis(),
    )
}

#[macro_export]
macro_rules! log_at {
    ($lvl:expr, $cat:expr, $($arg:tt)*) => {{
        let (lvl, cat) = ($lvl, $cat);
        if $crate::log::enabled(lvl, cat) {
            $crate::log::emit(lvl, cat, file!(), line!(), format_args!($($arg)*))
        }
    }};
}
#[macro_export]
macro_rules! log_e {
    ($cat:expr, $($arg:tt)*) => { $crate::log_at!($crate::log::Level::Error, $cat, $($arg)*) };
}
#[macro_export]
macro_rules! log_w {
    ($cat:expr, $($arg:tt)*) => { $crate::log_at!($crate::log::Level::Warn, $cat, $($arg)*) };
}
#[macro_export]
macro_rules! log_i {
    ($cat:expr, $($arg:tt)*) => { $crate::log_at!($crate::log::Level::Info, $cat, $($arg)*) };
}
#[macro_export]
macro_rules! log_d {
    ($cat:expr, $($arg:tt)*) => { $crate::log_at!($crate::log::Level::Debug, $cat, $($arg)*) };
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn spec_defaults_to_info() {
        let s = Spec::parse("");
        assert_eq!(s.threshold("Focus"), Level::Info);
        assert_eq!(s.max(), Level::Info);
    }

    #[test]
    fn spec_per_category_is_case_insensitive() {
        let s = Spec::parse("warn, Focus=debug ,snap=DEBUG,bogus,Key=nonsense");
        assert_eq!(s.base, Level::Warn);
        assert_eq!(s.threshold("focus"), Level::Debug);
        assert_eq!(s.threshold("Snap"), Level::Debug);
        assert_eq!(s.threshold("Key"), Level::Warn);
        assert_eq!(s.max(), Level::Debug);
    }

    #[test]
    fn later_category_entries_win() {
        let s = Spec::parse("Focus=debug,Focus=error");
        assert_eq!(s.threshold("Focus"), Level::Error);
    }

    #[test]
    fn spec_round_trips_through_display() {
        let s = Spec::parse("warn,Focus=debug");
        assert_eq!(s.to_string(), "warn,focus=debug");
        assert_eq!(Spec::parse(&s.to_string()), s);
    }
}
