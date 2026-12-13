//! Actions: what an app asks about instead of keys and buttons.
//!
//! An app names its actions (jump, menu, move) and binds each to any
//! number of sources. A button action reads new, active or released however
//! it's bound. A stick action reads 2D from a pad stick, the d-pad or four
//! keys, so keyboard and pad players move with the same code. Bindings save
//! to and load from text, which makes rebinding a matter of editing the map.

use std::fmt::Write;
use std::hash::Hash;

use super::device::{DeviceState, MouseButton};
use super::keys::Key;
use super::pad::{Axis, Button, MAX_PADS};

/// What an action is bound to.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Source {
    Key(Key),
    Button(Button),
    Mouse(MouseButton),
    /// An axis pushed past the press threshold in its positive direction:
    /// a trigger, or a stick right or down.
    AxisPlus(Axis),
    /// An axis pushed past the threshold the negative way.
    AxisMinus(Axis),
}

/// What a 2D action reads.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Stick {
    Left,
    Right,
    Dpad,
    /// Four keys: left, right, up, down.
    Keys([Key; 4]),
}

/// An action's state this tick.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum State {
    Off,
    /// Went down this tick.
    New,
    /// Held since an earlier tick.
    Active,
    /// Came up this tick.
    Release,
}

impl State {
    /// New or active.
    pub fn down(self) -> bool {
        matches!(self, State::New | State::Active)
    }
}

/// Which devices a player's actions read. Pads are optional so several
/// players can share one keyboard, or each take a pad.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Player {
    pub keyboard: bool,
    pub mouse: bool,
    pub pad: PadChoice,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PadChoice {
    None,
    /// Every connected pad: one player, any controller.
    Any,
    Slot(usize),
}

impl Default for Player {
    /// Everything: a single-player game takes input from any device.
    fn default() -> Player {
        Player {
            keyboard: true,
            mouse: true,
            pad: PadChoice::Any,
        }
    }
}

impl Player {
    fn slots(&self) -> impl Iterator<Item = usize> {
        match self.pad {
            PadChoice::None => 0..0,
            PadChoice::Any => 0..MAX_PADS,
            PadChoice::Slot(s) => s..(s + 1).min(MAX_PADS),
        }
    }
}

/// Actions and what they're bound to.
#[derive(Clone, Debug)]
pub struct InputMap<A> {
    binds: Vec<(A, Source)>,
    sticks: Vec<(A, Stick)>,
    /// How far a stick must move from the centre before it counts, 0 to 1.
    pub deadzone: f32,
    /// How far an axis bound as a button must move to press it.
    pub threshold: f32,
}

impl<A> Default for InputMap<A> {
    fn default() -> InputMap<A> {
        InputMap {
            binds: Vec::new(),
            sticks: Vec::new(),
            deadzone: 0.2,
            threshold: 0.5,
        }
    }
}

impl<A: Copy + Eq + Hash> InputMap<A> {
    pub fn new() -> InputMap<A> {
        InputMap::default()
    }

    /// Bind a source to an action, alongside its other bindings.
    pub fn bind(&mut self, action: A, source: Source) -> &mut Self {
        if !self.binds.contains(&(action, source)) {
            self.binds.push((action, source));
        }
        self
    }

    pub fn bind_key(&mut self, action: A, key: Key) -> &mut Self {
        self.bind(action, Source::Key(key))
    }

    pub fn bind_button(&mut self, action: A, button: Button) -> &mut Self {
        self.bind(action, Source::Button(button))
    }

    pub fn bind_stick(&mut self, action: A, stick: Stick) -> &mut Self {
        if !self.sticks.contains(&(action, stick)) {
            self.sticks.push((action, stick));
        }
        self
    }

    /// Drop a binding, as a rebinding screen does before setting a new one.
    pub fn unbind(&mut self, action: A, source: Source) {
        self.binds.retain(|b| *b != (action, source));
    }

    /// Drop every binding of an action, buttons and sticks.
    pub fn clear(&mut self, action: A) {
        self.binds.retain(|(a, _)| *a != action);
        self.sticks.retain(|(a, _)| *a != action);
    }

    /// An action's button bindings.
    pub fn sources(&self, action: A) -> impl Iterator<Item = Source> + '_ {
        self.binds
            .iter()
            .filter(move |(a, _)| *a == action)
            .map(|(_, s)| *s)
    }

    /// An action's stick bindings.
    pub fn sticks(&self, action: A) -> impl Iterator<Item = Stick> + '_ {
        self.sticks
            .iter()
            .filter(move |(a, _)| *a == action)
            .map(|(_, s)| *s)
    }

    /// An action's state for a player.
    pub fn state(&self, action: A, dev: &DeviceState, player: &Player) -> State {
        let (mut now, mut before) = (false, false);
        // A tap within one tick reads as new, even though it's already up.
        let mut tapped = false;
        for source in self.sources(action) {
            let (n, b, t) = self.source(source, dev, player);
            now |= n;
            before |= b;
            tapped |= t;
        }
        match (before, now) {
            (false, true) => State::New,
            (true, true) => State::Active,
            (true, false) => State::Release,
            (false, false) if tapped => State::New,
            (false, false) => State::Off,
        }
    }

    /// Whether a source is down now and was down at the previous tick, and
    /// whether it was tapped (pressed and released within this tick).
    fn source(&self, source: Source, dev: &DeviceState, player: &Player) -> (bool, bool, bool) {
        match source {
            Source::Key(k) if player.keyboard => {
                let held = dev.key_down(k) && !dev.key_released(k);
                let before = (held && !dev.key_pressed(k)) || dev.key_released(k);
                let tapped = dev.key_pressed(k) && dev.key_released(k);
                (held, before && !tapped, tapped)
            }
            Source::Mouse(b) if player.mouse => {
                let m = &dev.mouse;
                let held = m.down(b) && !m.released(b);
                let before = (held && !m.pressed(b)) || m.released(b);
                let tapped = m.pressed(b) && m.released(b);
                (held, before && !tapped, tapped)
            }
            Source::Button(b) => {
                let (mut now, mut before, mut tapped) = (false, false, false);
                for slot in player.slots() {
                    let p = &dev.pads[slot];
                    if !p.connected && !p.released(b) {
                        continue;
                    }
                    let held = p.down(b) && !p.released(b);
                    let tap = p.pressed(b) && p.released(b);
                    now |= held;
                    before |= ((held && !p.pressed(b)) || p.released(b)) && !tap;
                    tapped |= tap;
                }
                (now, before, tapped)
            }
            Source::AxisPlus(a) | Source::AxisMinus(a) => {
                let sign = if matches!(source, Source::AxisPlus(_)) {
                    1.0
                } else {
                    -1.0
                };
                let (mut now, mut before) = (false, false);
                for slot in player.slots() {
                    if !dev.pads[slot].connected {
                        continue;
                    }
                    now |= dev.pads[slot].axis(a) * sign > self.threshold;
                    before |= dev.prev_axis(slot, a) * sign > self.threshold;
                }
                (now, before, false)
            }
            _ => (false, false, false),
        }
    }

    pub fn down(&self, action: A, dev: &DeviceState, player: &Player) -> bool {
        self.state(action, dev, player).down()
    }

    /// A 2D action: the strongest of its bindings, length at most 1, with
    /// the deadzone cut out and the rest rescaled so motion starts at 0
    /// rather than jumping to the deadzone's edge.
    pub fn stick(&self, action: A, dev: &DeviceState, player: &Player) -> [f32; 2] {
        let mut best = [0.0f32, 0.0];
        let mut best_len = 0.0;
        for stick in self.sticks(action) {
            for v in self.stick_values(stick, dev, player) {
                let len = (v[0] * v[0] + v[1] * v[1]).sqrt();
                if len > best_len {
                    best = v;
                    best_len = len;
                }
            }
        }
        if best_len <= self.deadzone {
            return [0.0, 0.0];
        }
        let scaled = ((best_len - self.deadzone) / (1.0 - self.deadzone)).min(1.0);
        [best[0] / best_len * scaled, best[1] / best_len * scaled]
    }

    fn stick_values(&self, stick: Stick, dev: &DeviceState, player: &Player) -> Vec<[f32; 2]> {
        let dir = |l: bool, r: bool, u: bool, d: bool| {
            let x = r as i32 as f32 - l as i32 as f32;
            let y = d as i32 as f32 - u as i32 as f32;
            let len = (x * x + y * y).sqrt().max(1.0);
            [x / len, y / len]
        };
        match stick {
            Stick::Keys([l, r, u, d]) if player.keyboard => {
                vec![dir(
                    dev.key_down(l),
                    dev.key_down(r),
                    dev.key_down(u),
                    dev.key_down(d),
                )]
            }
            Stick::Keys(_) => Vec::new(),
            _ => player
                .slots()
                .filter(|&s| dev.pads[s].connected)
                .map(|s| {
                    let p = &dev.pads[s];
                    match stick {
                        Stick::Left => [p.axis(Axis::LeftX), p.axis(Axis::LeftY)],
                        Stick::Right => [p.axis(Axis::RightX), p.axis(Axis::RightY)],
                        _ => dir(
                            p.down(Button::DpadLeft),
                            p.down(Button::DpadRight),
                            p.down(Button::DpadUp),
                            p.down(Button::DpadDown),
                        ),
                    }
                })
                .collect(),
        }
    }

    /// The bindings as text, a line each: `<action> key <Key>`,
    /// `<action> pad <Button>`, `<action> mouse <MouseButton>`,
    /// `<action> axis+ <Axis>`, `<action> stick <Left|Right|Dpad>` or
    /// `<action> keys <L> <R> <U> <D>`.
    pub fn to_text(&self, name: impl Fn(A) -> &'static str) -> String {
        let mut out = String::new();
        for (a, s) in &self.binds {
            let _ = match s {
                Source::Key(k) => writeln!(out, "{} key {}", name(*a), k.name()),
                Source::Button(b) => writeln!(out, "{} pad {}", name(*a), b.name()),
                Source::Mouse(m) => writeln!(out, "{} mouse {}", name(*a), m.name()),
                Source::AxisPlus(x) => writeln!(out, "{} axis+ {}", name(*a), x.name()),
                Source::AxisMinus(x) => writeln!(out, "{} axis- {}", name(*a), x.name()),
            };
        }
        for (a, s) in &self.sticks {
            let _ = match s {
                Stick::Keys([l, r, u, d]) => writeln!(
                    out,
                    "{} keys {} {} {} {}",
                    name(*a),
                    l.name(),
                    r.name(),
                    u.name(),
                    d.name()
                ),
                other => writeln!(out, "{} stick {other:?}", name(*a)),
            };
        }
        out
    }

    /// Bindings read back from [`to_text`](Self::to_text). Blank lines and
    /// `#` comments are skipped; an unknown action or name is an error
    /// naming its line, so a hand-edited file fails loudly.
    pub fn from_text(
        text: &str,
        action: impl Fn(&str) -> Option<A>,
    ) -> Result<InputMap<A>, String> {
        let mut map = InputMap::new();
        for (i, line) in text.lines().enumerate() {
            let line = line.trim();
            if line.is_empty() || line.starts_with('#') {
                continue;
            }
            let bad = || format!("line {}: can't read '{line}'", i + 1);
            let words: Vec<&str> = line.split_whitespace().collect();
            let [act, kind, rest @ ..] = words.as_slice() else {
                return Err(bad());
            };
            let a = action(act).ok_or_else(bad)?;
            match (*kind, rest) {
                ("key", [k]) => map.bind(a, Source::Key(Key::from_name(k).ok_or_else(bad)?)),
                ("pad", [b]) => map.bind(a, Source::Button(Button::from_name(b).ok_or_else(bad)?)),
                ("mouse", [m]) => {
                    map.bind(a, Source::Mouse(MouseButton::from_name(m).ok_or_else(bad)?))
                }
                ("axis+", [x]) => {
                    map.bind(a, Source::AxisPlus(Axis::from_name(x).ok_or_else(bad)?))
                }
                ("axis-", [x]) => {
                    map.bind(a, Source::AxisMinus(Axis::from_name(x).ok_or_else(bad)?))
                }
                ("stick", [s]) => {
                    let stick = match s.to_ascii_lowercase().as_str() {
                        "left" => Stick::Left,
                        "right" => Stick::Right,
                        "dpad" => Stick::Dpad,
                        _ => return Err(bad()),
                    };
                    map.bind_stick(a, stick)
                }
                ("keys", [l, r, u, d]) => {
                    let k = |n: &str| Key::from_name(n).ok_or_else(bad);
                    map.bind_stick(a, Stick::Keys([k(l)?, k(r)?, k(u)?, k(d)?]))
                }
                _ => return Err(bad()),
            };
        }
        Ok(map)
    }
}

#[cfg(test)]
mod tests {
    use super::super::device::InputEvent;
    use super::super::pad::{Family, PadEvent};
    use super::*;

    #[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
    enum Act {
        Jump,
        Move,
        Fire,
    }

    fn name(a: Act) -> &'static str {
        match a {
            Act::Jump => "jump",
            Act::Move => "move",
            Act::Fire => "fire",
        }
    }

    fn parse(s: &str) -> Option<Act> {
        [Act::Jump, Act::Move, Act::Fire]
            .into_iter()
            .find(|a| name(*a) == s)
    }

    fn map() -> InputMap<Act> {
        let mut m = InputMap::new();
        m.bind_key(Act::Jump, Key::Space)
            .bind_button(Act::Jump, Button::South)
            .bind(Act::Fire, Source::AxisPlus(Axis::RightTrigger))
            .bind_stick(Act::Move, Stick::Left)
            .bind_stick(Act::Move, Stick::Keys([Key::A, Key::D, Key::W, Key::S]));
        m
    }

    fn pad(d: &mut DeviceState, ev: PadEvent) {
        d.apply(&InputEvent::Pad(ev));
    }

    #[test]
    fn states_run_new_active_release_off() {
        let m = map();
        let p = Player::default();
        let mut d = DeviceState::default();
        d.apply(&InputEvent::Key {
            key: Key::Space,
            down: true,
        });
        assert_eq!(m.state(Act::Jump, &d, &p), State::New);
        d.end_tick();
        assert_eq!(m.state(Act::Jump, &d, &p), State::Active);
        d.apply(&InputEvent::Key {
            key: Key::Space,
            down: false,
        });
        assert_eq!(m.state(Act::Jump, &d, &p), State::Release);
        d.end_tick();
        assert_eq!(m.state(Act::Jump, &d, &p), State::Off);
    }

    #[test]
    fn a_tap_reads_new() {
        let m = map();
        let mut d = DeviceState::default();
        for down in [true, false] {
            d.apply(&InputEvent::Key {
                key: Key::Space,
                down,
            });
        }
        assert_eq!(m.state(Act::Jump, &d, &Player::default()), State::New);
    }

    #[test]
    fn a_trigger_presses_past_the_threshold() {
        let m = map();
        let p = Player::default();
        let mut d = DeviceState::default();
        pad(
            &mut d,
            PadEvent::Connected {
                slot: 0,
                name: "p".into(),
                family: Family::Xbox,
                motion: false,
            },
        );
        pad(
            &mut d,
            PadEvent::Axis {
                slot: 0,
                axis: Axis::RightTrigger,
                value: 0.8,
            },
        );
        assert_eq!(m.state(Act::Fire, &d, &p), State::New);
        d.end_tick();
        assert_eq!(m.state(Act::Fire, &d, &p), State::Active);
    }

    #[test]
    fn players_read_only_their_pad() {
        let m = map();
        let mut d = DeviceState::default();
        for slot in 0..2 {
            pad(
                &mut d,
                PadEvent::Connected {
                    slot,
                    name: "p".into(),
                    family: Family::Xbox,
                    motion: false,
                },
            );
        }
        pad(
            &mut d,
            PadEvent::Button {
                slot: 1,
                button: Button::South,
                down: true,
            },
        );
        let one = Player {
            keyboard: false,
            mouse: false,
            pad: PadChoice::Slot(0),
        };
        let two = Player {
            pad: PadChoice::Slot(1),
            ..one
        };
        assert!(!m.down(Act::Jump, &d, &one));
        assert!(m.down(Act::Jump, &d, &two));
    }

    #[test]
    fn sticks_take_the_strongest_with_a_deadzone() {
        let m = map();
        let p = Player::default();
        let mut d = DeviceState::default();
        d.apply(&InputEvent::Key {
            key: Key::D,
            down: true,
        });
        assert_eq!(m.stick(Act::Move, &d, &p), [1.0, 0.0]);
        d.apply(&InputEvent::Key {
            key: Key::D,
            down: false,
        });
        // The tap latches for the rest of its tick.
        d.end_tick();
        pad(
            &mut d,
            PadEvent::Connected {
                slot: 0,
                name: "p".into(),
                family: Family::Xbox,
                motion: false,
            },
        );
        pad(
            &mut d,
            PadEvent::Axis {
                slot: 0,
                axis: Axis::LeftX,
                value: 0.1,
            },
        );
        assert_eq!(m.stick(Act::Move, &d, &p), [0.0, 0.0]);
        pad(
            &mut d,
            PadEvent::Axis {
                slot: 0,
                axis: Axis::LeftX,
                value: -0.6,
            },
        );
        let [x, y] = m.stick(Act::Move, &d, &p);
        assert!((x + 0.5).abs() < 1e-6 && y == 0.0);
    }

    #[test]
    fn text_round_trips() {
        let m = map();
        let text = m.to_text(name);
        let back = InputMap::from_text(&text, parse).unwrap();
        assert_eq!(back.to_text(name), text);
        assert!(InputMap::<Act>::from_text("jump key Nope", parse).is_err());
        assert!(InputMap::<Act>::from_text("# note\n\nfire mouse left", parse).is_ok());
    }
}
