//! Gamepads on Windows, through XInput.
//!
//! XInput serves Xbox pads and anything that presents itself as one (most
//! third-party pads, and Steam Input's virtual pads for the rest). Its four
//! user indices map onto Stage's four slots one to one. It reports no
//! motion sensors, no maker or model, and no Share button.
//!
//! An empty index is slow to ask about, so only connected pads are read
//! every poll; the empty ones are looked at once a second.

use std::time::{Duration, Instant};

use windows_sys::Win32::Foundation::ERROR_SUCCESS;
use windows_sys::Win32::UI::Input::XboxController::{
    XInputGetState, XInputSetState, XINPUT_GAMEPAD_A, XINPUT_GAMEPAD_B, XINPUT_GAMEPAD_BACK,
    XINPUT_GAMEPAD_DPAD_DOWN, XINPUT_GAMEPAD_DPAD_LEFT, XINPUT_GAMEPAD_DPAD_RIGHT,
    XINPUT_GAMEPAD_DPAD_UP, XINPUT_GAMEPAD_LEFT_SHOULDER, XINPUT_GAMEPAD_LEFT_THUMB,
    XINPUT_GAMEPAD_RIGHT_SHOULDER, XINPUT_GAMEPAD_RIGHT_THUMB, XINPUT_GAMEPAD_START,
    XINPUT_GAMEPAD_X, XINPUT_GAMEPAD_Y, XINPUT_STATE, XINPUT_VIBRATION,
};

use crate::input::{Axis, Button, Family, PadEvent, MAX_PADS};

/// How often empty slots are asked whether a pad arrived.
const RESCAN_EVERY: Duration = Duration::from_secs(1);

/// A trigger counts as pressed from here, and released below the lower
/// mark, so a finger resting near the line does not chatter. As on Linux.
const TRIGGER_DOWN: f32 = 0.5;
const TRIGGER_UP: f32 = 0.4;

/// XInput's button bits, in Stage's names.
const BUTTONS: [(u16, Button); 14] = [
    (XINPUT_GAMEPAD_A, Button::South),
    (XINPUT_GAMEPAD_B, Button::East),
    (XINPUT_GAMEPAD_X, Button::West),
    (XINPUT_GAMEPAD_Y, Button::North),
    (XINPUT_GAMEPAD_LEFT_SHOULDER, Button::LeftShoulder),
    (XINPUT_GAMEPAD_RIGHT_SHOULDER, Button::RightShoulder),
    (XINPUT_GAMEPAD_BACK, Button::Back),
    (XINPUT_GAMEPAD_START, Button::Start),
    (XINPUT_GAMEPAD_LEFT_THUMB, Button::LeftStick),
    (XINPUT_GAMEPAD_RIGHT_THUMB, Button::RightStick),
    (XINPUT_GAMEPAD_DPAD_UP, Button::DpadUp),
    (XINPUT_GAMEPAD_DPAD_DOWN, Button::DpadDown),
    (XINPUT_GAMEPAD_DPAD_LEFT, Button::DpadLeft),
    (XINPUT_GAMEPAD_DPAD_RIGHT, Button::DpadRight),
];

/// One reading of a pad, as XInput gives it.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct Reading {
    buttons: u16,
    left_trigger: u8,
    right_trigger: u8,
    thumb_lx: i16,
    thumb_ly: i16,
    thumb_rx: i16,
    thumb_ry: i16,
}

/// A connected pad: what it last reported, as Stage sees it.
#[derive(Default)]
struct Pad {
    /// XInput's packet number: unchanged means nothing moved.
    packet: u32,
    buttons: u16,
    axes: [f32; 6],
    /// The triggers' button states, with their hysteresis.
    triggers: [bool; 2],
    /// When a rumble should stop, if one is running.
    rumble_until: Option<Instant>,
}

/// A stick axis from XInput's signed range to -1..1, with down positive on
/// the Y axes as Stage reports them everywhere.
fn stick(v: i16, flip: bool) -> f32 {
    let v = if v < 0 {
        v as f32 / 32768.0
    } else {
        v as f32 / 32767.0
    };
    if flip {
        -v
    } else {
        v
    }
}

impl Pad {
    /// The events that take this pad from what it last reported to `r`,
    /// and remembers `r`.
    fn update(&mut self, slot: usize, r: Reading, out: &mut Vec<PadEvent>) {
        let changed = self.buttons ^ r.buttons;
        for (bit, button) in BUTTONS {
            if changed & bit != 0 {
                out.push(PadEvent::Button {
                    slot,
                    button,
                    down: r.buttons & bit != 0,
                });
            }
        }
        self.buttons = r.buttons;
        let axes = [
            (Axis::LeftX, stick(r.thumb_lx, false)),
            (Axis::LeftY, stick(r.thumb_ly, true)),
            (Axis::RightX, stick(r.thumb_rx, false)),
            (Axis::RightY, stick(r.thumb_ry, true)),
            (Axis::LeftTrigger, r.left_trigger as f32 / 255.0),
            (Axis::RightTrigger, r.right_trigger as f32 / 255.0),
        ];
        for (axis, value) in axes {
            if self.axes[axis as usize] != value {
                self.axes[axis as usize] = value;
                out.push(PadEvent::Axis { slot, axis, value });
            }
        }
        for (i, (axis, button)) in [
            (Axis::LeftTrigger, Button::LeftTrigger),
            (Axis::RightTrigger, Button::RightTrigger),
        ]
        .into_iter()
        .enumerate()
        {
            let v = self.axes[axis as usize];
            let down = if self.triggers[i] {
                v >= TRIGGER_UP
            } else {
                v >= TRIGGER_DOWN
            };
            if down != self.triggers[i] {
                self.triggers[i] = down;
                out.push(PadEvent::Button { slot, button, down });
            }
        }
    }

    /// The releases for everything held, for a pad going away.
    fn release(&mut self, slot: usize, out: &mut Vec<PadEvent>) {
        self.update(slot, Reading::default(), out);
    }
}

/// The pads XInput has, in Stage's slots.
pub struct Pads {
    slots: [Option<Pad>; MAX_PADS],
    next_scan: Instant,
}

/// Reads a user index: `None` when no pad is there.
fn read(index: usize) -> Option<(u32, Reading)> {
    let mut state: XINPUT_STATE = unsafe { std::mem::zeroed() };
    if unsafe { XInputGetState(index as u32, &mut state) } != ERROR_SUCCESS {
        return None;
    }
    let g = state.Gamepad;
    Some((
        state.dwPacketNumber,
        Reading {
            buttons: g.wButtons,
            left_trigger: g.bLeftTrigger,
            right_trigger: g.bRightTrigger,
            thumb_lx: g.sThumbLX,
            thumb_ly: g.sThumbLY,
            thumb_rx: g.sThumbRX,
            thumb_ry: g.sThumbRY,
        },
    ))
}

fn set_motors(index: usize, strong: f32, weak: f32) {
    let speed = |x: f32| (x.clamp(0.0, 1.0) * 65535.0).round() as u16;
    let v = XINPUT_VIBRATION {
        wLeftMotorSpeed: speed(strong),
        wRightMotorSpeed: speed(weak),
    };
    unsafe { XInputSetState(index as u32, &v) };
}

impl Pads {
    /// Starts reading pads. Those connected now arrive as
    /// [`PadEvent::Connected`] from the first [`Pads::poll`].
    pub fn open() -> Pads {
        Pads {
            slots: Default::default(),
            next_scan: Instant::now(),
        }
    }

    /// Appends what changed since the last poll: connections, button and
    /// axis changes, and disconnections (after their held buttons go up).
    pub fn poll(&mut self, out: &mut Vec<PadEvent>) {
        let now = Instant::now();
        let scan = now >= self.next_scan;
        if scan {
            self.next_scan = now + RESCAN_EVERY;
        }
        for slot in 0..MAX_PADS {
            if self.slots[slot].is_none() && !scan {
                continue;
            }
            match (read(slot), self.slots[slot].as_mut()) {
                (Some((packet, r)), Some(pad)) => {
                    if packet != pad.packet {
                        pad.packet = packet;
                        pad.update(slot, r, out);
                    }
                    if pad.rumble_until.is_some_and(|t| now >= t) {
                        pad.rumble_until = None;
                        set_motors(slot, 0.0, 0.0);
                    }
                }
                (Some((packet, r)), None) => {
                    crate::log_i!("Input", "pad {} connected through XInput", slot + 1);
                    out.push(PadEvent::Connected {
                        slot,
                        name: "Xbox Controller".into(),
                        family: Family::Xbox,
                        motion: false,
                    });
                    let mut pad = Pad {
                        packet,
                        ..Pad::default()
                    };
                    pad.update(slot, r, out);
                    self.slots[slot] = Some(pad);
                }
                (None, Some(pad)) => {
                    crate::log_i!("Input", "pad {} disconnected", slot + 1);
                    pad.release(slot, out);
                    self.slots[slot] = None;
                    out.push(PadEvent::Disconnected { slot });
                }
                (None, None) => {}
            }
        }
    }

    /// Whether a pad is in this slot.
    pub fn connected(&self, slot: usize) -> bool {
        self.slots.get(slot).is_some_and(Option::is_some)
    }

    /// Whether the pad in this slot can rumble: every XInput pad can.
    pub fn can_rumble(&self, slot: usize) -> bool {
        self.connected(slot)
    }

    /// Runs the pad's heavy (`strong`) and light (`weak`) motors, each 0 to
    /// 1, for `seconds`. A new call replaces the last; zero strength or
    /// time stops them.
    pub fn rumble(&mut self, slot: usize, strong: f32, weak: f32, seconds: f32) {
        let Some(pad) = self.slots.get_mut(slot).and_then(Option::as_mut) else {
            return;
        };
        if seconds <= 0.0 || (strong <= 0.0 && weak <= 0.0) {
            pad.rumble_until = None;
            set_motors(slot, 0.0, 0.0);
        } else {
            pad.rumble_until = Some(Instant::now() + Duration::from_secs_f32(seconds));
            set_motors(slot, strong, weak);
        }
    }

    /// Whether the pad in this slot has motion sensors: XInput reports
    /// none.
    pub fn has_motion(&self, _slot: usize) -> bool {
        false
    }

    /// Motion sensors can't be read through XInput; this does nothing.
    pub fn set_motion(&mut self, _slot: usize, _on: bool) {}
}

impl Drop for Pads {
    /// Stops any motor still running, so a pad doesn't buzz on after the
    /// app has gone.
    fn drop(&mut self) {
        for (slot, pad) in self.slots.iter().enumerate() {
            if pad.as_ref().is_some_and(|p| p.rumble_until.is_some()) {
                set_motors(slot, 0.0, 0.0);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn events(pad: &mut Pad, r: Reading) -> Vec<PadEvent> {
        let mut out = Vec::new();
        pad.update(0, r, &mut out);
        out
    }

    #[test]
    fn buttons_report_their_changes_only() {
        let mut pad = Pad::default();
        let a = Reading {
            buttons: XINPUT_GAMEPAD_A,
            ..Reading::default()
        };
        assert_eq!(
            events(&mut pad, a),
            [PadEvent::Button {
                slot: 0,
                button: Button::South,
                down: true
            }]
        );
        assert_eq!(events(&mut pad, a), []);
        assert_eq!(
            events(&mut pad, Reading::default()),
            [PadEvent::Button {
                slot: 0,
                button: Button::South,
                down: false
            }]
        );
    }

    #[test]
    fn sticks_run_minus_one_to_one_with_y_down_positive() {
        let mut pad = Pad::default();
        let up_left = Reading {
            thumb_lx: i16::MIN,
            thumb_ly: i16::MAX,
            ..Reading::default()
        };
        assert_eq!(
            events(&mut pad, up_left),
            [
                PadEvent::Axis {
                    slot: 0,
                    axis: Axis::LeftX,
                    value: -1.0
                },
                PadEvent::Axis {
                    slot: 0,
                    axis: Axis::LeftY,
                    value: -1.0
                },
            ]
        );
    }

    #[test]
    fn triggers_press_past_a_threshold_and_release_below_a_lower_one() {
        let mut pad = Pad::default();
        let at = |v: u8| Reading {
            left_trigger: v,
            ..Reading::default()
        };
        let pressed = |out: &[PadEvent]| {
            out.iter().find_map(|e| match e {
                PadEvent::Button {
                    button: Button::LeftTrigger,
                    down,
                    ..
                } => Some(*down),
                _ => None,
            })
        };
        assert_eq!(pressed(&events(&mut pad, at(120))), None);
        assert_eq!(pressed(&events(&mut pad, at(140))), Some(true));
        // Between the marks it stays down.
        assert_eq!(pressed(&events(&mut pad, at(110))), None);
        assert_eq!(pressed(&events(&mut pad, at(90))), Some(false));
    }

    #[test]
    fn a_pad_going_away_lets_go_of_everything() {
        let mut pad = Pad::default();
        let held = Reading {
            buttons: XINPUT_GAMEPAD_START,
            right_trigger: 255,
            ..Reading::default()
        };
        events(&mut pad, held);
        let mut out = Vec::new();
        pad.release(0, &mut out);
        assert!(out.contains(&PadEvent::Button {
            slot: 0,
            button: Button::Start,
            down: false
        }));
        assert!(out.contains(&PadEvent::Button {
            slot: 0,
            button: Button::RightTrigger,
            down: false
        }));
    }
}
