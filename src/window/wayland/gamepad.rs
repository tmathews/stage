//! Gamepads from the compositor, through an experimental Wayland protocol
//! (`protocols/kallos-gamepad-v1.xml`), when it offers one.
//!
//! The compositor reads the pads and hands them to the surface the player
//! is driving, so the app opens no device. That also keeps a press meant
//! for the desktop's own interface out of the game. The pads arrive as the
//! same [`PadEvent`]s the event-device reader makes, so nothing above this
//! knows which one is in use.
//!
//! What differs from reading the devices:
//!
//! | Difference | Why |
//! | --- | --- |
//! | No Guide button | The compositor keeps Home for itself |
//! | Input only while the window holds the pads | Leaving lets go of all of it |
//! | Slots follow the compositor's player numbers | So every app agrees who player one is |

use wayland_client::{delegate_noop, Connection, Dispatch, QueueHandle, WEnum};

use super::Platform;
use crate::input::{Axis, Button, Family, PadEvent, MAX_PADS};

/// The client code, generated from the XML.
#[allow(dead_code, non_camel_case_types, unused_unsafe, unused_variables)]
#[allow(non_upper_case_globals, non_snake_case, unused_imports, missing_docs)]
#[allow(clippy::all)]
mod protocol {
    use wayland_client;
    use wayland_client::protocol::*;

    pub mod __interfaces {
        use wayland_client::protocol::__interfaces::*;
        wayland_scanner::generate_interfaces!("protocols/kallos-gamepad-v1.xml");
    }
    use self::__interfaces::*;

    wayland_scanner::generate_client_code!("protocols/kallos-gamepad-v1.xml");
}

use protocol::{
    kallos_gamepad_listener_v1 as listener_v1, kallos_gamepad_manager_v1 as manager_v1,
    kallos_gamepad_seat_v1 as seat_v1, kallos_gamepad_v1 as pad_v1,
};

pub(super) type Manager = manager_v1::KallosGamepadManagerV1;
type Seat = seat_v1::KallosGamepadSeatV1;
type Listener = listener_v1::KallosGamepadListenerV1;
type Object = pad_v1::KallosGamepadV1;

/// A trigger's button goes down past this much travel and up below the
/// lower mark, so a trigger resting near one point doesn't chatter.
const TRIGGER_DOWN: f32 = 0.5;
const TRIGGER_UP: f32 = 0.4;
/// The protocol's longest rumble; a longer one is asked for again.
const RUMBLE_MAX_MS: u32 = 5000;

/// One of the seat's pads.
struct Entry {
    object: Object,
    /// Described: `done` came.
    done: bool,
    /// Where the app sees it, once described.
    slot: Option<usize>,
    name: String,
    vendor: u16,
    product: u16,
    family: Option<Family>,
    /// The compositor's player number, from 1; 0 until it says.
    player: u32,
    rumble: bool,
    accel: bool,
    gyro: bool,
    /// The window holds it: input arrives, and requests are honoured.
    held: bool,
    /// The app wants its motion sensors on.
    motion: bool,
    /// Buttons down and axes away from rest, to let go of on leave.
    down: u32,
    axes: [f32; 6],
    /// A frame's events, sent when it ends.
    pending: Vec<PadEvent>,
    /// The last gyroscope reading's time, in microseconds.
    last_gyro: Option<u64>,
}

/// The seat's pads, through the protocol.
pub(super) struct Pads {
    _manager: Manager,
    _seat: Seat,
    _listener: Listener,
    entries: Vec<Entry>,
    events: Vec<PadEvent>,
}

impl Pads {
    /// Asks for the seat's pads and makes the window a candidate for them.
    pub(super) fn new(
        manager: Manager,
        seat: &super::wl_seat::WlSeat,
        surface: &super::wl_surface::WlSurface,
        qh: &QueueHandle<Platform>,
    ) -> Pads {
        let pad_seat = manager.get_seat(seat, qh, ());
        let listener = pad_seat.listen(surface, qh, ());
        Pads {
            _manager: manager,
            _seat: pad_seat,
            _listener: listener,
            entries: Vec::new(),
            events: Vec::new(),
        }
    }

    /// Gives described pads a slot: their player's, else the lowest free.
    fn place(&mut self) {
        for i in 0..self.entries.len() {
            let e = &self.entries[i];
            if !e.done || e.slot.is_some() {
                continue;
            }
            let taken = |s: usize| self.entries.iter().any(|e| e.slot == Some(s));
            let wanted = (e.player as usize).checked_sub(1).filter(|&s| s < MAX_PADS);
            let Some(slot) = wanted
                .filter(|&s| !taken(s))
                .or_else(|| (0..MAX_PADS).find(|&s| !taken(s)))
            else {
                continue;
            };
            let e = &mut self.entries[i];
            e.slot = Some(slot);
            let family = e.family.unwrap_or(Family::from_usb(e.vendor, e.product));
            crate::log_i!(
                "Input",
                "pad {slot}: {} ({}, from the compositor)",
                e.name,
                family.name()
            );
            self.events.push(PadEvent::Connected {
                slot,
                name: e.name.clone(),
                family,
                motion: e.accel && e.gyro,
            });
        }
    }
}

impl Entry {
    /// Lets go of everything, as the protocol has it on leave and removal.
    fn let_go(&mut self, out: &mut Vec<PadEvent>) {
        self.pending.clear();
        self.last_gyro = None;
        let Some(slot) = self.slot else {
            return;
        };
        for &button in crate::input::ALL_BUTTONS {
            if self.down & button.bit() != 0 {
                out.push(PadEvent::Button {
                    slot,
                    button,
                    down: false,
                });
            }
        }
        for &axis in crate::input::ALL_AXES {
            if self.axes[axis as usize] != 0.0 {
                out.push(PadEvent::Axis {
                    slot,
                    axis,
                    value: 0.0,
                });
            }
        }
        self.down = 0;
        self.axes = [0.0; 6];
    }

    fn button(&mut self, slot: usize, button: Button, down: bool) {
        if (self.down & button.bit() != 0) == down {
            return;
        }
        self.down ^= button.bit();
        self.pending.push(PadEvent::Button { slot, button, down });
    }

    /// Sets an axis, and for a trigger its button past the threshold.
    fn axis(&mut self, slot: usize, axis: Axis, value: f32) {
        if self.axes[axis as usize] != value {
            self.axes[axis as usize] = value;
            self.pending.push(PadEvent::Axis { slot, axis, value });
        }
        let button = match axis {
            Axis::LeftTrigger => Button::LeftTrigger,
            Axis::RightTrigger => Button::RightTrigger,
            _ => return,
        };
        let held = self.down & button.bit() != 0;
        let mark = if held { TRIGGER_UP } else { TRIGGER_DOWN };
        self.button(slot, button, value >= mark);
    }
}

impl Platform {
    /// Whether the compositor gives this window its pads.
    pub fn has_compositor_pads(&self) -> bool {
        self.gamepads.is_some()
    }

    /// Stops taking pads from the compositor: the window is no longer a
    /// candidate for them, and they go back to whatever reads the devices.
    /// Pads already placed aren't disconnected, so call this before the
    /// first [`take_pad_events`](Self::take_pad_events).
    pub fn release_compositor_pads(&mut self) {
        let Some(p) = self.gamepads.take() else {
            return;
        };
        for e in &p.entries {
            e.object.destroy();
        }
        p._listener.destroy();
        p._seat.destroy();
        p._manager.destroy();
    }

    /// What the compositor's pads did since the last call.
    pub fn take_pad_events(&mut self, out: &mut Vec<PadEvent>) {
        if let Some(p) = self.gamepads.as_mut() {
            p.place();
            out.append(&mut p.events);
        }
    }

    /// Runs a pad's heavy (`strong`) and light (`weak`) motors, each 0 to
    /// 1, for `seconds`. Nothing happens while the window doesn't hold it.
    pub fn pad_rumble(&mut self, slot: usize, strong: f32, weak: f32, seconds: f32) {
        let Some(e) = self.pad_entry(slot).filter(|e| e.held && e.rumble) else {
            return;
        };
        let strength = |v: f32| (v.clamp(0.0, 1.0) * 65535.0).round() as u32;
        let ms = (seconds.max(0.0) * 1000.0).round() as u32;
        e.object
            .set_rumble(strength(strong), strength(weak), ms.min(RUMBLE_MAX_MS));
    }

    /// Turns a pad's motion sensors on or off. The compositor turns them off
    /// when the window loses the pad, so they're asked for again on return.
    pub fn pad_motion(&mut self, slot: usize, on: bool) {
        let Some(e) = self.pad_entry(slot) else {
            return;
        };
        e.motion = on;
        if e.held && e.accel && e.gyro {
            e.object.set_sensors(on.into());
        }
    }

    fn pad_entry(&mut self, slot: usize) -> Option<&mut Entry> {
        self.gamepads
            .as_mut()?
            .entries
            .iter_mut()
            .find(|e| e.slot == Some(slot))
    }
}

/// A button the protocol names; one from a later version arrives as an
/// unknown value and is dropped before this.
fn button(b: pad_v1::Button) -> Button {
    use pad_v1::Button as W;
    match b {
        W::South => Button::South,
        W::East => Button::East,
        W::West => Button::West,
        W::North => Button::North,
        W::LeftShoulder => Button::LeftShoulder,
        W::RightShoulder => Button::RightShoulder,
        W::LeftTrigger => Button::LeftTrigger,
        W::RightTrigger => Button::RightTrigger,
        W::Select => Button::Back,
        W::Start => Button::Start,
        W::LeftStick => Button::LeftStick,
        W::RightStick => Button::RightStick,
        W::DpadUp => Button::DpadUp,
        W::DpadDown => Button::DpadDown,
        W::DpadLeft => Button::DpadLeft,
        W::DpadRight => Button::DpadRight,
        W::Misc => Button::Misc,
        W::Paddle1 => Button::Paddle1,
        W::Paddle2 => Button::Paddle2,
        W::Paddle3 => Button::Paddle3,
        W::Paddle4 => Button::Paddle4,
        W::Touchpad => Button::Touchpad,
        W::LeftExtra => Button::LeftExtra,
        W::RightExtra => Button::RightExtra,
    }
}

fn axis(a: pad_v1::Axis) -> Axis {
    use pad_v1::Axis as W;
    match a {
        W::LeftX => Axis::LeftX,
        W::LeftY => Axis::LeftY,
        W::RightX => Axis::RightX,
        W::RightY => Axis::RightY,
        W::LeftTrigger => Axis::LeftTrigger,
        W::RightTrigger => Axis::RightTrigger,
    }
}

/// An axis on the protocol's 16-bit scale, as Stage has it: sticks -1 to
/// 1, triggers 0 to 1.
fn scale(axis: Axis, v: i32) -> f32 {
    if matches!(axis, Axis::LeftTrigger | Axis::RightTrigger) {
        (v as f32 / 65535.0).clamp(0.0, 1.0)
    } else {
        (v as f32 / 32767.0).clamp(-1.0, 1.0)
    }
}

impl Dispatch<Seat, ()> for Platform {
    fn event(
        state: &mut Self,
        _: &Seat,
        event: seat_v1::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        let seat_v1::Event::Gamepad { id } = event;
        let Some(p) = state.gamepads.as_mut() else {
            return;
        };
        p.entries.push(Entry {
            object: id,
            done: false,
            slot: None,
            name: String::new(),
            vendor: 0,
            product: 0,
            family: None,
            player: 0,
            rumble: false,
            accel: false,
            gyro: false,
            held: false,
            motion: false,
            down: 0,
            axes: [0.0; 6],
            pending: Vec::new(),
            last_gyro: None,
        });
    }

    wayland_client::event_created_child!(Platform, Seat, [
        seat_v1::EVT_GAMEPAD_OPCODE => (Object, ()),
    ]);
}

impl Dispatch<Object, ()> for Platform {
    fn event(
        state: &mut Self,
        object: &Object,
        event: pad_v1::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        use pad_v1::Event;
        let Some(p) = state.gamepads.as_mut() else {
            return;
        };
        let Some(i) = p.entries.iter().position(|e| e.object == *object) else {
            return;
        };
        // A pad is placed once its player number is known, or on its way in
        // at the latest, before any input from it.
        let mut placing = false;
        let e = &mut p.entries[i];
        match event {
            Event::Name { name } => e.name = name,
            Event::Id {
                vendor, product, ..
            } => (e.vendor, e.product) = (vendor as u16, product as u16),
            Event::Labels { labels } => {
                e.family = match labels {
                    WEnum::Value(pad_v1::Labels::Xbox) => Some(Family::Xbox),
                    WEnum::Value(pad_v1::Labels::Nintendo) => Some(Family::Nintendo),
                    WEnum::Value(pad_v1::Labels::Playstation) => Some(Family::PlayStation),
                    _ => None,
                }
            }
            Event::RumbleInfo { rumble } => {
                e.rumble = matches!(rumble, WEnum::Value(r) if r.contains(pad_v1::Rumble::Body));
            }
            Event::SensorInfo { sensor, .. } => match sensor {
                WEnum::Value(pad_v1::Sensor::Accelerometer) => e.accel = true,
                WEnum::Value(pad_v1::Sensor::Gyroscope) => e.gyro = true,
                _ => {}
            },
            Event::Done => e.done = true,
            Event::Player { player } => {
                e.player = player;
                placing = true;
            }
            Event::Removed => {
                let mut e = p.entries.remove(i);
                e.let_go(&mut p.events);
                if let Some(slot) = e.slot {
                    p.events.push(PadEvent::Disconnected { slot });
                    crate::log_i!("Input", "pad {slot}: disconnected");
                }
                e.object.destroy();
            }
            Event::Enter { .. } => {
                e.held = true;
                placing = true;
                if e.motion && e.accel && e.gyro {
                    e.object.set_sensors(1);
                }
            }
            Event::Leave { .. } => {
                e.held = false;
                e.let_go(&mut p.events);
            }
            Event::Button { button: b, state } => {
                let (Some(slot), WEnum::Value(b)) = (e.slot, b) else {
                    return;
                };
                let b = button(b);
                let down = matches!(state, WEnum::Value(pad_v1::ButtonState::Pressed));
                match b {
                    // A trigger that's only a button drives its axis fully.
                    Button::LeftTrigger => e.axis(slot, Axis::LeftTrigger, down as u8 as f32),
                    Button::RightTrigger => e.axis(slot, Axis::RightTrigger, down as u8 as f32),
                    b => e.button(slot, b, down),
                }
            }
            Event::Axis { axis: a, value } => {
                let (Some(slot), WEnum::Value(a)) = (e.slot, a) else {
                    return;
                };
                let a = axis(a);
                e.axis(slot, a, scale(a, value));
            }
            Event::Sensor { sensor, x, y, z } => {
                let Some(slot) = e.slot else {
                    return;
                };
                match sensor {
                    // Micrometres a second squared.
                    WEnum::Value(pad_v1::Sensor::Accelerometer) => {
                        e.pending.push(PadEvent::Accel {
                            slot,
                            value: [x, y, z].map(|v| v as f32 / 1e6),
                        })
                    }
                    // Millidegrees a second; the frame gives its time.
                    WEnum::Value(pad_v1::Sensor::Gyroscope) => e.pending.push(PadEvent::Gyro {
                        slot,
                        value: [x, y, z].map(|v| (v as f32 / 1000.0).to_radians()),
                        seconds: 0.0,
                    }),
                    _ => {}
                }
            }
            Event::Frame { time_hi, time_lo } => {
                let time = (u64::from(time_hi) << 32) | u64::from(time_lo);
                for mut ev in e.pending.drain(..) {
                    if let PadEvent::Gyro { seconds, .. } = &mut ev {
                        // The first reading covers no time; a gap isn't
                        // counted as turning.
                        *seconds = e
                            .last_gyro
                            .map_or(0.0, |l| (time.saturating_sub(l) as f32 / 1e6).min(0.1));
                        e.last_gyro = Some(time);
                    }
                    p.events.push(ev);
                }
            }
            // The link, battery, touchpad and lights, which Stage has no
            // place for yet. Buttons and axes are named as they arrive.
            _ => {}
        }
        if placing {
            p.place();
        }
    }
}

delegate_noop!(Platform: ignore Manager);
delegate_noop!(Platform: ignore Listener);

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn axes_scale_to_stages_ranges() {
        assert_eq!(scale(Axis::LeftX, -32768), -1.0);
        assert_eq!(scale(Axis::LeftX, 32767), 1.0);
        assert_eq!(scale(Axis::LeftX, 0), 0.0);
        assert_eq!(scale(Axis::RightTrigger, 65535), 1.0);
        assert_eq!(scale(Axis::RightTrigger, 0), 0.0);
    }

    #[test]
    fn wire_buttons_keep_their_place() {
        let b = |v: u32| button(pad_v1::Button::try_from(v).expect("in the protocol"));
        assert_eq!(b(1), Button::South);
        assert_eq!(b(9), Button::Back);
        assert_eq!(b(18), Button::Paddle1);
        assert_eq!(b(24), Button::RightExtra);
    }
}
