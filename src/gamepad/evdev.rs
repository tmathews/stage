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
//! | Extra buttons | Named per driver: capture, share, back paddles, L4 and R4 |
//! | Motion | A second event device beside the pad's, in units its axes give |
//! | Touchpad | Another event device beside it, as fingers in multi-touch slots |
//!
//! Pads on the generic HID driver report numbered buttons in their maker's
//! order, so those take a mapping from [`crate::input::mapping`] when one
//! fits. A mapping the app added applies to any pad; Stage's own only to
//! generic ones, since a dedicated driver already names its buttons.

use std::collections::{HashMap, HashSet};
use std::ffi::CString;
use std::io;
use std::mem::{size_of, zeroed};
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd, RawFd};
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use crate::input::mapping::{self, Guid, Half, Input, Mapping, Output};
use crate::input::{Axis, Button, Family, PadEvent, MAX_PADS, MAX_TOUCHES};

const DIR: &str = "/dev/input";

const EV_SYN: u16 = 0x00;
const EV_KEY: u16 = 0x01;
const EV_ABS: u16 = 0x03;
const EV_FF: u16 = 0x15;
const SYN_REPORT: u16 = 0;
const SYN_DROPPED: u16 = 3;

/// Where SDL starts numbering a device's buttons.
const BTN_JOYSTICK: u16 = 0x120;
/// Also `BTN_GAMEPAD`: every gamepad driver reports it.
const BTN_SOUTH: u16 = 0x130;
const BTN_EAST: u16 = 0x131;
const BTN_C: u16 = 0x132;
/// Named both `BTN_NORTH` and `BTN_X`; drivers split on which they meant.
const BTN_133: u16 = 0x133;
/// Named both `BTN_WEST` and `BTN_Y`.
const BTN_134: u16 = 0x134;
const BTN_Z: u16 = 0x135;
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
/// Back paddles, as the Steam Deck's and Elite pads' drivers send them.
const BTN_GRIPL: u16 = 0x224;
const BTN_GRIPR: u16 = 0x225;
const BTN_GRIPL2: u16 = 0x226;
const BTN_GRIPR2: u16 = 0x227;
const BTN_TRIGGER_HAPPY1: u16 = 0x2c0;
const BTN_TRIGGER_HAPPY2: u16 = 0x2c1;
/// The share button on an Xbox Series pad.
const KEY_RECORD: u16 = 0xa7;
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
const ABS_HAT3Y: u16 = 0x17;
const ABS_MT_SLOT: u16 = 0x2f;
const ABS_MT_POSITION_X: u16 = 0x35;
const ABS_MT_POSITION_Y: u16 = 0x36;
const ABS_MT_TRACKING_ID: u16 = 0x39;
const ABS_MAX: u16 = 0x3f;

const FF_RUMBLE: u16 = 0x50;
const FF_MAX: u16 = 0x7f;

const INPUT_PROP_POINTER: u16 = 0x00;
const INPUT_PROP_BUTTONPAD: u16 = 0x02;
const INPUT_PROP_ACCELEROMETER: u16 = 0x06;

const VENDOR_SONY: u16 = 0x054c;
const VENDOR_NINTENDO: u16 = 0x057e;
const PRODUCT_N64: u16 = 0x2019;
const VENDOR_8BITDO: u16 = 0x2dc8;
/// The 8BitDo Ultimate 2 over Bluetooth in its own mode, on the generic
/// driver: its paddles and the buttons beside its shoulders come under
/// codes that say nothing.
const PRODUCT_8BITDO_BT: u16 = 0x6012;
/// The 8BitDo 64 in its own mode: one further centre button.
const PRODUCT_8BITDO_64: u16 = 0x3019;
/// Standard gravity, in m/s².
const G: f32 = 9.80665;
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

/// An absolute axis as the device describes it.
#[derive(Clone, Copy, Debug, PartialEq)]
struct Range {
    code: u16,
    min: i32,
    max: i32,
    /// No fuzz, flat or resolution: what SDL takes for a digital hat.
    plain: bool,
}

/// A mapping's binds, by the device's own codes.
#[derive(Clone, Debug, Default)]
struct Table {
    keys: Vec<(u16, Output)>,
    /// Code, range, which half, inverted.
    axes: Vec<(u16, i32, i32, Half, bool, Output)>,
    /// Hat number (0 is `ABS_HAT0X` and `ABS_HAT0Y`), direction mask.
    hats: Vec<(u8, u8, Output)>,
    /// The hats' codes and ranges.
    hat_ranges: Vec<(u16, i32, i32)>,
}

/// An input's reading, for driving an output.
#[derive(Clone, Copy, Debug)]
enum Value {
    /// 0 to 1: a button, a hat direction or half an axis.
    Unit(f32),
    /// -1 to 1: a whole axis.
    Signed(f32),
}

/// Turns one device's evdev events into [`PadEvent`]s. It keeps the pad's
/// logical state and emits only changes, so a resync can replay the full
/// device state through it without repeating events.
#[derive(Debug)]
struct Mapper {
    layout: Layout,
    vendor: u16,
    product: u16,
    n64: bool,
    /// From a mapping, in place of the rules below.
    table: Option<Table>,
    hats: [(i32, i32); 4],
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
            vendor,
            product,
            table: None,
            hats: [(0, 0); 4],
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

    /// A mapper that follows a mapping. `keys` are every key code the
    /// device has, and `abs` every axis, each in code order: SDL numbers
    /// buttons, axes and hats from these.
    fn mapped(vendor: u16, product: u16, mapping: &Mapping, keys: &[u16], abs: &[Range]) -> Mapper {
        let mut m = Mapper::new(vendor, product, &[], &[]);
        // Buttons count from BTN_JOYSTICK, then the codes below it.
        let buttons: Vec<u16> = keys
            .iter()
            .filter(|&&c| c >= BTN_JOYSTICK)
            .chain(keys.iter().filter(|&&c| c < BTN_JOYSTICK))
            .copied()
            .collect();
        let find = |code: u16| abs.iter().find(|r| r.code == code);
        let mut hats = Vec::new();
        let mut table = Table::default();
        for h in 0..4u8 {
            let x = ABS_HAT0X + 2 * h as u16;
            let pair: Vec<&Range> = [find(x), find(x + 1)].into_iter().flatten().collect();
            let digital = !pair.is_empty()
                && (pair.iter().all(|r| r.min == -1 && r.max == 1) || pair.iter().all(|r| r.plain));
            if digital {
                hats.push(h);
                table
                    .hat_ranges
                    .extend(pair.iter().map(|r| (r.code, r.min, r.max)));
            }
        }
        let is_hat = |code: u16| {
            (ABS_HAT0X..=ABS_HAT3Y).contains(&code)
                && hats.contains(&((code - ABS_HAT0X) as u8 / 2))
        };
        let axes: Vec<&Range> = abs
            .iter()
            .filter(|r| r.code < ABS_MAX && !is_hat(r.code))
            .collect();
        for &(input, output) in &mapping.binds {
            match input {
                Input::Button(i) => {
                    if let Some(&code) = buttons.get(i as usize) {
                        table.keys.push((code, output));
                    }
                }
                Input::Axis {
                    index,
                    half,
                    invert,
                } => {
                    if let Some(r) = axes.get(index as usize) {
                        table
                            .axes
                            .push((r.code, r.min, r.max, half, invert, output));
                    }
                }
                Input::Hat { index, mask } => {
                    if let Some(&h) = hats.get(index as usize) {
                        table.hats.push((h, mask, output));
                    }
                }
            }
        }
        m.table = Some(table);
        m
    }

    fn is(&self, vendor: u16, product: u16) -> bool {
        (self.vendor, self.product) == (vendor, product)
    }

    /// The button a key code is on this pad.
    fn button(&self, code: u16) -> Option<Button> {
        use Button::*;
        let ultimate = self.is(VENDOR_8BITDO, PRODUCT_8BITDO_BT);
        Some(match code {
            // The 8BitDo's paddles (PR, PL), then the buttons beside its
            // shoulders (L4, R4), in its report's order as SDL reads it.
            BTN_C if ultimate => Paddle1,
            BTN_Z if ultimate => Paddle2,
            BTN_TRIGGER_HAPPY1 if ultimate => LeftExtra,
            BTN_TRIGGER_HAPPY2 if ultimate => RightExtra,
            BTN_TRIGGER_HAPPY2 if self.is(VENDOR_8BITDO, PRODUCT_8BITDO_64) => Misc,
            // Nintendo's driver sends the capture button as BTN_Z.
            BTN_Z if self.vendor == VENDOR_NINTENDO => Misc,
            KEY_RECORD => Misc,
            BTN_GRIPR => Paddle1,
            BTN_GRIPL => Paddle2,
            BTN_GRIPR2 => Paddle3,
            BTN_GRIPL2 => Paddle4,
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
        if let Some(table) = self.table.take() {
            self.mapped_event(&table, slot, ty, code, value, out);
            self.table = Some(table);
            return;
        }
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

    /// One evdev event through a mapping's binds.
    fn mapped_event(
        &mut self,
        t: &Table,
        slot: usize,
        ty: u16,
        code: u16,
        value: i32,
        out: &mut Vec<PadEvent>,
    ) {
        match ty {
            EV_KEY if value != 2 => {
                for &(_, o) in t.keys.iter().filter(|k| k.0 == code) {
                    self.drive(slot, o, Value::Unit((value != 0) as u8 as f32), out);
                }
            }
            EV_ABS => {
                if let Some(&(_, min, max)) = t.hat_ranges.iter().find(|h| h.0 == code) {
                    let h = ((code - ABS_HAT0X) / 2) as usize;
                    let dir = (2 * value as i64 - (min as i64 + max as i64)).signum() as i32;
                    if (code - ABS_HAT0X).is_multiple_of(2) {
                        self.hats[h].0 = dir;
                    } else {
                        self.hats[h].1 = dir;
                    }
                    let (x, y) = self.hats[h];
                    let held = (y < 0) as u8
                        | ((x > 0) as u8) << 1
                        | ((y > 0) as u8) << 2
                        | ((x < 0) as u8) << 3;
                    // Releases first, so a roll never reads as opposites held.
                    for want in [false, true] {
                        for &(_, mask, o) in t.hats.iter().filter(|b| b.0 as usize == h) {
                            let on = mask != 0 && held & mask == mask;
                            if on == want {
                                self.drive(slot, o, Value::Unit(on as u8 as f32), out);
                            }
                        }
                    }
                    return;
                }
                for &(_, min, max, half, invert, o) in t.axes.iter().filter(|a| a.0 == code) {
                    let v = stick(value, min, max) * if invert { -1.0 } else { 1.0 };
                    let v = match half {
                        Half::Full => Value::Signed(v),
                        Half::Positive => Value::Unit(v.max(0.0)),
                        Half::Negative => Value::Unit((-v).max(0.0)),
                    };
                    self.drive(slot, o, v, out);
                }
            }
            _ => {}
        }
    }

    /// Sets a mapping's output from one of its inputs.
    fn drive(&mut self, slot: usize, o: Output, v: Value, out: &mut Vec<PadEvent>) {
        let unit = match v {
            Value::Unit(u) => u,
            Value::Signed(s) => (s + 1.0) / 2.0,
        };
        match o {
            Output::Button(b) => self.set_button(slot, b, unit > 0.5, out),
            Output::Axis { axis, .. } if is_trigger(axis) => self.set_axis(slot, axis, unit, out),
            Output::Axis { axis, half } => {
                let v = match (half, v) {
                    (Half::Full, Value::Signed(s)) => s,
                    (Half::Negative, _) => -unit,
                    _ => unit,
                };
                self.set_axis(slot, axis, v, out);
            }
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
        self.hats = [(0, 0); 4];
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
    /// The pad's motion sensors, when its driver gives them.
    motion: Option<Motion>,
    /// The pad's touchpad, likewise.
    touchpad: Option<Touchpad>,
    name: String,
    family: Family,
}

/// A pad's motion node: the accelerometer on `ABS_X` to `Z` and the
/// gyroscope on `ABS_RX` to `RZ`, each axis's resolution saying how many
/// counts make a g, or a degree a second. Opened only while the app wants
/// motion.
struct Motion {
    path: PathBuf,
    fd: Option<OwnedFd>,
    /// Counts per unit, the six axes in code order.
    res: [f32; 6],
    /// Nintendo's driver keeps the pad's own axes, which are (-y, z, -x) of
    /// ours; Sony's already gives x right, y up, z to the player.
    turned: bool,
    raw: [i32; 6],
    /// When the last report was, in seconds on the kernel's clock.
    last: Option<f64>,
}

impl Motion {
    fn open(&mut self) -> io::Result<()> {
        if self.fd.is_some() {
            return Ok(());
        }
        let fd = open_node(&self.path, libc::O_RDONLY)?;
        for code in 0..6u16 {
            // SAFETY: plain C struct, valid when zeroed.
            let mut info: libc::input_absinfo = unsafe { zeroed() };
            ioctl(fd.as_raw_fd(), eviocgabs(code), &mut info)?;
            self.res[code as usize] = info.resolution.max(1) as f32;
            self.raw[code as usize] = info.value;
        }
        self.fd = Some(fd);
        self.last = None;
        Ok(())
    }

    /// Reads every report queued, as readings in m/s² and radians a second
    /// on our axes. False when the node is gone.
    fn read(&mut self, slot: usize, out: &mut Vec<PadEvent>) -> bool {
        let Some(fd) = self.fd.as_ref().map(AsRawFd::as_raw_fd) else {
            return true;
        };
        // SAFETY: plain C struct, valid when zeroed.
        let mut buf: [libc::input_event; 64] = unsafe { zeroed() };
        loop {
            // SAFETY: `buf` is writable for its full size.
            let n = unsafe {
                libc::read(
                    fd,
                    buf.as_mut_ptr().cast(),
                    size_of::<[libc::input_event; 64]>(),
                )
            };
            if n < 0 {
                let e = io::Error::last_os_error();
                match e.raw_os_error() {
                    Some(libc::EAGAIN) => return true,
                    Some(libc::EINTR) => continue,
                    _ => {
                        self.fd = None;
                        return false;
                    }
                }
            }
            let count = n as usize / size_of::<libc::input_event>();
            for ev in &buf[..count] {
                if ev.type_ == EV_ABS && ev.code < 6 {
                    self.raw[ev.code as usize] = ev.value;
                } else if ev.type_ == EV_SYN && ev.code == SYN_REPORT {
                    let t = ev.time.tv_sec as f64 + ev.time.tv_usec as f64 / 1e6;
                    self.report(slot, t, out);
                }
            }
            if count < buf.len() {
                return true;
            }
        }
    }

    fn report(&mut self, slot: usize, t: f64, out: &mut Vec<PadEvent>) {
        // The first reading covers no time; a gap (the sensors were off)
        // isn't counted as turning.
        let seconds = self.last.map_or(0.0, |l| (t - l).clamp(0.0, 0.1)) as f32;
        self.last = Some(t);
        let unit = |i: usize, per: f32| self.raw[i] as f32 / self.res[i] * per;
        let accel = [unit(0, G), unit(1, G), unit(2, G)];
        let rad = std::f32::consts::PI / 180.0;
        let gyro = [unit(3, rad), unit(4, rad), unit(5, rad)];
        let turn = |v: [f32; 3]| {
            if self.turned {
                [-v[1], v[2], -v[0]]
            } else {
                v
            }
        };
        out.push(PadEvent::Accel {
            slot,
            value: turn(accel),
        });
        out.push(PadEvent::Gyro {
            slot,
            value: turn(gyro),
            seconds,
        });
    }
}

/// Which fingers are on a touchpad, from the kernel's multi-touch reports:
/// a report names a finger's slot, then what changed for it, and a
/// tracking id of -1 lifts it.
#[derive(Default)]
struct Fingers {
    /// The slot the next values are for.
    slot: usize,
    down: [bool; MAX_TOUCHES],
    at: [[i32; 2]; MAX_TOUCHES],
    changed: [bool; MAX_TOUCHES],
}

impl Fingers {
    fn event(&mut self, code: u16, value: i32) {
        if code == ABS_MT_SLOT {
            self.slot = value.max(0) as usize;
            return;
        }
        let s = self.slot;
        if s >= MAX_TOUCHES {
            return;
        }
        match code {
            ABS_MT_TRACKING_ID => self.down[s] = value >= 0,
            ABS_MT_POSITION_X => self.at[s][0] = value,
            ABS_MT_POSITION_Y => self.at[s][1] = value,
            _ => return,
        }
        self.changed[s] = true;
    }

    /// Ends a report: each finger that changed, as a place from 0 to 1
    /// across a touchpad `max` counts wide and high.
    fn report(&mut self, slot: usize, max: [f32; 2], out: &mut Vec<PadEvent>) {
        for contact in 0..MAX_TOUCHES {
            if !std::mem::take(&mut self.changed[contact]) {
                continue;
            }
            let at = self.down[contact].then(|| {
                let unit = |i: usize| (self.at[contact][i] as f32 / max[i]).clamp(0.0, 1.0);
                [unit(0), unit(1)]
            });
            out.push(PadEvent::Touch { slot, contact, at });
        }
    }
}

/// A pad's touchpad node, which its driver gives beside the pad's own. The
/// desktop reads the same node as a mouse; reading it here too takes
/// nothing from it.
struct Touchpad {
    fd: OwnedFd,
    /// The largest x and y it reports.
    max: [f32; 2],
    fingers: Fingers,
}

impl Touchpad {
    fn open(path: &Path) -> io::Result<Touchpad> {
        let fd = open_node(path, libc::O_RDONLY)?;
        let mut max = [1.0; 2];
        for (i, code) in [ABS_MT_POSITION_X, ABS_MT_POSITION_Y]
            .into_iter()
            .enumerate()
        {
            // SAFETY: plain C struct, valid when zeroed.
            let mut info: libc::input_absinfo = unsafe { zeroed() };
            ioctl(fd.as_raw_fd(), eviocgabs(code), &mut info)?;
            max[i] = info.maximum.max(1) as f32;
        }
        Ok(Touchpad {
            fd,
            max,
            fingers: Fingers::default(),
        })
    }

    /// Reads every report queued. False when the node is gone.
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
                match io::Error::last_os_error().raw_os_error() {
                    Some(libc::EAGAIN) => return true,
                    Some(libc::EINTR) => continue,
                    _ => return false,
                }
            }
            let count = n as usize / size_of::<libc::input_event>();
            for ev in &buf[..count] {
                if ev.type_ == EV_ABS {
                    self.fingers.event(ev.code, ev.value);
                } else if ev.type_ == EV_SYN && ev.code == SYN_REPORT {
                    self.fingers.report(slot, self.max, out);
                }
            }
            if count < buf.len() {
                return true;
            }
        }
    }
}

/// The motion node beside a pad's event node (`event7`): an input device
/// of the same HID device with the accelerometer property.
fn motion_node(node: &std::ffi::OsStr) -> Option<PathBuf> {
    sibling_node(node, INPUT_PROP_ACCELEROMETER)
}

/// The touchpad node beside a pad's event node: the same, with the property
/// of a pad that clicks.
fn touchpad_node(node: &std::ffi::OsStr) -> Option<PathBuf> {
    sibling_node(node, INPUT_PROP_BUTTONPAD)
}

/// An input device of the same HID device as a pad's event node, with a
/// property set.
fn sibling_node(node: &std::ffi::OsStr, prop: u16) -> Option<PathBuf> {
    let hid = Path::new("/sys/class/input")
        .join(node)
        .join("device/device");
    let children = |dir: PathBuf| {
        std::fs::read_dir(dir)
            .into_iter()
            .flatten()
            .flatten()
            .map(|e| e.path())
    };
    children(hid.join("input"))
        .find(|input| {
            let props = std::fs::read_to_string(input.join("properties")).unwrap_or_default();
            u64::from_str_radix(props.trim(), 16).is_ok_and(|p| p & (1 << prop) != 0)
        })
        .and_then(|input| {
            children(input).find_map(|p| {
                let name = p.file_name()?;
                is_event_node(name.as_bytes()).then(|| Path::new(DIR).join(name))
            })
        })
}

/// The ids of a pad known by its name, for a Bluetooth Low Energy pad whose
/// ids BlueZ couldn't read: it then reaches the kernel as 0000:0000.
fn known_by_name(name: &str) -> Option<(u16, u16)> {
    match name {
        "8BitDo Ultimate 2 Wireless" => Some((VENDOR_8BITDO, PRODUCT_8BITDO_BT)),
        _ => None,
    }
}

/// The kernel driver that has a pad (`xpad`, `hid-generic`), if sysfs says.
fn driver(node: &std::ffi::OsStr) -> Option<String> {
    let link = Path::new("/sys/class/input")
        .join(node)
        .join("device/device/driver");
    let target = std::fs::read_link(link).ok()?;
    Some(target.file_name()?.to_string_lossy().into_owned())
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

    // Every code, below the gamepad range too: SDL numbers buttons from
    // all of them, and some pads send keys (share is KEY_RECORD).
    let key_codes: Vec<u16> = (1..KEY_MAX).filter(|&c| bit(&keys, c)).collect();
    let mut abs_codes = Vec::new();
    let mut ranges = Vec::new();
    for code in (ABS_X..ABS_MAX).filter(|&c| bit(&abs, c)) {
        // SAFETY: as above.
        let mut info: libc::input_absinfo = unsafe { zeroed() };
        if ioctl(raw, eviocgabs(code), &mut info).is_ok() {
            abs_codes.push(code);
            ranges.push(Range {
                code,
                min: info.minimum,
                max: info.maximum,
                plain: info.fuzz == 0 && info.flat == 0 && info.resolution == 0,
            });
        }
    }
    let rumble = (writable
        && ioctl(raw, eviocgbit(EV_FF, ff.len()), ff.as_mut_ptr()).is_ok()
        && bit(&ff, FF_RUMBLE))
    .then_some(-1);
    let node = path.file_name().unwrap_or_default();
    let guid = Guid::new(id.bustype, id.vendor, id.product, id.version, &name);
    let (vendor, product) = match (id.vendor, id.product) {
        (0, 0) => known_by_name(&name).unwrap_or((0, 0)),
        ids => ids,
    };
    // Stage's own mappings are for pads only the generic driver has; a
    // uinput device (a virtual pad) has no driver and copies a real one.
    let generic = driver(node).is_none_or(|d| d == "hid-generic");
    let mapping = mapping::find(&guid).filter(|m| m.added || generic);
    let mut family = Family::from_usb(vendor, product);
    let mapper = match &mapping {
        Some(m) => {
            crate::log_i!("Input", "{name}: mapped as {} ({guid})", m.name);
            family = m.family.unwrap_or(family);
            Mapper::mapped(vendor, product, m, &key_codes, &ranges)
        }
        None => {
            let ranges: Vec<(u16, i32, i32)> =
                ranges.iter().map(|r| (r.code, r.min, r.max)).collect();
            Mapper::new(vendor, product, &key_codes, &ranges)
        }
    };
    // The N64 pad's A and B sit where an Xbox pad's do, so its prompts
    // read right with Xbox labels.
    if mapper.n64 {
        family = Family::Xbox;
    }
    let motion = motion_node(node).map(|path| Motion {
        path,
        fd: None,
        res: [1.0; 6],
        turned: vendor == VENDOR_NINTENDO,
        raw: [0; 6],
        last: None,
    });
    let device = Device {
        path: path.to_path_buf(),
        fd,
        mapper,
        keys: key_codes,
        abs: abs_codes,
        rumble,
        dropped: false,
        motion,
        touchpad: touchpad_node(node).and_then(|p| Touchpad::open(&p).ok()),
        name: name.clone(),
        family,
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
                continue;
            }
            if let Some(m) = self.slots[slot].as_mut().and_then(|d| d.motion.as_mut()) {
                m.read(slot, out);
            }
            if let Some(d) = self.slots[slot].as_mut() {
                // A touchpad that went away went with its pad.
                if d.touchpad.as_mut().is_some_and(|t| !t.read(slot, out)) {
                    d.touchpad = None;
                }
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

    /// Whether the pad in this slot has motion sensors.
    pub fn has_motion(&self, slot: usize) -> bool {
        self.slots
            .get(slot)
            .and_then(Option::as_ref)
            .is_some_and(|d| d.motion.is_some())
    }

    /// Starts or stops reading a pad's motion sensors. Off by default:
    /// they report hundreds of times a second.
    pub fn set_motion(&mut self, slot: usize, on: bool) {
        let Some(m) = self
            .slots
            .get_mut(slot)
            .and_then(Option::as_mut)
            .and_then(|d| d.motion.as_mut())
        else {
            return;
        };
        if !on {
            m.fd = None;
        } else if let Err(e) = m.open() {
            crate::log_w!("Input", "{}: motion: {e}", m.path.display());
        }
    }

    /// Looks again for the motion node of each pad without one, and
    /// describes the pads that now have it.
    fn find_motion(&mut self, out: &mut Vec<PadEvent>) {
        // The touchpad's node can come late the same way.
        for d in self.slots.iter_mut().flatten() {
            if d.touchpad.is_none() {
                let path = d.path.file_name().and_then(touchpad_node);
                d.touchpad = path.and_then(|p| Touchpad::open(&p).ok());
            }
        }
        for (slot, d) in self.slots.iter_mut().enumerate() {
            let Some(d) = d.as_mut().filter(|d| d.motion.is_none()) else {
                continue;
            };
            let Some(path) = d.path.file_name().and_then(motion_node) else {
                continue;
            };
            d.motion = Some(Motion {
                path,
                fd: None,
                res: [1.0; 6],
                turned: d.mapper.vendor == VENDOR_NINTENDO,
                raw: [0; 6],
                last: None,
            });
            out.push(PadEvent::Connected {
                slot,
                name: d.name.clone(),
                family: d.family,
                motion: true,
            });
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
                let motion = device.motion.is_some();
                out.push(PadEvent::Connected {
                    slot,
                    name,
                    family,
                    motion,
                });
                let device = self.slots[slot].insert(device);
                device.resync(slot, out);
            }
            Opened::NotPad => {
                self.pending.remove(path);
                self.ignored.insert(path.to_path_buf());
                // A pad's motion node can appear just after the pad's.
                self.find_motion(out);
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
    fn fingers_follow_the_kernels_slots() {
        let mut f = Fingers::default();
        let mut out = Vec::new();
        let max = [1000.0, 500.0];
        // The first finger comes down with no slot named: it is slot 0.
        f.event(ABS_MT_TRACKING_ID, 7);
        f.event(ABS_MT_POSITION_X, 250);
        f.event(ABS_MT_POSITION_Y, 500);
        f.event(ABS_MT_SLOT, 1);
        f.event(ABS_MT_TRACKING_ID, 8);
        f.event(ABS_MT_POSITION_X, 2000);
        f.event(ABS_MT_SLOT, 5);
        f.event(ABS_MT_TRACKING_ID, 9);
        f.report(3, max, &mut out);
        let touch = |contact, at| PadEvent::Touch {
            slot: 3,
            contact,
            at,
        };
        assert_eq!(
            out,
            [touch(0, Some([0.25, 1.0])), touch(1, Some([1.0, 0.0]))],
            "past the edge is held to it, and a finger past the last is dropped"
        );
        out.clear();
        f.report(3, max, &mut out);
        assert!(out.is_empty(), "nothing changed");
        f.event(ABS_MT_SLOT, 0);
        f.event(ABS_MT_TRACKING_ID, -1);
        f.report(3, max, &mut out);
        assert_eq!(out, [touch(0, None)]);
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

    #[test]
    fn extra_buttons_are_named_per_driver() {
        let mut m = xpad();
        assert_eq!(
            one(&mut m, EV_KEY, KEY_RECORD, 1),
            [btn(Button::Misc, true)]
        );
        assert_eq!(
            one(&mut m, EV_KEY, BTN_GRIPR, 1),
            [btn(Button::Paddle1, true)]
        );
        assert_eq!(
            one(&mut m, EV_KEY, BTN_GRIPL2, 1),
            [btn(Button::Paddle4, true)]
        );
        let mut m = Mapper::new(VENDOR_NINTENDO, 0x2009, &[BTN_SOUTH, BTN_Z], &[]);
        assert_eq!(one(&mut m, EV_KEY, BTN_Z, 1), [btn(Button::Misc, true)]);
        let keys = [
            BTN_SOUTH,
            BTN_C,
            BTN_Z,
            BTN_TRIGGER_HAPPY1,
            BTN_TRIGGER_HAPPY2,
        ];
        let mut m = Mapper::new(VENDOR_8BITDO, PRODUCT_8BITDO_BT, &keys, &[]);
        assert_eq!(one(&mut m, EV_KEY, BTN_C, 1), [btn(Button::Paddle1, true)]);
        assert_eq!(one(&mut m, EV_KEY, BTN_Z, 1), [btn(Button::Paddle2, true)]);
        assert_eq!(
            one(&mut m, EV_KEY, BTN_TRIGGER_HAPPY1, 1),
            [btn(Button::LeftExtra, true)]
        );
        assert_eq!(
            one(&mut m, EV_KEY, BTN_TRIGGER_HAPPY2, 1),
            [btn(Button::RightExtra, true)]
        );
    }

    /// A generic HID pad whose first two buttons are B and A, with its
    /// d-pad on a hat and its triggers on full axes.
    fn mapped() -> Mapper {
        let m = Mapping::parse(
            "03000000c82d00000660000011010000,Test,a:b1,b:b0,dpup:h0.1,dpright:h0.2,\
             leftx:a0,lefttrigger:a2,-lefty:-a1,back:b9,misc1:b10,",
        )
        .unwrap()
        .unwrap();
        // b0..: BTN_SOUTH, BTN_EAST, BTN_C, ... then KEY_RECORD last, as it
        // sits below BTN_JOYSTICK.
        let keys: Vec<u16> = (0x130..0x13a).chain([KEY_RECORD]).collect();
        let r = |code, min, max| Range {
            code,
            min,
            max,
            plain: false,
        };
        let abs = [
            r(ABS_X, 0, 255),
            r(ABS_Y, 0, 255),
            r(ABS_Z, 0, 255),
            r(ABS_HAT0X, -1, 1),
            r(ABS_HAT0Y, -1, 1),
        ];
        Mapper::mapped(0x2dc8, 0x6006, &m, &keys, &abs)
    }

    #[test]
    fn a_mapping_names_numbered_inputs() {
        let mut m = mapped();
        assert_eq!(one(&mut m, EV_KEY, BTN_EAST, 1), [btn(Button::South, true)]);
        assert_eq!(one(&mut m, EV_KEY, BTN_SOUTH, 1), [btn(Button::East, true)]);
        assert_eq!(
            one(&mut m, EV_KEY, KEY_RECORD, 1),
            [btn(Button::Misc, true)]
        );
        assert_eq!(one(&mut m, EV_ABS, ABS_X, 255), [axis(Axis::LeftX, 1.0)]);
        // A trigger on a whole axis: its minimum is released.
        assert_eq!(one(&mut m, EV_ABS, ABS_Z, 0), []);
        assert_eq!(
            one(&mut m, EV_ABS, ABS_Z, 255),
            [axis(Axis::LeftTrigger, 1.0), btn(Button::LeftTrigger, true)]
        );
        // Half an axis onto half a stick.
        assert_eq!(one(&mut m, EV_ABS, ABS_Y, 0), [axis(Axis::LeftY, -1.0)]);
        assert_eq!(one(&mut m, EV_ABS, ABS_Y, 255), [axis(Axis::LeftY, 0.0)]);
    }

    #[test]
    fn a_mapped_hat_rolls_without_holding_opposites() {
        let mut m = mapped();
        assert_eq!(
            one(&mut m, EV_ABS, ABS_HAT0Y, -1),
            [btn(Button::DpadUp, true)]
        );
        assert_eq!(
            one(&mut m, EV_ABS, ABS_HAT0X, 1),
            [btn(Button::DpadRight, true)]
        );
        assert_eq!(
            one(&mut m, EV_ABS, ABS_HAT0Y, 0),
            [btn(Button::DpadUp, false)]
        );
    }

    #[test]
    fn motion_is_in_si_units_on_our_axes() {
        let mut m = Motion {
            path: PathBuf::new(),
            fd: None,
            res: [4096.0, 4096.0, 4096.0, 1000.0, 1000.0, 1000.0],
            turned: false,
            raw: [0, 4096, 0, 0, 0, 180_000],
            last: None,
        };
        let mut out = Vec::new();
        m.report(0, 10.0, &mut out);
        m.report(0, 10.005, &mut out);
        let PadEvent::Accel { value, .. } = out[0] else {
            panic!()
        };
        assert!((value[1] - G).abs() < 1e-4, "{value:?}");
        let PadEvent::Gyro { value, seconds, .. } = out[3] else {
            panic!()
        };
        assert!((value[2] - std::f32::consts::PI).abs() < 1e-4, "{value:?}");
        assert!((seconds - 0.005).abs() < 1e-6, "{seconds}");
        // Nintendo's axes are turned onto ours.
        m.turned = true;
        m.raw = [1, 2, 3, 0, 0, 0];
        out.clear();
        m.report(0, 10.01, &mut out);
        let PadEvent::Accel { value, .. } = out[0] else {
            panic!()
        };
        let g = G / 4096.0;
        assert_eq!(value, [-2.0 * g, 3.0 * g, -g]);
    }
}
