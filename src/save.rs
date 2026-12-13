//! Saves and settings: where they live, and writing them safely.
//!
//! Each platform keeps per-user app data somewhere of its own, so an app
//! names itself and asks [`user_dir`]. Writes go to a temporary file that is
//! flushed to disk and renamed over the old one, so a crash or power cut
//! mid-save leaves the previous save intact rather than a torn one. They run
//! on a thread of their own because a disk flush can take long enough to
//! drop frames.

use std::collections::BTreeMap;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::mpsc;

/// The folder for an app's saves and settings, created if missing.
///
/// | Platform | Folder |
/// | --- | --- |
/// | Linux | `$XDG_DATA_HOME/<app>`, else `~/.local/share/<app>` |
/// | Windows | `%APPDATA%\<app>` |
/// | macOS | `~/Library/Application Support/<app>` |
pub fn user_dir(app: &str) -> Result<PathBuf, String> {
    let env = |k: &str| {
        std::env::var_os(k)
            .filter(|v| !v.is_empty())
            .map(PathBuf::from)
    };
    let base = if cfg!(windows) {
        env("APPDATA")
    } else if cfg!(target_os = "macos") {
        env("HOME").map(|h| h.join("Library/Application Support"))
    } else {
        env("XDG_DATA_HOME").or_else(|| env("HOME").map(|h| h.join(".local/share")))
    }
    .ok_or("no home folder to save in")?;
    let dir = base.join(app);
    std::fs::create_dir_all(&dir).map_err(|e| format!("{}: {e}", dir.display()))?;
    Ok(dir)
}

/// Replace `path` with `bytes` so that it holds either the old contents or
/// the new, never part of either.
pub fn write_atomic(path: &Path, bytes: &[u8]) -> Result<(), String> {
    let err = |e: std::io::Error| format!("{}: {e}", path.display());
    let mut tmp = path.as_os_str().to_owned();
    tmp.push(".partial");
    let tmp = PathBuf::from(tmp);
    let mut f = std::fs::File::create(&tmp).map_err(err)?;
    f.write_all(bytes).and_then(|_| f.sync_all()).map_err(err)?;
    drop(f);
    std::fs::rename(&tmp, path).map_err(err)?;
    // The rename lives in the folder; flush it too where that's possible.
    #[cfg(unix)]
    if let Some(dir) = path.parent() {
        if let Ok(d) = std::fs::File::open(dir) {
            let _ = d.sync_all();
        }
    }
    Ok(())
}

enum Job {
    Write(PathBuf, Vec<u8>),
    Flush(mpsc::Sender<()>),
}

/// Writes files on a background thread, in the order asked. Dropping it
/// finishes what's queued first.
pub struct SaveWriter {
    tx: Option<mpsc::Sender<Job>>,
    thread: Option<std::thread::JoinHandle<()>>,
}

impl SaveWriter {
    pub fn new() -> SaveWriter {
        let (tx, rx) = mpsc::channel::<Job>();
        let thread = std::thread::Builder::new()
            .name("save".into())
            .spawn(move || {
                for job in rx {
                    match job {
                        Job::Write(path, bytes) => {
                            if let Err(e) = write_atomic(&path, &bytes) {
                                crate::log_e!("Save", "{e}");
                            }
                        }
                        Job::Flush(done) => {
                            let _ = done.send(());
                        }
                    }
                }
            })
            .ok();
        SaveWriter {
            tx: Some(tx),
            thread,
        }
    }

    /// Queue a write. A later write to the same path lands after it.
    pub fn write(&self, path: PathBuf, bytes: Vec<u8>) {
        if let Some(tx) = &self.tx {
            let _ = tx.send(Job::Write(path, bytes));
        }
    }

    /// Wait until every queued write is done.
    pub fn flush(&self) {
        let (done, wait) = mpsc::channel();
        if let Some(tx) = &self.tx {
            if tx.send(Job::Flush(done)).is_ok() {
                let _ = wait.recv();
            }
        }
    }
}

impl Default for SaveWriter {
    fn default() -> SaveWriter {
        SaveWriter::new()
    }
}

impl Drop for SaveWriter {
    fn drop(&mut self) {
        self.tx = None;
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

/// Settings as `key = value` lines, with a version so an app can tell an
/// old file from a new one and move its keys forward.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Settings {
    pub version: u32,
    values: BTreeMap<String, String>,
}

impl Settings {
    pub fn new(version: u32) -> Settings {
        Settings {
            version,
            values: BTreeMap::new(),
        }
    }

    /// Settings read from text. Lines that aren't `key = value` are skipped
    /// with a warning, so one bad hand edit doesn't lose the rest.
    pub fn parse(text: &str) -> Settings {
        let mut s = Settings::default();
        for (i, line) in text.lines().enumerate() {
            let line = line.trim();
            if line.is_empty() || line.starts_with('#') {
                continue;
            }
            let Some((k, v)) = line.split_once('=') else {
                crate::log_w!("Save", "settings line {}: no '='", i + 1);
                continue;
            };
            let (k, v) = (k.trim(), v.trim());
            if k == "version" {
                s.version = v.parse().unwrap_or(0);
            } else {
                s.values.insert(k.to_string(), v.to_string());
            }
        }
        s
    }

    /// Settings from a file, or `None` if there isn't one yet.
    pub fn load(path: &Path) -> Option<Settings> {
        std::fs::read_to_string(path)
            .ok()
            .map(|t| Settings::parse(&t))
    }

    pub fn to_text(&self) -> String {
        let mut out = format!("version = {}\n", self.version);
        for (k, v) in &self.values {
            out.push_str(&format!("{k} = {v}\n"));
        }
        out
    }

    pub fn get(&self, key: &str) -> Option<&str> {
        self.values.get(key).map(String::as_str)
    }

    /// A value parsed as `T`, or `default` if missing or unreadable.
    pub fn get_or<T: std::str::FromStr>(&self, key: &str, default: T) -> T {
        self.get(key)
            .and_then(|v| v.parse().ok())
            .unwrap_or(default)
    }

    pub fn set(&mut self, key: &str, value: impl ToString) {
        // A newline would split the value into a second, bogus line.
        let v = value.to_string().replace(['\n', '\r'], " ");
        self.values.insert(key.to_string(), v);
    }

    pub fn remove(&mut self, key: &str) {
        self.values.remove(key);
    }

    /// Rename a key, for moving an old file's settings forward.
    pub fn rename(&mut self, from: &str, to: &str) {
        if let Some(v) = self.values.remove(from) {
            self.values.insert(to.to_string(), v);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn settings_round_trip() {
        let mut s = Settings::new(2);
        s.set("volume", 0.5);
        s.set("name", "a\nb");
        let back = Settings::parse(&s.to_text());
        assert_eq!(back, s);
        assert_eq!(back.get_or("volume", 1.0f32), 0.5);
        assert_eq!(back.get_or("missing", 7), 7);
        assert_eq!(back.get("name"), Some("a b"));
    }

    #[test]
    fn writer_replaces_files_in_order() {
        let dir = std::env::temp_dir().join(format!("stage-save-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("save.txt");
        let w = SaveWriter::new();
        w.write(path.clone(), b"one".to_vec());
        w.write(path.clone(), b"two".to_vec());
        w.flush();
        assert_eq!(std::fs::read(&path).unwrap(), b"two");
        assert!(!dir.join("save.txt.partial").exists());
    }
}
