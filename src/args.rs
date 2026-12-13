//! The command-line flags every Stage app can take, parsed on the app's
//! behalf when it asks.
//!
//! Stage never reads the command line or the environment to change how a
//! window behaves: an app that wants these flags parses them here and
//! passes the result to [`crate::Window::with_options`]. Arguments it
//! doesn't know are handed back for the app's own parsing.
//!
//! ```no_run
//! let opts = stage::args::Options::parse().unwrap_or_else(|e| {
//!     eprintln!("{e}\n\n{}", stage::args::USAGE);
//!     std::process::exit(2);
//! });
//! ```

use std::path::PathBuf;

/// The flags, for an app's `--help`.
pub const USAGE: &str = "\
--headless[=WxH]   draw offscreen, at the window size or WxH pixels
--script PATH      play input from a script, which can take screenshots
--mute             run without sound
--log SPEC         log levels, such as debug or warn,Render=debug
--pads SOURCE      where gamepads come from: auto, or devices to read them
                   directly even where the compositor offers them";

/// Where a window's gamepads come from.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum PadSource {
    /// The compositor's, when it offers them, and the devices otherwise.
    #[default]
    Auto,
    /// The devices, even where the compositor offers pads: for testing the
    /// path other desktops take.
    Devices,
}

/// What the flags asked for.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Options {
    /// Draw offscreen: `Some(None)` at the window's size.
    pub headless: Option<Option<(u32, u32)>>,
    pub script: Option<PathBuf>,
    pub mute: bool,
    pub log: Option<String>,
    pub pads: PadSource,
    /// Every argument that isn't one of these, in order.
    pub rest: Vec<String>,
}

impl Options {
    /// The process's arguments, less the program name. A `--log` takes
    /// effect at once, so logging during startup follows it.
    pub fn parse() -> Result<Options, String> {
        let opts = Options::parse_from(std::env::args().skip(1))?;
        if let Some(spec) = &opts.log {
            crate::log::set_spec(spec);
        }
        Ok(opts)
    }

    /// Parse the given arguments without side effects. Both `--flag value`
    /// and `--flag=value` work; `--` ends the flags, and what follows goes
    /// to [`rest`](Self::rest) as is.
    pub fn parse_from(args: impl IntoIterator<Item = String>) -> Result<Options, String> {
        let mut opts = Options::default();
        let mut args = args.into_iter();
        while let Some(arg) = args.next() {
            let (flag, inline) = match arg.split_once('=') {
                Some((f, v)) if f.starts_with("--") => (f.to_string(), Some(v.to_string())),
                _ => (arg.clone(), None),
            };
            let mut value = |name: &str| {
                inline
                    .clone()
                    .or_else(|| args.next())
                    .ok_or_else(|| format!("{name} needs a value"))
            };
            match flag.as_str() {
                "--headless" => {
                    opts.headless = Some(match &inline {
                        None => None,
                        Some(size) => Some(parse_size(size)?),
                    });
                }
                "--script" => opts.script = Some(PathBuf::from(value("--script")?)),
                "--mute" => opts.mute = true,
                "--log" => opts.log = Some(value("--log")?),
                "--pads" => {
                    opts.pads = match value("--pads")?.as_str() {
                        "auto" => PadSource::Auto,
                        "devices" => PadSource::Devices,
                        other => return Err(format!("--pads {other}: expected auto or devices")),
                    }
                }
                "--" => {
                    opts.rest.extend(args.by_ref());
                }
                _ => opts.rest.push(arg),
            }
        }
        Ok(opts)
    }
}

fn parse_size(s: &str) -> Result<(u32, u32), String> {
    s.split_once('x')
        .and_then(|(w, h)| Some((w.parse().ok()?, h.parse().ok()?)))
        .filter(|&(w, h)| w > 0 && h > 0)
        .ok_or_else(|| format!("--headless={s}: expected a size such as 960x540"))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse(args: &[&str]) -> Result<Options, String> {
        Options::parse_from(args.iter().map(|s| s.to_string()))
    }

    #[test]
    fn flags_parse_and_the_rest_pass_through() {
        let o = parse(&[
            "level2",
            "--headless=640x360",
            "--script",
            "walk.txt",
            "--mute",
            "--log=debug",
            "--pads=devices",
            "--fast",
            "--",
            "--script",
        ])
        .unwrap();
        assert_eq!(o.headless, Some(Some((640, 360))));
        assert_eq!(o.script, Some(PathBuf::from("walk.txt")));
        assert!(o.mute);
        assert_eq!(o.log.as_deref(), Some("debug"));
        assert_eq!(o.pads, PadSource::Devices);
        assert_eq!(o.rest, vec!["level2", "--fast", "--script"]);
    }

    #[test]
    fn headless_alone_uses_the_window_size() {
        assert_eq!(parse(&["--headless"]).unwrap().headless, Some(None));
        assert_eq!(parse(&[]).unwrap(), Options::default());
    }

    #[test]
    fn bad_values_say_what_was_wrong() {
        assert!(parse(&["--headless=big"]).unwrap_err().contains("960x540"));
        assert!(parse(&["--script"]).unwrap_err().contains("needs a value"));
        assert!(parse(&["--pads", "both"])
            .unwrap_err()
            .contains("auto or devices"));
    }
}
