//! Gamepad mappings in SDL's format, for pads whose driver can't say which
//! button is which.
//!
//! A pad on a generic driver reports numbered buttons and axes in whatever
//! order its maker chose. A mapping names them, one pad model a line:
//!
//! ```text
//! 03000000c82d00000660000011010000,8BitDo Pro 2,a:b1,b:b0,x:b4,y:b3,leftx:a0,dpup:h0.1,...
//! ```
//!
//! The first field identifies the pad (a [`Guid`] built from its bus,
//! vendor, product, version and name). The rest bind the pad's numbered
//! inputs (`b` buttons, `a` axes, `h` hats) to a standard pad's. Taking
//! SDL's format means a mapping written for SDL, such as a line of the
//! community's `gamecontrollerdb.txt`, works here unchanged.
//!
//! Stage carries SDL's own mappings for Linux. An app adds more with
//! [`add_mappings`], which win over those for the same pad.

use std::fmt;
use std::sync::{Mutex, OnceLock};

use super::pad::{Axis, Button, Family};

/// SDL's built-in mappings for Linux's event devices.
const BUILT_IN: &str = include_str!("gamepads.txt");

/// The platform name mappings give in their `platform:` field.
const PLATFORM: &str = if cfg!(target_os = "linux") {
    "Linux"
} else if cfg!(target_os = "windows") {
    "Windows"
} else if cfg!(target_os = "macos") {
    "Mac OS X"
} else if cfg!(target_os = "android") {
    "Android"
} else if cfg!(target_os = "ios") {
    "iOS"
} else {
    ""
};

/// A pad model's identity as SDL builds it: bus, a checksum of the name,
/// vendor, product and version, as little-endian 16-bit fields.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Guid(pub [u8; 16]);

impl Guid {
    pub fn new(bus: u16, vendor: u16, product: u16, version: u16, name: &str) -> Guid {
        let mut b = [0u8; 16];
        b[0..2].copy_from_slice(&bus.to_le_bytes());
        b[2..4].copy_from_slice(&crc16(name.as_bytes()).to_le_bytes());
        if vendor != 0 {
            b[4..6].copy_from_slice(&vendor.to_le_bytes());
            b[8..10].copy_from_slice(&product.to_le_bytes());
            b[12..14].copy_from_slice(&version.to_le_bytes());
        } else {
            // A device with no vendor is known by its name instead.
            let n = name.len().min(11);
            b[4..4 + n].copy_from_slice(&name.as_bytes()[..n]);
        }
        Guid(b)
    }

    /// From 32 hex digits.
    pub fn parse(hex: &str) -> Option<Guid> {
        if hex.len() != 32 || !hex.is_ascii() {
            return None;
        }
        let mut b = [0u8; 16];
        for (i, byte) in b.iter_mut().enumerate() {
            *byte = u8::from_str_radix(&hex[i * 2..i * 2 + 2], 16).ok()?;
        }
        Some(Guid(b))
    }

    fn crc(&self) -> u16 {
        u16::from_le_bytes([self.0[2], self.0[3]])
    }

    /// Whether the version field is the version, not part of a name.
    fn has_version(&self) -> bool {
        self.0[4..6] != [0, 0]
    }

    /// The identity with the checksum, and with the version unless
    /// `version`, left out.
    fn key(&self, version: bool) -> [u8; 16] {
        let mut b = self.0;
        b[2] = 0;
        b[3] = 0;
        if !version && self.has_version() {
            b[12] = 0;
            b[13] = 0;
        }
        b
    }
}

impl fmt::Display for Guid {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.0.iter().try_for_each(|b| write!(f, "{b:02x}"))
    }
}

/// SDL's name checksum: CRC-16 with polynomial 0xA001, from zero.
fn crc16(data: &[u8]) -> u16 {
    let mut crc = 0u16;
    for &b in data {
        crc ^= u16::from(b);
        for _ in 0..8 {
            crc = if crc & 1 != 0 {
                (crc >> 1) ^ 0xa001
            } else {
                crc >> 1
            };
        }
    }
    crc
}

/// Which part of an axis is meant.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Half {
    Full,
    /// From the centre to the maximum.
    Positive,
    /// From the centre to the minimum.
    Negative,
}

/// One of a pad's numbered inputs, in SDL's numbering for the platform.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Input {
    Button(u16),
    Axis {
        index: u16,
        half: Half,
        invert: bool,
    },
    /// A hat's direction: 1 up, 2 right, 4 down, 8 left.
    Hat {
        index: u8,
        mask: u8,
    },
}

/// What a numbered input is on a standard pad.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Output {
    Button(Button),
    Axis { axis: Axis, half: Half },
}

/// One pad model's mapping.
#[derive(Clone, Debug, PartialEq)]
pub struct Mapping {
    pub guid: Guid,
    pub name: String,
    /// What's printed on the face buttons, when the mapping says.
    pub family: Option<Family>,
    pub binds: Vec<(Input, Output)>,
    /// Added by the app rather than carried by Stage.
    pub added: bool,
    /// The name checksum to match, 0 for any.
    crc: u16,
}

impl Mapping {
    /// One line of a mapping file. `Ok(None)` for a line that isn't a
    /// mapping, or is one for another platform.
    pub fn parse(line: &str) -> Result<Option<Mapping>, String> {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') {
            return Ok(None);
        }
        let mut fields = line.split(',');
        let id = fields.next().unwrap_or_default();
        let guid = Guid::parse(id).ok_or_else(|| format!("'{id}' isn't a pad id"))?;
        let name = fields.next().unwrap_or_default().to_string();
        let mut mapping = Mapping {
            guid,
            name,
            family: None,
            binds: Vec::new(),
            added: false,
            crc: guid.crc(),
        };
        // SDL's swaps for mappings written by the face buttons' labels.
        let swap = if line.contains(",hint:SDL_GAMECONTROLLER_USE_BUTTON_LABELS:=1") {
            |b: Button| match b {
                Button::South => Button::East,
                Button::East => Button::South,
                Button::West => Button::North,
                Button::North => Button::West,
                b => b,
            }
        } else if line.contains(",hint:SDL_GAMECONTROLLER_USE_GAMECUBE_LABELS:=1") {
            |b: Button| match b {
                Button::East => Button::West,
                Button::West => Button::East,
                b => b,
            }
        } else {
            |b: Button| b
        };
        for field in fields.filter(|f| !f.is_empty()) {
            let Some((to, from)) = field.split_once(':') else {
                continue;
            };
            match to {
                "platform" if from != PLATFORM => return Ok(None),
                "crc" => {
                    mapping.crc = u16::from_str_radix(from, 16)
                        .map_err(|_| format!("{}: bad crc '{from}'", mapping.name))?;
                }
                "face" => {
                    mapping.family = match from {
                        "abxy" => Some(Family::Xbox),
                        "bayx" => Some(Family::Nintendo),
                        "sony" => Some(Family::PlayStation),
                        _ => None,
                    }
                }
                _ => {
                    // Fields Stage has no use for (hints, sdk versions,
                    // SDL's further misc buttons) are skipped.
                    let (Some(output), Some(input)) = (output(to), input(from)) else {
                        continue;
                    };
                    let output = match output {
                        Output::Button(b) => Output::Button(swap(b)),
                        o => o,
                    };
                    mapping.binds.push((input, output));
                }
            }
        }
        Ok(Some(mapping))
    }
}

fn output(name: &str) -> Option<Output> {
    let (half, name) = match name.as_bytes().first() {
        Some(b'+') => (Half::Positive, &name[1..]),
        Some(b'-') => (Half::Negative, &name[1..]),
        _ => (Half::Full, name),
    };
    let axis = match name {
        "leftx" => Some(Axis::LeftX),
        "lefty" => Some(Axis::LeftY),
        "rightx" => Some(Axis::RightX),
        "righty" => Some(Axis::RightY),
        "lefttrigger" => Some(Axis::LeftTrigger),
        "righttrigger" => Some(Axis::RightTrigger),
        _ => None,
    };
    if let Some(axis) = axis {
        return Some(Output::Axis { axis, half });
    }
    use Button::*;
    Some(Output::Button(match name {
        "a" => South,
        "b" => East,
        "x" => West,
        "y" => North,
        "back" => Back,
        "guide" => Guide,
        "start" => Start,
        "leftstick" => LeftStick,
        "rightstick" => RightStick,
        "leftshoulder" => LeftShoulder,
        "rightshoulder" => RightShoulder,
        "dpup" => DpadUp,
        "dpdown" => DpadDown,
        "dpleft" => DpadLeft,
        "dpright" => DpadRight,
        "misc1" => Misc,
        "paddle1" => Paddle1,
        "paddle2" => Paddle2,
        "paddle3" => Paddle3,
        "paddle4" => Paddle4,
        "touchpad" => Touchpad,
        _ => return None,
    }))
}

fn input(s: &str) -> Option<Input> {
    let (half, s) = match s.as_bytes().first() {
        Some(b'+') => (Half::Positive, &s[1..]),
        Some(b'-') => (Half::Negative, &s[1..]),
        _ => (Half::Full, s),
    };
    let (invert, s) = match s.strip_suffix('~') {
        Some(s) => (true, s),
        None => (false, s),
    };
    if let Some(n) = s.strip_prefix('b') {
        return Some(Input::Button(n.parse().ok()?));
    }
    if let Some(n) = s.strip_prefix('a') {
        return Some(Input::Axis {
            index: n.parse().ok()?,
            half,
            invert,
        });
    }
    let (index, mask) = s.strip_prefix('h')?.split_once('.')?;
    Some(Input::Hat {
        index: index.parse().ok()?,
        mask: mask.parse().ok()?,
    })
}

fn db() -> &'static Mutex<Vec<Mapping>> {
    static DB: OnceLock<Mutex<Vec<Mapping>>> = OnceLock::new();
    DB.get_or_init(|| {
        let mut db = Vec::new();
        for line in BUILT_IN.lines() {
            // SDL's list has a line or two it can't read either.
            if let Ok(Some(m)) = Mapping::parse(line) {
                db.push(m);
            }
        }
        Mutex::new(db)
    })
}

/// Add mappings, one a line in SDL's format, such as the text of a
/// `gamecontrollerdb.txt`. Each replaces any mapping for the same pad, and
/// applies to pads connected from then on. Lines for other platforms are
/// skipped. The count taken, or the first line that couldn't be read.
pub fn add_mappings(text: &str) -> Result<usize, String> {
    let mut taken = Vec::new();
    for (i, line) in text.lines().enumerate() {
        match Mapping::parse(line) {
            Ok(Some(mut m)) => {
                m.added = true;
                taken.push(m);
            }
            Ok(None) => {}
            Err(e) => return Err(format!("mapping line {}: {e}", i + 1)),
        }
    }
    let count = taken.len();
    let mut db = db().lock().unwrap_or_else(|e| e.into_inner());
    for m in taken {
        db.retain(|old| old.guid != m.guid || old.crc != m.crc);
        db.push(m);
    }
    Ok(count)
}

/// The mapping for a pad, as SDL picks it: the version and name checksum
/// matching first, then either one relaxed. Later mappings win.
pub fn find(guid: &Guid) -> Option<Mapping> {
    let db = db().lock().unwrap_or_else(|e| e.into_inner());
    for (version, exact_crc) in [(true, true), (true, false), (false, true), (false, false)] {
        let key = guid.key(version);
        let crc = guid.crc();
        let hit = db
            .iter()
            .rev()
            .find(|m| m.guid.key(version) == key && (m.crc == crc || (!exact_crc && m.crc == 0)));
        if let Some(m) = hit {
            return Some(m.clone());
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_guid_is_sdls() {
        // An Xbox 360 pad as Linux reports it, without its name checksum.
        let g = Guid::new(3, 0x045e, 0x028e, 0x0114, "");
        assert_eq!(g.to_string(), "030000005e0400008e02000014010000");
        assert_eq!(Guid::parse(&g.to_string()), Some(g));
        // CRC-16/ARC's check value.
        assert_eq!(crc16(b"123456789"), 0xbb3d);
    }

    #[test]
    fn a_line_reads_into_binds() {
        let m = Mapping::parse(&format!(
            "03000000c82d00000660000011010000,8BitDo Pro 2,a:b1,b:b0,dpup:h0.1,\
             -leftx:-a0,lefttrigger:a5~,misc1:b17,face:bayx,misc5:b9,platform:{PLATFORM},"
        ))
        .unwrap()
        .unwrap();
        assert_eq!(m.name, "8BitDo Pro 2");
        assert_eq!(m.family, Some(Family::Nintendo));
        assert_eq!(
            m.binds,
            [
                (Input::Button(1), Output::Button(Button::South)),
                (Input::Button(0), Output::Button(Button::East)),
                (
                    Input::Hat { index: 0, mask: 1 },
                    Output::Button(Button::DpadUp)
                ),
                (
                    Input::Axis {
                        index: 0,
                        half: Half::Negative,
                        invert: false
                    },
                    Output::Axis {
                        axis: Axis::LeftX,
                        half: Half::Negative
                    }
                ),
                (
                    Input::Axis {
                        index: 5,
                        half: Half::Full,
                        invert: true
                    },
                    Output::Axis {
                        axis: Axis::LeftTrigger,
                        half: Half::Full
                    }
                ),
                (Input::Button(17), Output::Button(Button::Misc)),
            ]
        );
    }

    #[test]
    fn other_platforms_and_comments_are_skipped() {
        let elsewhere = if PLATFORM == "Linux" {
            "Windows"
        } else {
            "Linux"
        };
        let other = format!("03000000c82d00000660000011010000,x,a:b0,platform:{elsewhere},");
        assert_eq!(Mapping::parse(&other), Ok(None));
        assert_eq!(Mapping::parse("# note"), Ok(None));
        assert!(Mapping::parse("nope,x,a:b0").is_err());
    }

    #[test]
    fn label_hints_swap_the_face_buttons() {
        let m = Mapping::parse(
            "03000000000000000000000000000000,x,a:b0,x:b2,hint:SDL_GAMECONTROLLER_USE_BUTTON_LABELS:=1,",
        )
        .unwrap()
        .unwrap();
        assert_eq!(m.binds[0].1, Output::Button(Button::East));
        assert_eq!(m.binds[1].1, Output::Button(Button::North));
        // The negated hint is SDL's default and swaps nothing.
        let m = Mapping::parse(
            "03000000000000000000000000000000,x,a:b0,hint:!SDL_GAMECONTROLLER_USE_BUTTON_LABELS:=1,",
        )
        .unwrap()
        .unwrap();
        assert_eq!(m.binds[0].1, Output::Button(Button::South));
    }

    #[test]
    fn lookup_relaxes_the_version_and_an_added_mapping_wins() {
        // SDL's built-in list has the 8BitDo Pro 2 over USB at version 0x0111.
        let pro2 = |version| Guid::new(3, 0x2dc8, 0x6006, version, "8BitDo Pro 2");
        let built_in = find(&pro2(0x0111)).expect("built in");
        assert!(!built_in.added);
        assert!(find(&pro2(0x0999)).is_some(), "any version");
        add_mappings("03000000c82d00000660000099090000,Mine,a:b3,\n").unwrap();
        assert_eq!(find(&pro2(0x0999)).unwrap().name, "Mine");
        assert!(!find(&pro2(0x0111)).unwrap().added, "exact version first");
        assert!(add_mappings("0,bad").unwrap_err().contains("line 1"));
    }

    #[test]
    fn the_built_in_list_reads() {
        let db = db().lock().unwrap();
        assert!(db.len() > 250, "{}", db.len());
    }
}
