//! Where an app's files come from: folders and packs, read by name.
//!
//! Apps ask for `images/hero.png`, never a filesystem path, so a shipped
//! build can read one pack file while development reads loose folders, and
//! platforms without a normal filesystem only need a different mount.
//! Mounts stack and the most recent wins, so a loose folder mounted over a
//! pack overrides single files, for patches, mods or live editing.
//!
//! A pack is one file holding many:
//!
//! | Part | Layout |
//! | --- | --- |
//! | Header | `SPAK`, version u32, count u32, reserved u32, index offset u64, index size u64 |
//! | Data | Each file's bytes, 16-byte aligned |
//! | Index | Per file: offset u64, size u64, CRC-32 u32, name length u16, name |
//!
//! Numbers are little-endian. The index sits at the end so a pack can be
//! written in one pass.

use std::collections::BTreeMap;
use std::fs::File;
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::Mutex;

const MAGIC: &[u8; 4] = b"SPAK";
const VERSION: u32 = 1;
const HEADER: u64 = 32;
const ALIGN: u64 = 16;

/// A file name as mounts store it: forward slashes, no leading slash or
/// `./`, and no `..`, so a name can't climb out of its folder.
pub fn normalize(name: &str) -> Result<String, String> {
    let mut parts = Vec::new();
    for part in name.split(['/', '\\']) {
        match part {
            "" | "." => {}
            ".." => return Err(format!("{name}: '..' isn't allowed")),
            p => parts.push(p),
        }
    }
    if parts.is_empty() {
        return Err("empty file name".into());
    }
    Ok(parts.join("/"))
}

struct Entry {
    offset: u64,
    size: u64,
    crc: u32,
}

/// A pack file, opened for reading.
pub struct Pack {
    path: PathBuf,
    file: Mutex<File>,
    index: BTreeMap<String, Entry>,
}

impl Pack {
    pub fn open(path: &Path) -> Result<Pack, String> {
        let err = |e: &dyn std::fmt::Display| format!("{}: {e}", path.display());
        let mut file = File::open(path).map_err(|e| err(&e))?;
        let mut header = [0u8; HEADER as usize];
        file.read_exact(&mut header).map_err(|e| err(&e))?;
        if &header[..4] != MAGIC {
            return Err(err(&"not a pack"));
        }
        let u32_at = |b: &[u8], at: usize| u32::from_le_bytes(b[at..at + 4].try_into().unwrap());
        let u64_at = |b: &[u8], at: usize| u64::from_le_bytes(b[at..at + 8].try_into().unwrap());
        let version = u32_at(&header, 4);
        if version != VERSION {
            return Err(err(&format!("pack version {version}, expected {VERSION}")));
        }
        let count = u32_at(&header, 8) as usize;
        let (offset, size) = (u64_at(&header, 16), u64_at(&header, 24));
        let mut toc = vec![0u8; size as usize];
        file.seek(SeekFrom::Start(offset)).map_err(|e| err(&e))?;
        file.read_exact(&mut toc).map_err(|e| err(&e))?;

        let mut index = BTreeMap::new();
        let mut at = 0;
        for _ in 0..count {
            if at + 22 > toc.len() {
                return Err(err(&"index cut short"));
            }
            let entry = Entry {
                offset: u64_at(&toc, at),
                size: u64_at(&toc, at + 8),
                crc: u32_at(&toc, at + 16),
            };
            let len = u16::from_le_bytes([toc[at + 20], toc[at + 21]]) as usize;
            at += 22;
            let name = toc
                .get(at..at + len)
                .and_then(|n| std::str::from_utf8(n).ok())
                .ok_or_else(|| err(&"bad file name in index"))?;
            at += len;
            index.insert(name.to_string(), entry);
        }
        Ok(Pack {
            path: path.to_path_buf(),
            file: Mutex::new(file),
            index,
        })
    }

    pub fn contains(&self, name: &str) -> bool {
        self.index.contains_key(name)
    }

    pub fn names(&self) -> impl Iterator<Item = &str> {
        self.index.keys().map(String::as_str)
    }

    /// A file's bytes, checked against its CRC so a damaged pack fails
    /// here rather than as a confusing decode error later.
    pub fn read(&self, name: &str) -> Result<Vec<u8>, String> {
        let e = self
            .index
            .get(name)
            .ok_or_else(|| format!("{name}: not in {}", self.path.display()))?;
        let mut bytes = vec![0u8; e.size as usize];
        {
            let mut file = self.file.lock().unwrap_or_else(|p| p.into_inner());
            file.seek(SeekFrom::Start(e.offset))
                .and_then(|_| file.read_exact(&mut bytes))
                .map_err(|err| format!("{name} in {}: {err}", self.path.display()))?;
        }
        if crc32(&bytes) != e.crc {
            return Err(format!("{name} in {}: damaged (CRC)", self.path.display()));
        }
        Ok(bytes)
    }
}

/// Write a pack holding `files`, named as given. Names are normalized and
/// must be unique.
pub fn write_pack(out: &Path, files: &[(String, Vec<u8>)]) -> Result<(), String> {
    let err = |e: &dyn std::fmt::Display| format!("{}: {e}", out.display());
    let mut sorted: Vec<(String, &[u8])> = Vec::with_capacity(files.len());
    for (name, bytes) in files {
        sorted.push((normalize(name)?, bytes));
    }
    sorted.sort_by(|a, b| a.0.cmp(&b.0));
    if let Some(w) = sorted.windows(2).find(|w| w[0].0 == w[1].0) {
        return Err(format!("{} is in the pack twice", w[0].0));
    }

    // Written beside the target and renamed, so a failed write never leaves
    // a half pack where a good one was.
    let tmp = out.with_extension("partial");
    let mut f = std::io::BufWriter::new(File::create(&tmp).map_err(|e| err(&e))?);
    let mut toc = Vec::new();
    let mut at = HEADER;
    f.write_all(&[0u8; HEADER as usize]).map_err(|e| err(&e))?;
    for (name, bytes) in &sorted {
        let pad = (ALIGN - at % ALIGN) % ALIGN;
        f.write_all(&vec![0u8; pad as usize]).map_err(|e| err(&e))?;
        at += pad;
        f.write_all(bytes).map_err(|e| err(&e))?;
        let len = u16::try_from(name.len()).map_err(|_| format!("{name}: name too long"))?;
        toc.extend_from_slice(&at.to_le_bytes());
        toc.extend_from_slice(&(bytes.len() as u64).to_le_bytes());
        toc.extend_from_slice(&crc32(bytes).to_le_bytes());
        toc.extend_from_slice(&len.to_le_bytes());
        toc.extend_from_slice(name.as_bytes());
        at += bytes.len() as u64;
    }
    f.write_all(&toc).map_err(|e| err(&e))?;
    let mut header = Vec::with_capacity(HEADER as usize);
    header.extend_from_slice(MAGIC);
    header.extend_from_slice(&VERSION.to_le_bytes());
    header.extend_from_slice(&(sorted.len() as u32).to_le_bytes());
    header.extend_from_slice(&0u32.to_le_bytes());
    header.extend_from_slice(&at.to_le_bytes());
    header.extend_from_slice(&(toc.len() as u64).to_le_bytes());
    let mut file = f.into_inner().map_err(|e| err(&e))?;
    file.seek(SeekFrom::Start(0))
        .and_then(|_| file.write_all(&header))
        .and_then(|_| file.sync_all())
        .map_err(|e| err(&e))?;
    drop(file);
    std::fs::rename(&tmp, out).map_err(|e| err(&e))
}

/// Every file under `dir`, named relative to it, for [`write_pack`].
pub fn collect_dir(dir: &Path) -> Result<Vec<(String, Vec<u8>)>, String> {
    let mut out = Vec::new();
    let mut stack = vec![dir.to_path_buf()];
    while let Some(d) = stack.pop() {
        let entries = std::fs::read_dir(&d).map_err(|e| format!("{}: {e}", d.display()))?;
        for entry in entries {
            let path = entry.map_err(|e| e.to_string())?.path();
            if path.is_dir() {
                stack.push(path);
            } else {
                let rel = path.strip_prefix(dir).map_err(|e| e.to_string())?;
                let name = rel.to_string_lossy().replace('\\', "/");
                let bytes = std::fs::read(&path).map_err(|e| format!("{}: {e}", path.display()))?;
                out.push((name, bytes));
            }
        }
    }
    Ok(out)
}

enum Mount {
    Dir(PathBuf),
    Pack(Pack),
    Files(Vec<(String, &'static [u8])>),
}

/// Folders and packs, searched newest mount first.
#[derive(Default)]
pub struct Vfs {
    mounts: Vec<Mount>,
}

impl Vfs {
    pub fn new() -> Vfs {
        Vfs::default()
    }

    /// A file system of one folder.
    pub fn dir(path: impl Into<PathBuf>) -> Vfs {
        let mut v = Vfs::new();
        v.mount_dir(path);
        v
    }

    /// Mount a folder over what's mounted.
    pub fn mount_dir(&mut self, path: impl Into<PathBuf>) {
        self.mounts.push(Mount::Dir(path.into()));
    }

    /// Mount a pack over what's mounted.
    pub fn mount_pack(&mut self, path: &Path) -> Result<(), String> {
        self.mounts.push(Mount::Pack(Pack::open(path)?));
        Ok(())
    }

    /// Mount files built into the app over what's mounted, by name: a
    /// shader an app can't run without, which then can't go missing.
    pub fn mount_files(&mut self, files: &[(&str, &'static [u8])]) -> Result<(), String> {
        let files = files
            .iter()
            .map(|&(name, bytes)| Ok((normalize(name)?, bytes)))
            .collect::<Result<_, String>>()?;
        self.mounts.push(Mount::Files(files));
        Ok(())
    }

    pub fn read(&self, name: &str) -> Result<Vec<u8>, String> {
        let name = normalize(name)?;
        for mount in self.mounts.iter().rev() {
            match mount {
                Mount::Dir(dir) => {
                    let path = dir.join(&name);
                    match std::fs::read(&path) {
                        Ok(bytes) => return Ok(bytes),
                        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                        Err(e) => return Err(format!("{}: {e}", path.display())),
                    }
                }
                Mount::Pack(pack) if pack.contains(&name) => return pack.read(&name),
                Mount::Pack(_) => {}
                Mount::Files(files) => {
                    if let Some((_, bytes)) = files.iter().find(|(n, _)| *n == name) {
                        return Ok(bytes.to_vec());
                    }
                }
            }
        }
        Err(format!("{name}: not found"))
    }

    pub fn exists(&self, name: &str) -> bool {
        let Ok(name) = normalize(name) else {
            return false;
        };
        self.mounts.iter().any(|m| match m {
            Mount::Dir(dir) => dir.join(&name).is_file(),
            Mount::Pack(pack) => pack.contains(&name),
            Mount::Files(files) => files.iter().any(|(n, _)| *n == name),
        })
    }

    /// The names of files in a folder (not below it), across mounts,
    /// sorted and without repeats.
    pub fn list(&self, folder: &str) -> Vec<String> {
        let prefix = match normalize(folder) {
            Ok(f) => format!("{f}/"),
            Err(_) => String::new(),
        };
        let mut names = std::collections::BTreeSet::new();
        for mount in &self.mounts {
            match mount {
                Mount::Dir(dir) => {
                    let Ok(entries) = std::fs::read_dir(dir.join(&prefix)) else {
                        continue;
                    };
                    for e in entries.flatten() {
                        if e.path().is_file() {
                            names.insert(format!("{prefix}{}", e.file_name().to_string_lossy()));
                        }
                    }
                }
                Mount::Files(files) => {
                    for (n, _) in files {
                        if n.strip_prefix(&prefix)
                            .is_some_and(|rest| !rest.contains('/'))
                        {
                            names.insert(n.clone());
                        }
                    }
                }
                Mount::Pack(pack) => {
                    for n in pack.names() {
                        if n.strip_prefix(&prefix)
                            .is_some_and(|rest| !rest.contains('/'))
                        {
                            names.insert(n.to_string());
                        }
                    }
                }
            }
        }
        names.into_iter().collect()
    }
}

/// CRC-32 (IEEE), the checksum zip and PNG use.
pub fn crc32(bytes: &[u8]) -> u32 {
    static TABLE: std::sync::OnceLock<[u32; 256]> = std::sync::OnceLock::new();
    let table = TABLE.get_or_init(|| {
        let mut t = [0u32; 256];
        for (i, slot) in t.iter_mut().enumerate() {
            let mut c = i as u32;
            for _ in 0..8 {
                c = if c & 1 != 0 {
                    0xEDB8_8320 ^ (c >> 1)
                } else {
                    c >> 1
                };
            }
            *slot = c;
        }
        t
    });
    let mut c = !0u32;
    for &b in bytes {
        c = table[((c ^ b as u32) & 0xFF) as usize] ^ (c >> 8);
    }
    !c
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scratch(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("stage-vfs-{}-{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn files_built_in_read_over_a_folder() {
        let dir = scratch("built_in");
        std::fs::create_dir_all(dir.join("shaders")).unwrap();
        std::fs::write(dir.join("shaders/a.spv"), b"disk").unwrap();
        std::fs::write(dir.join("shaders/b.spv"), b"disk").unwrap();
        let mut vfs = Vfs::dir(&dir);
        vfs.mount_files(&[("shaders/a.spv", b"built"), ("./shaders/c.spv", b"c")])
            .unwrap();
        assert_eq!(vfs.read("shaders/a.spv").unwrap(), b"built");
        assert_eq!(vfs.read("shaders/b.spv").unwrap(), b"disk");
        assert!(vfs.exists("shaders/c.spv"));
        assert_eq!(
            vfs.list("shaders"),
            ["shaders/a.spv", "shaders/b.spv", "shaders/c.spv"]
        );
        assert!(vfs.mount_files(&[("../x", b"")]).is_err());
    }

    #[test]
    fn crc_matches_the_standard() {
        assert_eq!(crc32(b"123456789"), 0xCBF4_3926);
    }

    #[test]
    fn names_normalize_and_refuse_climbing() {
        assert_eq!(normalize("./a//b\\c.png").unwrap(), "a/b/c.png");
        assert!(normalize("a/../b").is_err());
        assert!(normalize("/").is_err());
    }

    #[test]
    fn loose_files_override_a_pack() {
        let dir = scratch("override");
        let pack = dir.join("base.spak");
        write_pack(
            &pack,
            &[
                ("images/a.png".into(), b"pack a".to_vec()),
                ("images/b.png".into(), b"pack b".to_vec()),
                ("images/sub/c.png".into(), b"c".to_vec()),
            ],
        )
        .unwrap();
        let loose = dir.join("loose");
        std::fs::create_dir_all(loose.join("images")).unwrap();
        std::fs::write(loose.join("images/a.png"), b"loose a").unwrap();

        let mut vfs = Vfs::new();
        vfs.mount_pack(&pack).unwrap();
        vfs.mount_dir(&loose);
        assert_eq!(vfs.read("images/a.png").unwrap(), b"loose a");
        assert_eq!(vfs.read("/images/b.png").unwrap(), b"pack b");
        assert!(vfs.read("images/none.png").is_err());
        assert!(vfs.exists("images/sub/c.png"));
        assert_eq!(vfs.list("images"), vec!["images/a.png", "images/b.png"]);
    }

    #[test]
    fn a_damaged_pack_is_caught() {
        let dir = scratch("damage");
        let pack = dir.join("p.spak");
        write_pack(&pack, &[("x".into(), b"hello world".to_vec())]).unwrap();
        let mut bytes = std::fs::read(&pack).unwrap();
        bytes[HEADER as usize] ^= 0xFF;
        std::fs::write(&pack, bytes).unwrap();
        let p = Pack::open(&pack).unwrap();
        assert!(p.read("x").unwrap_err().contains("damaged"));
    }

    #[test]
    fn duplicate_names_are_refused() {
        let dir = scratch("dupe");
        let r = write_pack(
            &dir.join("p.spak"),
            &[("a".into(), vec![1]), ("./a".into(), vec![2])],
        );
        assert!(r.is_err());
    }
}
