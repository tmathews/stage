//! Every input device's state for one tick, fed by events from whatever
//! platform the app runs on, or from a script.
//!
//! Presses latch until the tick ends: a key tapped and let go between two
//! ticks still reads as pressed (and down) for one tick, so a quick tap is
//! never lost on a slow frame.

use super::keys::Key;
use super::pad::{Axis, Button, Pad, PadEvent, MAX_PADS, MAX_TOUCHES};
use super::pointer::{Origin, Pointer, PointerChange, Pointers};

/// Which device the player touched last: for showing keyboard, touch or
/// gamepad prompts.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Device {
    #[default]
    Keyboard,
    Mouse,
    Touch,
    Pad(usize),
}

/// One change to an input device.
#[derive(Clone, Debug, PartialEq)]
pub enum InputEvent {
    Key {
        key: Key,
        down: bool,
    },
    /// Text typed, as the keyboard layout and input method produced it.
    Text(String),
    /// Text from the clipboard, arriving after
    /// [`Engine::paste`](crate::Engine::paste) asked for it.
    Paste(String),
    /// A mouse, a finger or a pad's cursor changed: which one, and how.
    Pointer {
        origin: Origin,
        change: PointerChange,
    },
    Pad(PadEvent),
}

impl InputEvent {
    /// A change to the desktop's own pointer.
    pub fn mouse(change: PointerChange) -> InputEvent {
        InputEvent::Pointer {
            origin: Origin::MOUSE,
            change,
        }
    }

    /// A change to a finger on a touch screen.
    pub fn touch(finger: u32, change: PointerChange) -> InputEvent {
        InputEvent::Pointer {
            origin: Origin::Touch(finger),
            change,
        }
    }
}

/// Every device's state, as of this tick.
#[derive(Clone, Debug, Default)]
pub struct DeviceState {
    /// One bit per [`Key`].
    keys_held: u128,
    keys_pressed: u128,
    keys_released: u128,
    /// Keys pressed this tick in order, mapped or not.
    pub presses: Vec<Key>,
    /// [`presses`](Self::presses) with the repeats of held keys among
    /// them, in order: for editing text, where a held Backspace or arrow
    /// key acts again at the desktop's repeat rate.
    pub repeats: Vec<Key>,
    /// Every mouse, finger and pad cursor.
    pub pointers: Pointers,
    pub pads: [Pad; MAX_PADS],
    /// Each pad's axes at the previous tick, to tell when an axis used as a
    /// button crosses its threshold.
    pub(crate) prev_axes: [[f32; 6]; MAX_PADS],
    /// Text typed this tick.
    pub text: String,
    /// Text pasted this tick, once a paste asked for has arrived.
    pub pasted: Option<String>,
    pub last: Device,
}

fn key_bit(k: Key) -> u128 {
    1 << k as u32
}

impl DeviceState {
    /// Held, or tapped since the previous tick.
    pub fn key_down(&self, k: Key) -> bool {
        (self.keys_held | self.keys_pressed) & key_bit(k) != 0
    }

    pub fn key_pressed(&self, k: Key) -> bool {
        self.keys_pressed & key_bit(k) != 0
    }

    pub fn key_released(&self, k: Key) -> bool {
        self.keys_released & key_bit(k) != 0
    }

    /// The pointer a menu follows: the mouse or finger that pressed last.
    pub fn primary(&self) -> &Pointer {
        self.pointers.primary()
    }

    /// A pad's axis at the previous tick.
    pub fn prev_axis(&self, slot: usize, a: Axis) -> f32 {
        self.prev_axes[slot][a as usize]
    }

    pub fn apply(&mut self, ev: &InputEvent) {
        match ev {
            InputEvent::Key { key, down } => {
                let bit = key_bit(*key);
                if *down {
                    // Repeats arrive as presses of a key already held.
                    if self.keys_held & bit == 0 {
                        self.keys_pressed |= bit;
                        self.presses.push(*key);
                    }
                    self.repeats.push(*key);
                    self.keys_held |= bit;
                } else if self.keys_held & bit != 0 {
                    self.keys_held &= !bit;
                    self.keys_released |= bit;
                }
                self.last = Device::Keyboard;
            }
            InputEvent::Text(t) => self.text.push_str(t),
            InputEvent::Paste(t) => self.pasted = Some(t.clone()),
            InputEvent::Pointer { origin, change } => {
                if self.pointers.apply(*origin, change) {
                    self.last = match origin {
                        Origin::Mouse(_) => Device::Mouse,
                        Origin::Touch(_) => Device::Touch,
                        Origin::Pad { slot, .. } => Device::Pad(*slot),
                    };
                }
            }
            InputEvent::Pad(p) => self.apply_pad(p),
        }
    }

    fn apply_pad(&mut self, ev: &PadEvent) {
        match ev {
            PadEvent::Connected {
                slot,
                name,
                family,
                motion,
            } => {
                let Some(pad) = self.pads.get_mut(*slot) else {
                    return;
                };
                if pad.connected {
                    pad.name = name.clone();
                    pad.family = *family;
                    pad.motion = *motion;
                    return;
                }
                *pad = Pad {
                    connected: true,
                    family: *family,
                    name: name.clone(),
                    motion: *motion,
                    correct_gyro: true,
                    ..Pad::default()
                };
                self.prev_axes[*slot] = [0.0; 6];
            }
            PadEvent::Disconnected { slot } => {
                if let Some(pad) = self.pads.get_mut(*slot) {
                    pad.released |= pad.held;
                    pad.held = 0;
                    pad.axes = [0.0; 6];
                    pad.gyro = [0.0; 3];
                    pad.touches = [None; MAX_TOUCHES];
                    pad.connected = false;
                }
                self.pointers.drop_pad(*slot);
            }
            PadEvent::Touch { slot, contact, at } => {
                let finger = self.pads.get_mut(*slot);
                if let Some(finger) = finger.and_then(|p| p.touches.get_mut(*contact)) {
                    *finger = *at;
                }
            }
            PadEvent::Cursor { slot, side, dx, dy } => {
                if *slot < MAX_PADS {
                    let origin = Origin::Pad {
                        slot: *slot,
                        side: *side,
                    };
                    let change = PointerChange::Motion { dx: *dx, dy: *dy };
                    self.pointers.apply(origin, &change);
                }
            }
            PadEvent::Button { slot, button, down } => {
                let Some(pad) = self.pads.get_mut(*slot) else {
                    return;
                };
                let bit = button.bit();
                if *down {
                    if pad.held & bit == 0 {
                        pad.pressed |= bit;
                    }
                    pad.held |= bit;
                } else if pad.held & bit != 0 {
                    pad.held &= !bit;
                    pad.released |= bit;
                }
                self.last = Device::Pad(*slot);
            }
            PadEvent::Axis { slot, axis, value } => {
                let Some(pad) = self.pads.get_mut(*slot) else {
                    return;
                };
                pad.axes[*axis as usize] = *value;
                // Drift near the centre isn't the player picking up the pad.
                if value.abs() > 0.5 {
                    self.last = Device::Pad(*slot);
                }
            }
            PadEvent::Accel { slot, value } => {
                if let Some(pad) = self.pads.get_mut(*slot) {
                    pad.accel = *value;
                    pad.calibration.accel(*value);
                }
            }
            PadEvent::Gyro {
                slot,
                value,
                seconds,
            } => {
                if let Some(pad) = self.pads.get_mut(*slot) {
                    pad.gyro_raw = *value;
                    pad.calibration.gyro(*value, *seconds);
                    let error = if pad.correct_gyro {
                        pad.calibration.error()
                    } else {
                        [0.0; 3]
                    };
                    for i in 0..3 {
                        pad.gyro[i] = value[i] - error[i];
                        pad.turned[i] += pad.gyro[i] * seconds;
                    }
                }
            }
        }
    }

    /// Forget this tick's presses, releases, scroll and text: each reaches
    /// one tick.
    pub fn end_tick(&mut self) {
        self.keys_pressed = 0;
        self.keys_released = 0;
        self.presses.clear();
        self.repeats.clear();
        self.pointers.end_tick();
        self.text.clear();
        self.pasted = None;
        for (slot, pad) in self.pads.iter_mut().enumerate() {
            pad.pressed = 0;
            pad.released = 0;
            pad.turned = [0.0; 3];
            self.prev_axes[slot] = pad.axes;
        }
    }

    /// Let go of everything held: the window lost focus, so no release will
    /// arrive for what's down.
    pub fn release_keys(&mut self) {
        self.keys_released |= self.keys_held;
        self.keys_held = 0;
        self.pointers.let_go();
    }

    /// Whether any pad holds `b`.
    pub fn any_pad_down(&self, b: Button) -> bool {
        self.pads.iter().any(|p| p.connected && p.down(b))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn key(key: Key, down: bool) -> InputEvent {
        InputEvent::Key { key, down }
    }

    #[test]
    fn the_last_device_follows_presses_not_moves() {
        use super::super::pointer::MouseButton;
        let mut d = DeviceState::default();
        let press = PointerChange::Button {
            button: MouseButton::Left,
            down: true,
        };
        d.apply(&InputEvent::mouse(PointerChange::Move { x: 1.0, y: 1.0 }));
        assert_eq!(d.last, Device::Keyboard);
        d.apply(&InputEvent::mouse(press));
        assert_eq!(d.last, Device::Mouse);
        d.apply(&InputEvent::touch(0, press));
        assert_eq!(d.last, Device::Touch);
    }

    #[test]
    fn a_pads_touches_and_cursor_leave_with_it() {
        use super::super::pointer::Side;
        let mut d = DeviceState::default();
        let pad = |d: &mut DeviceState, ev| d.apply(&InputEvent::Pad(ev));
        pad(
            &mut d,
            PadEvent::Connected {
                slot: 1,
                name: "pad".into(),
                family: Default::default(),
                motion: false,
            },
        );
        pad(
            &mut d,
            PadEvent::Touch {
                slot: 1,
                contact: 0,
                at: Some([0.25, 0.5]),
            },
        );
        pad(
            &mut d,
            PadEvent::Cursor {
                slot: 1,
                side: Side::Left,
                dx: 4.0,
                dy: 0.0,
            },
        );
        let cursor = Origin::Pad {
            slot: 1,
            side: Side::Left,
        };
        assert_eq!(d.pads[1].touches[0], Some([0.25, 0.5]));
        assert_eq!(d.pointers.get(cursor).unwrap().motion, (4.0, 0.0));
        pad(&mut d, PadEvent::Disconnected { slot: 1 });
        d.end_tick();
        assert_eq!(d.pads[1].touches, [None; MAX_TOUCHES]);
        assert!(d.pointers.get(cursor).is_none());
    }

    #[test]
    fn a_held_key_repeats_without_pressing_again() {
        let mut d = DeviceState::default();
        d.apply(&key(Key::Backspace, true));
        d.end_tick();
        // The desktop's repeats: downs of a key already held.
        d.apply(&key(Key::Backspace, true));
        d.apply(&key(Key::Backspace, true));
        assert!(d.presses.is_empty());
        assert!(!d.key_pressed(Key::Backspace));
        assert_eq!(d.repeats, vec![Key::Backspace, Key::Backspace]);
        d.end_tick();
        assert!(d.repeats.is_empty());
    }

    #[test]
    fn a_tap_within_one_tick_latches() {
        let mut d = DeviceState::default();
        d.apply(&key(Key::Space, true));
        d.apply(&key(Key::Space, false));
        assert!(d.key_down(Key::Space));
        assert!(d.key_pressed(Key::Space));
        assert!(d.key_released(Key::Space));
        d.end_tick();
        assert!(!d.key_down(Key::Space));
        assert!(!d.key_pressed(Key::Space));
    }

    #[test]
    fn repeats_are_not_presses() {
        let mut d = DeviceState::default();
        d.apply(&key(Key::A, true));
        d.end_tick();
        d.apply(&key(Key::A, true));
        assert!(d.key_down(Key::A));
        assert!(!d.key_pressed(Key::A));
        assert!(d.presses.is_empty());
    }

    #[test]
    fn every_key_fits_the_bitset() {
        for &k in super::super::ALL_KEYS {
            assert!((k as u32) < 128);
        }
    }

    #[test]
    fn a_resting_pads_gyro_error_is_taken_out() {
        let mut d = DeviceState::default();
        d.apply(&InputEvent::Pad(PadEvent::Connected {
            slot: 0,
            name: "pad".into(),
            family: Default::default(),
            motion: true,
        }));
        let error = 0.02;
        let rest = |d: &mut DeviceState, seconds: f32| {
            for _ in 0..(seconds * 200.0) as usize {
                d.apply(&InputEvent::Pad(PadEvent::Accel {
                    slot: 0,
                    value: [0.0, 9.8, 0.0],
                }));
                d.apply(&InputEvent::Pad(PadEvent::Gyro {
                    slot: 0,
                    value: [0.0, error, 0.0],
                    seconds: 1.0 / 200.0,
                }));
            }
        };
        rest(&mut d, 1.1);
        assert!(d.pads[0].calibration.measured());
        d.end_tick();
        rest(&mut d, 0.5);
        assert!(d.pads[0].turned[1].abs() < 1e-4, "{:?}", d.pads[0].turned);
        assert_eq!(d.pads[0].gyro_raw[1], error);
        // Uncorrected, the error adds up.
        d.end_tick();
        d.pads[0].correct_gyro = false;
        rest(&mut d, 0.5);
        assert!((d.pads[0].turned[1] - error * 0.5).abs() < 1e-4);
    }

    #[test]
    fn a_pad_dropping_out_releases_its_buttons() {
        let mut d = DeviceState::default();
        d.apply(&InputEvent::Pad(PadEvent::Connected {
            slot: 1,
            name: "pad".into(),
            family: Default::default(),
            motion: false,
        }));
        d.apply(&InputEvent::Pad(PadEvent::Button {
            slot: 1,
            button: Button::South,
            down: true,
        }));
        d.end_tick();
        d.apply(&InputEvent::Pad(PadEvent::Disconnected { slot: 1 }));
        assert!(d.pads[1].released(Button::South));
        assert!(!d.pads[1].down(Button::South));
        assert_eq!(d.last, Device::Pad(1));
    }
}
