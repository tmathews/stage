//! Gamepads through the kernel's event devices (`/dev/input/event*`).
//!
//! Every read is non-blocking, so a frame never waits on a pad. Devices are
//! opened without grabbing them, since the desktop and other apps share
//! them. New nodes are found through inotify, or a slow rescan where that is
//! unavailable.
//!
//! The kernel's drivers agree on most of a pad and differ on the rest:
//!
//! | Difference | How It Is Read |
//! | --- | --- |
//! | Codes 0x133 and 0x134 | Sony and Nintendo drivers mean north and west; the rest mean the Xbox letters X (west) and Y (north) |
//! | Right stick | `RX`/`RY` when present, with triggers on `Z`/`RZ`; otherwise `Z`/`RZ`, with triggers on `BRAKE`/`GAS` |
//! | D-pad | A hat, four d-pad buttons, or four high buttons on some wireless receivers |
//! | Triggers | Analog axes, whose button codes are then ignored, or buttons only |
//! | N64 pad | Its four C buttons are the right stick pushed fully |

use std::collections::{HashMap, HashSet};
use std::ffi::CString;
use std::io;
use std::mem::{size_of, zeroed};
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd, RawFd};
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use crate::input::{Axis, Button, Family, PadEvent, MAX_PADS};

const DIR: &str = "/dev/input";

const EV_SYN: u16 = 0x00;
const EV_KEY: u16 = 0x01;
const EV_ABS: u16 = 0x03;
const EV_FF: u16 = 0x15;
const SYN_REPORT: u16 = 0;
const SYN_DROPPED: u16 = 3;

const BTN_MISC: u16 = 0x100;
/// Also `BTN_GAMEPAD`: every gamepad driver reports it.
const BTN_SOUTH: u16 = 0x130;
const BTN_EAST: u16 = 0x131;
const BTN_C: u16 = 0x132;
/// Named both `BTN_NORTH` and `BTN_X`; drivers split on which they meant.
const BTN_133: u16 = 0x133;
/// Named both `BTN_WEST` and `BTN_Y`.
const BTN_134: u16 = 0x134;
const BTN_TL: u16 = 0x136;
const BTN_TR: u16 = 0x137;
const BTN_TL2: u16 = 0x138;
const BTN_TR2: u16 = 0x139;
const BTN_SELECT: u16 = 0x13a;
const BTN_START: u16 = 0x13b;
const BTN_MODE: u16 = 0x13c;
const BTN_THUMBL: u16 = 0x13d;
const BTN_THUMBR: u16 = 0x13e;
const BTN_DPAD_UP: u16 = 0x220;
const BTN_TRIGGER_HAPPY1: u16 = 0x2c0;
const KEY_MAX: u16 = 0x2ff;

const ABS_X: u16 = 0x00;
const ABS_Y: u16 = 0x01;
const ABS_Z: u16 = 0x02;
const ABS_RX: u16 = 0x03;
const ABS_RY: u16 = 0x04;
const ABS_RZ: u16 = 0x05;
const ABS_GAS: u16 = 0x09;
const ABS_BRAKE: u16 = 0x0a;
const ABS_HAT0X: u16 = 0x10;
const ABS_HAT0Y: u16 = 0x11;
const ABS_MAX: u16 = 0x3f;

const FF_RUMBLE: u16 = 0x50;
const FF_MAX: u16 = 0x7f;

const INPUT_PROP_POINTER: u16 = 0x00;
const INPUT_PROP_BUTTONPAD: u16 = 0x02;
const INPUT_PROP_ACCELEROMETER: u16 = 0x06;

const VENDOR_SONY: u16 = 0x054c;
const VENDOR_NINTENDO: u16 = 0x057e;
const PRODUCT_N64: u16 = 0x2019;
/// The N64 pad's C buttons as its driver sends them: up, down, left, right.
const N64_C: [u16; 4] = [BTN_SELECT, BTN_133, BTN_134, BTN_C];

/// A trigger counts as pressed from here, and released below the lower
/// mark, so a finger resting near the line does not chatter.
const TRIGGER_DOWN: f32 = 0.5;
const TRIGGER_UP: f32 = 0.4;

/// How long a new node may stay unreadable while udev sets its access.
const PERMISSION_WAIT: Duration = Duration::from_secs(3);
const RETRY_EVERY: Duration = Duration::from_millis(100);
/// The rescan interval when inotify is unavailable.
const RESCAN_EVERY: Duration = Duration::from_secs(1);

// The asm-generic ioctl encoding (x86, ARM, RISC-V).
const fn ioc(dir: u64, nr: u64, size: usize) -> u64 {
    (dir << 30) | ((size as u64) << 16) | ((b'E' as u64) << 8) | nr
}
const IOC_WRITE: u64 = 1;
const IOC_READ: u64 = 2;
const EVIOCGID: u64 = ioc(IOC_READ, 0x02, size_of::<libc::input_id>());
const fn eviocgname(len: usize) -> u64 {
    ioc(IOC_READ, 0x06, len)
}
const fn eviocgprop(len: usize) -> u64 {
    ioc(IOC_READ, 0x09, len)
}
const fn eviocgkey(len: usize) -> u64 {
    ioc(IOC_READ, 0x18, len)
}
const fn eviocgbit(ev: u16, len: usize) -> u64 {
    ioc(IOC_READ, 0x20 + ev as u64, len)
}
const fn eviocgabs(abs: u16) -> u64 {
    ioc(
        IOC_READ,
        0x40 + abs as u64,
        size_of::<libc::input_absinfo>(),
    )
}
const EVIOCSFF: u64 = ioc(IOC_WRITE, 0x80, size_of::<libc::ff_effect>());

const fn bit_bytes(max: u16) -> usize {
    max as usize / 8 + 1
}

fn bit(bits: &[u8], n: u16) -> bool {
    bits.get(n as usize / 8)
        .is_some_and(|b| b & (1 << (n % 8)) != 0)
}

/// Whether a device is a gamepad: it has the gamepad button and a stick,
/// and is not a pad's motion sensor or touchpad, which drivers expose as
/// sibling devices.
fn is_gamepad(keys: &[u8], abs: &[u8], props: &[u8]) -> bool {
    bit(keys, BTN_SOUTH)
        && bit(abs, ABS_X)
        && ![
            INPUT_PROP_POINTER,
            INPUT_PROP_BUTTONPAD,
            INPUT_PROP_ACCELEROMETER,
        ]
        .iter()
        .any(|&p| bit(props, p))
}

/// The lowest empty slot.
fn free_slot<T>(slots: &[Option<T>]) -> Option<usize> {
    slots.iter().position(Option::is_none)
}

/// A stick reading in -1..1. The range's middle step reads exactly 0 and
/// both ends exactly ±1, even when the range has no single middle value.
fn stick(v: i32, min: i32, max: i32) -> f32 {
    if max <= min {
        return 0.0;
    }
    let (v, min, max) = (v.clamp(min, max) as i64, min as i64, max as i64);
    let centre = min + (max - min + 1) / 2;
    let r = if v < centre {
        (v - centre) as f64 / (centre - min) as f64
    } else if max > centre {
        (v - centre) as f64 / (max - centre) as f64
    } else {
        0.0
    };
    r as f32
}

/// A trigger reading in 0..1.
fn trigger(v: i32, min: i32, max: i32) -> f32 {
    if max <= min {
        return 0.0;
    }
    ((v.clamp(min, max) as i64 - min as i64) as f64 / (max as i64 - min as i64) as f64) as f32
}

fn is_trigger(a: Axis) -> bool {
    matches!(a, Axis::LeftTrigger | Axis::RightTrigger)
}

/// How a pad's face and extra codes are laid out.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Layout {
    /// 0x133 is north and 0x134 west.
    Positional,
    /// 0x133 is the Xbox X (west) and 0x134 its Y (north).
    Letters,
}

/// One absolute axis of a device and its range.
#[derive(Clone, Copy, Debug)]
struct Abs {
    code: u16,
    axis: Axis,
    min: i32,
    max: i32,
}

/// Turns one device's evdev events into [`PadEvent`]s. It keeps the pad's
/// logical state and emits only changes, so a resync can replay the full
/// device state through it without repeating events.
#[derive(Debug)]
struct Mapper {
    layout: Layout,
    n64: bool,
    /// Some wireless receivers send the d-pad as the first four high
    /// buttons (left, right, up, down) instead of a hat.
    happy_dpad: bool,
    abs: Vec<Abs>,
    /// Triggers arrive as axes, so their button codes are ignored.
    analog_triggers: bool,
    hat: (i32, i32),
    /// The N64 pad's C buttons held: up, down, left, right.
    c: [bool; 4],
    held: u32,
    axes: [f32; 6],
}

impl Mapper {
    /// A mapper for a device with these ids, key codes and absolute axes
    /// (code, minimum, maximum).
    fn new(vendor: u16, product: u16, keys: &[u16], abs: &[(u16, i32, i32)]) -> Mapper {
        let layout = match vendor {
            VENDOR_SONY | VENDOR_NINTENDO => Layout::Positional,
            _ => Layout::Letters,
        };
        let has = |code: u16| abs.iter().any(|a| a.0 == code);
        let right_is_rx = has(ABS_RX) && has(ABS_RY);
        let role = |code: u16| match code {
            ABS_X => Some(Axis::LeftX),
            ABS_Y => Some(Axis::LeftY),
            ABS_RX if right_is_rx => Some(Axis::RightX),
            ABS_RY if right_is_rx => Some(Axis::RightY),
            ABS_Z if right_is_rx => Some(Axis::LeftTrigger),
            ABS_RZ if right_is_rx => Some(Axis::RightTrigger),
            ABS_Z => Some(Axis::RightX),
            ABS_RZ => Some(Axis::RightY),
            ABS_BRAKE => Some(Axis::LeftTrigger),
            ABS_GAS => Some(Axis::RightTrigger),
            _ => None,
        };
        let abs: Vec<Abs> = abs
            .iter()
            .filter_map(|&(code, min, max)| {
                Some(Abs {
                    code,
                    axis: role(code)?,
                    min,
                    max,
                })
            })
            .collect();
        let has_dpad = (BTN_DPAD_UP..BTN_DPAD_UP + 4).any(|c| keys.contains(&c));
        let happy_dpad = !has(ABS_HAT0X)
            && !has_dpad
            && (BTN_TRIGGER_HAPPY1..BTN_TRIGGER_HAPPY1 + 4).all(|c| keys.contains(&c));
        Mapper {
            layout,
            n64: vendor == VENDOR_NINTENDO && product == PRODUCT_N64,
            happy_dpad,
            analog_triggers: abs.iter().any(|a| is_trigger(a.axis)),
            abs,
            hat: (0, 0),
            c: [false; 4],
            held: 0,
            axes: [0.0; 6],
        }
    }

    /// The button a key code is on this pad.
    fn button(&self, code: u16) -> Option<Button> {
        use Button::*;
        Some(match code {
            BTN_SOUTH => South,
            BTN_EAST => East,
            BTN_133 if self.layout == Layout::Positional => North,
            BTN_133 => West,
            BTN_134 if self.layout == Layout::Positional => West,
            BTN_134 => North,
            BTN_TL => LeftShoulder,
            BTN_TR => RightShoulder,
            BTN_TL2 if !self.analog_triggers => LeftTrigger,
            BTN_TR2 if !self.analog_triggers => RightTrigger,
            BTN_SELECT => Back,
            BTN_START => Start,
            BTN_MODE => Guide,
            BTN_THUMBL => LeftStick,
            BTN_THUMBR => RightStick,
            c if (BTN_DPAD_UP..BTN_DPAD_UP + 4).contains(&c) => {
                [DpadUp, DpadDown, DpadLeft, DpadRight][(c - BTN_DPAD_UP) as usize]
            }
            c if self.happy_dpad && (BTN_TRIGGER_HAPPY1..BTN_TRIGGER_HAPPY1 + 4).contains(&c) => {
                [DpadLeft, DpadRight, DpadUp, DpadDown][(c - BTN_TRIGGER_HAPPY1) as usize]
            }
            _ => return None,
        })
    }

    /// One evdev event, with any resulting changes pushed onto `out`.
    fn event(&mut self, slot: usize, ty: u16, code: u16, value: i32, out: &mut Vec<PadEvent>) {
        match ty {
            // 2 is the kernel's autorepeat, not the pad's.
            EV_KEY if value == 2 => {}
            EV_KEY => {
                let down = value != 0;
                if let Some(i) = N64_C.iter().position(|&c| c == code).filter(|_| self.n64) {
                    self.c[i] = down;
                    let end = |low: bool, high: bool| match (low, high) {
                        (true, false) => -1.0,
                        (false, true) => 1.0,
                        _ => 0.0,
                    };
                    let (axis, v) = if i < 2 {
                        (Axis::RightY, end(self.c[0], self.c[1]))
                    } else {
                        (Axis::RightX, end(self.c[2], self.c[3]))
                    };
                    self.set_axis(slot, axis, v, out);
                    return;
                }
                match self.button(code) {
                    // A button-only trigger also drives its axis, fully.
                    Some(Button::LeftTrigger) => {
                        self.set_axis(slot, Axis::LeftTrigger, down as u8 as f32, out)
                    }
                    Some(Button::RightTrigger) => {
                        self.set_axis(slot, Axis::RightTrigger, down as u8 as f32, out)
                    }
                    Some(b) => self.set_button(slot, b, down, out),
                    None => {}
                }
            }
            EV_ABS if code == ABS_HAT0X || code == ABS_HAT0Y => {
                if code == ABS_HAT0X {
                    self.hat.0 = value.signum();
                } else {
                    self.hat.1 = value.signum();
                }
                let (x, y) = self.hat;
                let dirs = [
                    (Button::DpadLeft, x < 0),
                    (Button::DpadRight, x > 0),
                    (Button::DpadUp, y < 0),
                    (Button::DpadDown, y > 0),
                ];
                // Releases first, so a roll never reads as opposites held.
                for want in [false, true] {
                    for (b, down) in dirs.into_iter().filter(|d| d.1 == want) {
                        self.set_button(slot, b, down, out);
                    }
                }
            }
            EV_ABS => {
                if let Some(a) = self.abs.iter().find(|a| a.code == code).copied() {
                    let v = if is_trigger(a.axis) {
                        trigger(value, a.min, a.max)
                    } else {
                        stick(value, a.min, a.max)
                    };
                    self.set_axis(slot, a.axis, v, out);
                }
            }
            _ => {}
        }
    }

    fn set_button(&mut self, slot: usize, button: Button, down: bool, out: &mut Vec<PadEvent>) {
        if (self.held & button.bit() != 0) == down {
            return;
        }
        self.held ^= button.bit();
        out.push(PadEvent::Button { slot, button, down });
    }

    /// Sets an axis, and for a trigger its button past the threshold.
    fn set_axis(&mut self, slot: usize, axis: Axis, value: f32, out: &mut Vec<PadEvent>) {
        if self.axes[axis as usize] != value {
            self.axes[axis as usize] = value;
            out.push(PadEvent::Axis { slot, axis, value });
        }
        let button = match axis {
            Axis::LeftTrigger => Button::LeftTrigger,
            Axis::RightTrigger => Button::RightTrigger,
            _ => return,
        };
        let held = self.held & button.bit() != 0;
        let down = if held {
            value >= TRIGGER_UP
        } else {
            value >= TRIGGER_DOWN
        };
        self.set_button(slot, button, down, out);
    }

    /// Lets go of everything, so nothing stays held after a disconnect.
    fn release_all(&mut self, slot: usize, out: &mut Vec<PadEvent>) {
        for &axis in crate::input::ALL_AXES {
            self.set_axis(slot, axis, 0.0, out);
        }
        for &button in crate::input::ALL_BUTTONS {
            self.set_button(slot, button, false, out);
        }
        self.hat = (0, 0);
        self.c = [false; 4];
    }
}

/// An open pad.
struct Device {
    path: PathBuf,
    fd: OwnedFd,
    mapper: Mapper,
    /// Key and axis codes to replay when the kernel drops events.
    keys: Vec<u16>,
    abs: Vec<u16>,
    /// The uploaded rumble effect's id (-1 before the first upload), when
    /// the device rumbles and was opened for writing.
    rumble: Option<i16>,
    /// Events were dropped; skip until the next report, then resync.
    dropped: bool,
}

enum Opened {
    Pad(Box<Device>, String, Family),
    NotPad,
    /// Not readable yet: udev may still be setting its access.
    Denied,
    Gone,
}

fn ioctl<T>(fd: RawFd, req: u64, arg: *mut T) -> io::Result<i32> {
    // SAFETY: each request's size is encoded to match `T`, or the buffer
    // behind `arg` is at least that size.
    let r = unsafe { libc::ioctl(fd, req as _, arg) };
    if r < 0 {
        Err(io::Error::last_os_error())
    } else {
        Ok(r)
    }
}

fn open_node(path: &Path, flags: i32) -> io::Result<OwnedFd> {
    let c = CString::new(path.as_os_str().as_bytes()).map_err(|_| io::ErrorKind::InvalidInput)?;
    // SAFETY: `c` is a valid C string.
    let fd = unsafe { libc::open(c.as_ptr(), flags | libc::O_NONBLOCK | libc::O_CLOEXEC) };
    if fd < 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: `fd` was just opened and is owned by nothing else.
    Ok(unsafe { OwnedFd::from_raw_fd(fd) })
}

fn open_device(path: &Path) -> Opened {
    // Rumble needs write access; reading alone is still a working pad.
    let opened = open_node(path, libc::O_RDWR)
        .map(|fd| (fd, true))
        .or_else(|e| match e.raw_os_error() {
            Some(libc::EACCES | libc::EPERM | libc::EROFS) => {
                open_node(path, libc::O_RDONLY).map(|fd| (fd, false))
            }
            _ => Err(e),
        });
    let (fd, writable) = match opened {
        Ok(o) => o,
        Err(e) => {
            return match e.raw_os_error() {
                Some(libc::EACCES | libc::EPERM) => Opened::Denied,
                Some(libc::ENOENT | libc::ENODEV | libc::ENXIO) => Opened::Gone,
                _ => Opened::NotPad,
            }
        }
    };
    let raw = fd.as_raw_fd();
    let mut keys = [0u8; bit_bytes(KEY_MAX)];
    let mut abs = [0u8; bit_bytes(ABS_MAX)];
    let mut props = [0u8; bit_bytes(0x1f)];
    let mut ff = [0u8; bit_bytes(FF_MAX)];
    if ioctl(raw, eviocgbit(EV_KEY, keys.len()), keys.as_mut_ptr()).is_err()
        || ioctl(raw, eviocgbit(EV_ABS, abs.len()), abs.as_mut_ptr()).is_err()
    {
        return Opened::NotPad;
    }
    // Older kernels lack properties; no properties is then the answer.
    let _ = ioctl(raw, eviocgprop(props.len()), props.as_mut_ptr());
    if !is_gamepad(&keys, &abs, &props) {
        return Opened::NotPad;
    }
    // SAFETY: plain C structs, valid when zeroed.
    let mut id: libc::input_id = unsafe { zeroed() };
    let _ = ioctl(raw, EVIOCGID, &mut id);
    let mut name = [0u8; 256];
    let _ = ioctl(raw, eviocgname(name.len() - 1), name.as_mut_ptr());
    let end = name.iter().position(|&b| b == 0).unwrap_or(name.len());
    let name = String::from_utf8_lossy(&name[..end]).into_owned();

    let key_codes: Vec<u16> = (BTN_MISC..=KEY_MAX).filter(|&c| bit(&keys, c)).collect();
    let mut abs_codes = Vec::new();
    let mut ranges = Vec::new();
    for code in (ABS_X..=ABS_HAT0Y).filter(|&c| bit(&abs, c)) {
        // SAFETY: as above.
        let mut info: libc::input_absinfo = unsafe { zeroed() };
        if ioctl(raw, eviocgabs(code), &mut info).is_ok() {
            abs_codes.push(code);
            ranges.push((code, info.minimum, info.maximum));
        }
    }
    let rumble = (writable
        && ioctl(raw, eviocgbit(EV_FF, ff.len()), ff.as_mut_ptr()).is_ok()
        && bit(&ff, FF_RUMBLE))
    .then_some(-1);
    let mapper = Mapper::new(id.vendor, id.product, &key_codes, &ranges);
    // The N64 pad's A and B sit where an Xbox pad's do, so its prompts
    // read right with Xbox labels.
    let family = if mapper.n64 {
        Family::Xbox
    } else {
        Family::from_usb(id.vendor, id.product)
    };
    let device = Device {
        path: path.to_path_buf(),
        fd,
        mapper,
        keys: key_codes,
        abs: abs_codes,
        rumble,
        dropped: false,
    };
    Opened::Pad(Box::new(device), name, family)
}

impl Device {
    /// Replays the device's current state through the mapper, which emits
    /// whatever differs from what was last reported.
    fn resync(&mut self, slot: usize, out: &mut Vec<PadEvent>) {
        let raw = self.fd.as_raw_fd();
        let mut keys = [0u8; bit_bytes(KEY_MAX)];
        if ioctl(raw, eviocgkey(keys.len()), keys.as_mut_ptr()).is_ok() {
            for &code in &self.keys {
                self.mapper
                    .event(slot, EV_KEY, code, bit(&keys, code) as i32, out);
            }
        }
        for &code in &self.abs {
            // SAFETY: plain C struct, valid when zeroed.
            let mut info: libc::input_absinfo = unsafe { zeroed() };
            if ioctl(raw, eviocgabs(code), &mut info).is_ok() {
                self.mapper.event(slot, EV_ABS, code, info.value, out);
            }
        }
    }

    /// Reads everything queued. False when the device is gone.
    fn read(&mut self, slot: usize, out: &mut Vec<PadEvent>) -> bool {
        // SAFETY: plain C struct, valid when zeroed.
        let mut buf: [libc::input_event; 64] = unsafe { zeroed() };
        loop {
            // SAFETY: `buf` is writable for its full size.
            let n = unsafe {
                libc::read(
                    self.fd.as_raw_fd(),
                    buf.as_mut_ptr().cast(),
                    size_of::<[libc::input_event; 64]>(),
                )
            };
            if n < 0 {
                let e = io::Error::last_os_error();
                match e.raw_os_error() {
                    Some(libc::EAGAIN) => return true,
                    Some(libc::EINTR) => continue,
                    Some(libc::ENODEV) => return false,
                    _ => {
                        crate::log_w!("Input", "{}: {e}", self.path.display());
                        return false;
                    }
                }
            }
            let count = n as usize / size_of::<libc::input_event>();
            for ev in &buf[..count] {
                if self.dropped {
                    if ev.type_ == EV_SYN && ev.code == SYN_REPORT {
                        self.dropped = false;
                        self.resync(slot, out);
                    }
                } else if ev.type_ == EV_SYN && ev.code == SYN_DROPPED {
                    self.dropped = true;
                } else {
                    self.mapper.event(slot, ev.type_, ev.code, ev.value, out);
                }
            }
            if count < buf.len() {
                return true;
            }
        }
    }

    fn rumble(&mut self, strong: f32, weak: f32, seconds: f32) -> io::Result<()> {
        let Some(id) = self.rumble else {
            return Ok(());
        };
        let raw = self.fd.as_raw_fd();
        let magnitude = |x: f32| (x.clamp(0.0, 1.0) * 65535.0).round() as u16;
        let (strong, weak) = (magnitude(strong), magnitude(weak));
        let ms = (seconds.max(0.0) * 1000.0).round().min(65535.0) as u16;
        if strong == 0 && weak == 0 || ms == 0 {
            return if id >= 0 {
                play(raw, id, false)
            } else {
                Ok(())
            };
        }
        // SAFETY: plain C struct, valid when zeroed.
        let mut effect: libc::ff_effect = unsafe { zeroed() };
        effect.type_ = FF_RUMBLE;
        effect.id = id;
        effect.replay.length = ms;
        // The effect's union holds the rumble's two magnitudes first.
        let rumble: *mut u16 = effect.u.as_mut_ptr().cast();
        // SAFETY: the union is at least four bytes and suitably aligned.
        unsafe {
            rumble.write(strong);
            rumble.add(1).write(weak);
        }
        ioctl(raw, EVIOCSFF, &mut effect)?;
        // The kernel assigns the id on first upload; later ones update it.
        self.rumble = Some(effect.id);
        play(raw, effect.id, true)
    }
}

fn play(fd: RawFd, id: i16, on: bool) -> io::Result<()> {
    // SAFETY: plain C struct, valid when zeroed.
    let mut ev: libc::input_event = unsafe { zeroed() };
    ev.type_ = EV_FF;
    ev.code = id as u16;
    ev.value = on as i32;
    let size = size_of::<libc::input_event>();
    // SAFETY: `ev` is readable for `size` bytes.
    let n = unsafe { libc::write(fd, (&ev as *const libc::input_event).cast(), size) };
    if n < 0 {
        Err(io::Error::last_os_error())
    } else {
        Ok(())
    }
}

fn is_event_node(name: &[u8]) -> bool {
    name.starts_with(b"event") && name.len() > 5 && name[5..].iter().all(u8::is_ascii_digit)
}

/// The connected gamepads, in [`MAX_PADS`] stable slots.
///
/// Call [`Pads::poll`] once a frame. It never blocks: devices are read
/// non-blocking and hot-plug is noticed through inotify, or a rescan once a
/// second where inotify is unavailable. Devices are shared, not grabbed, so
/// the desktop and other apps still see them.
pub struct Pads {
    slots: [Option<Box<Device>>; MAX_PADS],
    inotify: Option<OwnedFd>,
    /// Nodes not readable yet, until when to keep trying.
    pending: HashMap<PathBuf, Instant>,
    next_retry: Instant,
    /// Nodes that are not gamepads, so they are not reopened every scan.
    ignored: HashSet<PathBuf>,
    next_scan: Instant,
    /// A pad found while every slot was taken; rescan when one frees.
    overflow: bool,
    /// Events from before the first poll.
    queued: Vec<PadEvent>,
}

impl Pads {
    /// Finds the pads connected now and starts watching for more. Their
    /// [`PadEvent::Connected`] events come from the first [`Pads::poll`].
    pub fn open() -> Pads {
        let now = Instant::now();
        let mut pads = Pads {
            slots: Default::default(),
            inotify: watch(),
            pending: HashMap::new(),
            next_retry: now,
            ignored: HashSet::new(),
            next_scan: now + RESCAN_EVERY,
            overflow: false,
            queued: Vec::new(),
        };
        if pads.inotify.is_none() {
            crate::log_i!(
                "Input",
                "no inotify on {DIR}; rescanning for pads every second"
            );
        }
        let mut out = Vec::new();
        pads.scan(now, &mut out);
        pads.queued = out;
        pads
    }

    /// Appends what changed since the last poll: connections, button and
    /// axis changes, and disconnections (after their held buttons go up).
    pub fn poll(&mut self, out: &mut Vec<PadEvent>) {
        out.append(&mut self.queued);
        let now = Instant::now();
        self.watch_events(now, out);
        if self.inotify.is_none() && now >= self.next_scan {
            self.next_scan = now + RESCAN_EVERY;
            self.scan(now, out);
        }
        if !self.pending.is_empty() && now >= self.next_retry {
            self.next_retry = now + RETRY_EVERY;
            let paths: Vec<PathBuf> = self.pending.keys().cloned().collect();
            for path in paths {
                self.try_open(&path, now, out);
            }
        }
        for slot in 0..MAX_PADS {
            let alive = match self.slots[slot].as_mut() {
                Some(d) => d.read(slot, out),
                None => continue,
            };
            if !alive {
                self.disconnect(slot, out);
            }
        }
        if self.overflow && self.slots.iter().any(Option::is_none) {
            self.overflow = false;
            self.scan(now, out);
        }
    }

    /// Whether a pad is in this slot.
    pub fn connected(&self, slot: usize) -> bool {
        self.slots.get(slot).is_some_and(Option::is_some)
    }

    /// Whether the pad in this slot can rumble: its driver supports it and
    /// its node could be opened for writing.
    pub fn can_rumble(&self, slot: usize) -> bool {
        self.slots
            .get(slot)
            .and_then(Option::as_ref)
            .is_some_and(|d| d.rumble.is_some())
    }

    /// Runs the pad's heavy (`strong`) and light (`weak`) motors, each 0 to
    /// 1, for `seconds`. A new call replaces the last; zero strength or
    /// time stops them. Does nothing on a pad that cannot rumble.
    pub fn rumble(&mut self, slot: usize, strong: f32, weak: f32, seconds: f32) {
        if let Some(d) = self.slots.get_mut(slot).and_then(Option::as_mut) {
            if let Err(e) = d.rumble(strong, weak, seconds) {
                crate::log_d!("Input", "{}: rumble: {e}", d.path.display());
            }
        }
    }

    fn scan(&mut self, now: Instant, out: &mut Vec<PadEvent>) {
        let Ok(dir) = std::fs::read_dir(DIR) else {
            return;
        };
        let mut seen = HashSet::new();
        for entry in dir.flatten() {
            if !is_event_node(entry.file_name().as_bytes()) {
                continue;
            }
            let path = entry.path();
            seen.insert(path.clone());
            if !self.ignored.contains(&path)
                && !self.pending.contains_key(&path)
                && !self.is_open(&path)
            {
                self.try_open(&path, now, out);
            }
        }
        // A node number freed and reused may be a different device.
        self.ignored.retain(|p| seen.contains(p));
        self.pending.retain(|p, _| seen.contains(p));
    }

    fn is_open(&self, path: &Path) -> bool {
        self.slots.iter().flatten().any(|d| d.path == path)
    }

    fn try_open(&mut self, path: &Path, now: Instant, out: &mut Vec<PadEvent>) {
        if self.is_open(path) {
            self.pending.remove(path);
            return;
        }
        match open_device(path) {
            Opened::Pad(device, name, family) => {
                self.pending.remove(path);
                let Some(slot) = free_slot(&self.slots) else {
                    self.overflow = true;
                    return;
                };
                crate::log_i!("Input", "pad {slot}: {name} ({})", family.name());
                out.push(PadEvent::Connected { slot, name, family });
                let device = self.slots[slot].insert(device);
                device.resync(slot, out);
            }
            Opened::NotPad => {
                self.pending.remove(path);
                self.ignored.insert(path.to_path_buf());
            }
            Opened::Denied => {
                let until = *self
                    .pending
                    .entry(path.to_path_buf())
                    .or_insert(now + PERMISSION_WAIT);
                if now >= until {
                    self.pending.remove(path);
                    self.ignored.insert(path.to_path_buf());
                    crate::log_d!("Input", "{}: no access", path.display());
                }
            }
            Opened::Gone => {
                self.pending.remove(path);
            }
        }
    }

    fn disconnect(&mut self, slot: usize, out: &mut Vec<PadEvent>) {
        if let Some(mut d) = self.slots[slot].take() {
            d.mapper.release_all(slot, out);
            out.push(PadEvent::Disconnected { slot });
            crate::log_i!("Input", "pad {slot}: disconnected");
        }
    }

    /// Acts on inotify's news of nodes added, changed and removed.
    fn watch_events(&mut self, now: Instant, out: &mut Vec<PadEvent>) {
        let Some(fd) = self.inotify.as_ref().map(AsRawFd::as_raw_fd) else {
            return;
        };
        // u64s keep the buffer aligned for the event headers.
        let mut buf = [0u64; 512];
        loop {
            // SAFETY: `buf` is writable for its full size.
            let n = unsafe { libc::read(fd, buf.as_mut_ptr().cast(), size_of::<[u64; 512]>()) };
            if n <= 0 {
                let e = io::Error::last_os_error();
                if n < 0 && e.raw_os_error() == Some(libc::EINTR) {
                    continue;
                }
                if n < 0 && e.raw_os_error() != Some(libc::EAGAIN) {
                    crate::log_w!("Input", "inotify: {e}; rescanning instead");
                    self.inotify = None;
                }
                return;
            }
            // SAFETY: the kernel wrote `n` bytes into `buf`.
            let bytes =
                unsafe { std::slice::from_raw_parts(buf.as_ptr().cast::<u8>(), n as usize) };
            let mut at = 0;
            let header = size_of::<libc::inotify_event>();
            while at + header <= bytes.len() {
                // SAFETY: a full header lies at `at`.
                let ev: libc::inotify_event =
                    unsafe { std::ptr::read_unaligned(bytes[at..].as_ptr().cast()) };
                let name = &bytes[at + header..(at + header + ev.len as usize).min(bytes.len())];
                let name = &name[..name.iter().position(|&b| b == 0).unwrap_or(name.len())];
                at += header + ev.len as usize;
                if ev.mask & libc::IN_Q_OVERFLOW != 0 {
                    self.scan(now, out);
                    continue;
                }
                if !is_event_node(name) {
                    continue;
                }
                let path = Path::new(DIR).join(std::ffi::OsStr::from_bytes(name));
                if ev.mask & libc::IN_DELETE != 0 {
                    self.ignored.remove(&path);
                    self.pending.remove(&path);
                    if let Some(slot) = self
                        .slots
                        .iter()
                        .position(|d| d.as_ref().is_some_and(|d| d.path == path))
                    {
                        // Read what is left first, then let go of the rest.
                        if let Some(d) = self.slots[slot].as_mut() {
                            d.read(slot, out);
                        }
                        self.disconnect(slot, out);
                    }
                } else if ev.mask & (libc::IN_CREATE | libc::IN_MOVED_TO) != 0
                    || (ev.mask & libc::IN_ATTRIB != 0 && self.pending.contains_key(&path))
                {
                    self.ignored.remove(&path);
                    self.try_open(&path, now, out);
                }
            }
        }
    }
}

/// An inotify watch on the input directory, or none where unavailable.
fn watch() -> Option<OwnedFd> {
    // SAFETY: plain syscall.
    let fd = unsafe { libc::inotify_init1(libc::IN_NONBLOCK | libc::IN_CLOEXEC) };
    if fd < 0 {
        return None;
    }
    // SAFETY: `fd` was just opened and is owned by nothing else.
    let fd = unsafe { OwnedFd::from_raw_fd(fd) };
    let dir = CString::new(DIR).ok()?;
    let mask = libc::IN_CREATE | libc::IN_DELETE | libc::IN_ATTRIB | libc::IN_MOVED_TO;
    // SAFETY: `dir` is a valid C string.
    let wd = unsafe { libc::inotify_add_watch(fd.as_raw_fd(), dir.as_ptr(), mask) };
    (wd >= 0).then_some(fd)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn xpad() -> Mapper {
        let keys = [
            BTN_SOUTH, BTN_EAST, BTN_133, BTN_134, BTN_TL, BTN_TR, BTN_SELECT, BTN_START, BTN_MODE,
            BTN_THUMBL, BTN_THUMBR,
        ];
        let s = |c| (c, -32768, 32767);
        let abs = [
            s(ABS_X),
            s(ABS_Y),
            s(ABS_RX),
            s(ABS_RY),
            (ABS_Z, 0, 1023),
            (ABS_RZ, 0, 1023),
            (ABS_HAT0X, -1, 1),
            (ABS_HAT0Y, -1, 1),
        ];
        Mapper::new(0x045e, 0x028e, &keys, &abs)
    }

    fn one(m: &mut Mapper, ty: u16, code: u16, value: i32) -> Vec<PadEvent> {
        let mut out = Vec::new();
        m.event(0, ty, code, value, &mut out);
        out
    }

    fn btn(button: Button, down: bool) -> PadEvent {
        PadEvent::Button {
            slot: 0,
            button,
            down,
        }
    }

    fn axis(axis: Axis, value: f32) -> PadEvent {
        PadEvent::Axis {
            slot: 0,
            axis,
            value,
        }
    }

    #[test]
    fn letters_layout_puts_x_west_and_y_north() {
        let mut m = xpad();
        assert_eq!(
            one(&mut m, EV_KEY, BTN_SOUTH, 1),
            [btn(Button::South, true)]
        );
        assert_eq!(one(&mut m, EV_KEY, BTN_133, 1), [btn(Button::West, true)]);
        assert_eq!(one(&mut m, EV_KEY, BTN_134, 1), [btn(Button::North, true)]);
        assert_eq!(one(&mut m, EV_KEY, BTN_MODE, 1), [btn(Button::Guide, true)]);
        assert_eq!(
            one(&mut m, EV_KEY, BTN_SELECT, 1),
            [btn(Button::Back, true)]
        );
    }

    #[test]
    fn sony_and_nintendo_drivers_are_positional() {
        for vendor in [VENDOR_SONY, VENDOR_NINTENDO] {
            let mut m = Mapper::new(
                vendor,
                0x1234,
                &[BTN_SOUTH, BTN_EAST, BTN_133, BTN_134],
                &[],
            );
            assert_eq!(one(&mut m, EV_KEY, BTN_133, 1), [btn(Button::North, true)]);
            assert_eq!(one(&mut m, EV_KEY, BTN_134, 1), [btn(Button::West, true)]);
            assert_eq!(one(&mut m, EV_KEY, BTN_134, 0), [btn(Button::West, false)]);
        }
    }

    #[test]
    fn repeats_and_unchanged_states_say_nothing() {
        let mut m = xpad();
        assert_eq!(one(&mut m, EV_KEY, BTN_SOUTH, 1).len(), 1);
        assert_eq!(one(&mut m, EV_KEY, BTN_SOUTH, 2), []);
        assert_eq!(one(&mut m, EV_KEY, BTN_SOUTH, 1), []);
        assert_eq!(one(&mut m, EV_KEY, 0x2ff, 1), []);
    }

    #[test]
    fn sticks_centre_exactly_and_reach_both_ends() {
        for (min, max) in [
            (-32768, 32767),
            (-32767, 32767),
            (0, 255),
            (0, 1023),
            (-128, 127),
        ] {
            let centre = min + (max - min + 1) / 2;
            assert_eq!(stick(centre, min, max), 0.0, "{min}..{max}");
            assert_eq!(stick(min, min, max), -1.0);
            assert_eq!(stick(max, min, max), 1.0);
        }
        // Overshoot is held to the range; a range of nothing reads 0.
        assert_eq!(stick(40000, -32768, 32767), 1.0);
        assert_eq!(stick(5, 3, 3), 0.0);
        // Small offsets stay small: there is no dead zone.
        assert!(stick(129, 0, 255) > 0.0);
    }

    #[test]
    fn y_is_down_positive_as_the_kernel_reports() {
        let mut m = xpad();
        assert_eq!(one(&mut m, EV_ABS, ABS_Y, 32767), [axis(Axis::LeftY, 1.0)]);
        assert_eq!(
            one(&mut m, EV_ABS, ABS_RX, -32768),
            [axis(Axis::RightX, -1.0)]
        );
    }

    #[test]
    fn triggers_run_zero_to_one_and_press_past_a_threshold() {
        let mut m = xpad();
        assert_eq!(trigger(0, 0, 1023), 0.0);
        assert_eq!(trigger(1023, 0, 1023), 1.0);
        assert_eq!(trigger(2000, 0, 1023), 1.0);
        let half = |v: i32| v as f32 / 1023.0;
        assert_eq!(
            one(&mut m, EV_ABS, ABS_Z, 400),
            [axis(Axis::LeftTrigger, half(400))]
        );
        assert_eq!(
            one(&mut m, EV_ABS, ABS_Z, 600),
            [
                axis(Axis::LeftTrigger, half(600)),
                btn(Button::LeftTrigger, true)
            ]
        );
        // Between the marks it stays held.
        assert_eq!(
            one(&mut m, EV_ABS, ABS_Z, 450),
            [axis(Axis::LeftTrigger, half(450))]
        );
        assert_eq!(
            one(&mut m, EV_ABS, ABS_Z, 100),
            [
                axis(Axis::LeftTrigger, half(100)),
                btn(Button::LeftTrigger, false)
            ]
        );
    }

    #[test]
    fn analog_triggers_ignore_their_button_codes() {
        let mut m = Mapper::new(
            0x2dc8,
            0,
            &[BTN_SOUTH, BTN_TL2, BTN_TR2],
            &[
                (ABS_X, 0, 255),
                (ABS_Y, 0, 255),
                (ABS_Z, 0, 255),
                (ABS_RZ, 0, 255),
                (ABS_BRAKE, 0, 255),
                (ABS_GAS, 0, 255),
            ],
        );
        // Without RX/RY, Z and RZ are the right stick and BRAKE/GAS the triggers.
        assert_eq!(one(&mut m, EV_ABS, ABS_Z, 255), [axis(Axis::RightX, 1.0)]);
        assert_eq!(
            one(&mut m, EV_ABS, ABS_GAS, 255),
            [
                axis(Axis::RightTrigger, 1.0),
                btn(Button::RightTrigger, true)
            ]
        );
        assert_eq!(one(&mut m, EV_KEY, BTN_TL2, 1), []);
    }

    #[test]
    fn button_only_triggers_still_work() {
        let mut m = Mapper::new(
            0x2dc8,
            0,
            &[BTN_SOUTH, BTN_TL2, BTN_TR2],
            &[(ABS_X, 0, 255), (ABS_Y, 0, 255)],
        );
        assert_eq!(
            one(&mut m, EV_KEY, BTN_TR2, 1),
            [
                axis(Axis::RightTrigger, 1.0),
                btn(Button::RightTrigger, true)
            ]
        );
        assert_eq!(
            one(&mut m, EV_KEY, BTN_TR2, 0),
            [
                axis(Axis::RightTrigger, 0.0),
                btn(Button::RightTrigger, false)
            ]
        );
    }

    #[test]
    fn a_hat_is_the_dpad() {
        let mut m = xpad();
        assert_eq!(
            one(&mut m, EV_ABS, ABS_HAT0X, -1),
            [btn(Button::DpadLeft, true)]
        );
        assert_eq!(
            one(&mut m, EV_ABS, ABS_HAT0Y, 1),
            [btn(Button::DpadDown, true)]
        );
        // Straight across: left comes up before right goes down.
        assert_eq!(
            one(&mut m, EV_ABS, ABS_HAT0X, 1),
            [btn(Button::DpadLeft, false), btn(Button::DpadRight, true)]
        );
        assert_eq!(
            one(&mut m, EV_ABS, ABS_HAT0Y, -1),
            [btn(Button::DpadDown, false), btn(Button::DpadUp, true)]
        );
        assert_eq!(
            one(&mut m, EV_ABS, ABS_HAT0Y, 0),
            [btn(Button::DpadUp, false)]
        );
    }

    #[test]
    fn dpad_buttons_and_receiver_dpads() {
        let mut m = Mapper::new(
            0x045e,
            0,
            &[
                BTN_SOUTH,
                BTN_DPAD_UP,
                BTN_DPAD_UP + 1,
                BTN_DPAD_UP + 2,
                BTN_DPAD_UP + 3,
            ],
            &[],
        );
        assert_eq!(
            one(&mut m, EV_KEY, BTN_DPAD_UP + 2, 1),
            [btn(Button::DpadLeft, true)]
        );
        let happy: Vec<u16> = (BTN_TRIGGER_HAPPY1..BTN_TRIGGER_HAPPY1 + 4).collect();
        let mut m = Mapper::new(
            0x045e,
            0x0719,
            &[&[BTN_SOUTH][..], &happy].concat(),
            &[(ABS_X, -32768, 32767)],
        );
        assert_eq!(
            one(&mut m, EV_KEY, BTN_TRIGGER_HAPPY1 + 2, 1),
            [btn(Button::DpadUp, true)]
        );
        // With a hat those codes are the pad's own extra buttons.
        let mut m = Mapper::new(
            0x2dc8,
            0,
            &[&[BTN_SOUTH][..], &happy].concat(),
            &[(ABS_HAT0X, -1, 1), (ABS_HAT0Y, -1, 1)],
        );
        assert_eq!(one(&mut m, EV_KEY, BTN_TRIGGER_HAPPY1, 1), []);
    }

    #[test]
    fn the_n64_pads_c_buttons_are_the_right_stick() {
        let keys = [
            BTN_SOUTH, BTN_EAST, BTN_C, BTN_133, BTN_134, BTN_TL2, BTN_TR2, BTN_SELECT, BTN_START,
        ];
        let mut m = Mapper::new(
            VENDOR_NINTENDO,
            PRODUCT_N64,
            &keys,
            &[(ABS_X, -32767, 32767), (ABS_Y, -32767, 32767)],
        );
        assert_eq!(
            one(&mut m, EV_KEY, BTN_SELECT, 1),
            [axis(Axis::RightY, -1.0)]
        );
        assert_eq!(
            one(&mut m, EV_KEY, BTN_SELECT, 0),
            [axis(Axis::RightY, 0.0)]
        );
        assert_eq!(one(&mut m, EV_KEY, BTN_134, 1), [axis(Axis::RightX, -1.0)]);
        // Opposite ones cancel; letting one go leaves the other.
        assert_eq!(one(&mut m, EV_KEY, BTN_C, 1), [axis(Axis::RightX, 0.0)]);
        assert_eq!(one(&mut m, EV_KEY, BTN_134, 0), [axis(Axis::RightX, 1.0)]);
        // Z and ZR are the triggers.
        assert_eq!(
            one(&mut m, EV_KEY, BTN_TL2, 1),
            [axis(Axis::LeftTrigger, 1.0), btn(Button::LeftTrigger, true)]
        );
        // On another Nintendo pad the same codes are buttons.
        let mut pro = Mapper::new(VENDOR_NINTENDO, 0x2009, &keys, &[]);
        assert_eq!(
            one(&mut pro, EV_KEY, BTN_133, 1),
            [btn(Button::North, true)]
        );
        assert_eq!(
            one(&mut pro, EV_KEY, BTN_SELECT, 1),
            [btn(Button::Back, true)]
        );
    }

    #[test]
    fn release_all_lets_go_of_everything() {
        let mut m = xpad();
        one(&mut m, EV_KEY, BTN_SOUTH, 1);
        one(&mut m, EV_ABS, ABS_HAT0X, 1);
        one(&mut m, EV_ABS, ABS_RZ, 1023);
        let mut out = Vec::new();
        m.release_all(0, &mut out);
        assert_eq!(
            out,
            [
                axis(Axis::RightTrigger, 0.0),
                btn(Button::RightTrigger, false),
                btn(Button::South, false),
                btn(Button::DpadRight, false)
            ]
        );
        assert_eq!(m.held, 0);
        out.clear();
        m.release_all(0, &mut out);
        assert_eq!(out, []);
    }

    #[test]
    fn only_gamepads_are_taken() {
        let set = |bits: &mut [u8], n: u16| bits[n as usize / 8] |= 1 << (n % 8);
        let mut keys = [0u8; bit_bytes(KEY_MAX)];
        let mut abs = [0u8; bit_bytes(ABS_MAX)];
        let mut props = [0u8; 4];
        set(&mut keys, BTN_SOUTH);
        assert!(!is_gamepad(&keys, &abs, &props));
        set(&mut abs, ABS_X);
        assert!(is_gamepad(&keys, &abs, &props));
        for p in [
            INPUT_PROP_ACCELEROMETER,
            INPUT_PROP_POINTER,
            INPUT_PROP_BUTTONPAD,
        ] {
            let mut props = props;
            set(&mut props, p);
            assert!(!is_gamepad(&keys, &abs, &props));
        }
        props[0] = 0;
        let keyboard = [0u8; bit_bytes(KEY_MAX)];
        assert!(!is_gamepad(&keyboard, &abs, &props));
    }

    #[test]
    fn slots_go_lowest_first_and_are_reused() {
        let mut slots: [Option<u8>; MAX_PADS] = Default::default();
        for i in 0..MAX_PADS {
            let s = free_slot(&slots).unwrap();
            assert_eq!(s, i);
            slots[s] = Some(i as u8);
        }
        assert_eq!(free_slot(&slots), None);
        // Pad 1 leaves; the others keep theirs and the next pad takes 1.
        slots[1] = None;
        assert_eq!(free_slot(&slots), Some(1));
        slots[2] = None;
        assert_eq!(free_slot(&slots), Some(1));
        assert_eq!(slots[3], Some(3));
    }

    #[test]
    fn event_node_names() {
        assert!(is_event_node(b"event12"));
        assert!(!is_event_node(b"event"));
        assert!(!is_event_node(b"mouse0"));
        assert!(!is_event_node(b"by-id"));
    }

    #[test]
    fn ioctl_numbers_match_the_kernel() {
        assert_eq!(EVIOCGID, 0x8008_4502);
        assert_eq!(eviocgbit(EV_KEY, 96), 0x8060_4521);
        assert_eq!(eviocgabs(ABS_X), 0x8018_4540);
        #[cfg(target_pointer_width = "64")]
        assert_eq!(EVIOCSFF, 0x4030_4580);
    }
}
