//! Gamepads, described the same way whatever drives them.
//!
//! Face buttons are named by position (south is the bottom one), because
//! that's what stays the same across makers: the bottom button is A on an
//! Xbox pad, Cross on a PlayStation one and B on a Nintendo one. The
//! [`Family`] says which, for showing the right prompt.

use super::pointer::Side;

/// The most gamepads tracked at once. Each keeps its slot while connected,
/// so player two stays player two when player one's pad drops out.
pub const MAX_PADS: usize = 4;

/// A gamepad button, by position.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum Button {
    South,
    East,
    West,
    North,
    LeftShoulder,
    RightShoulder,
    /// The triggers, as buttons. Their travel is [`Axis::LeftTrigger`] and
    /// [`Axis::RightTrigger`].
    LeftTrigger,
    RightTrigger,
    /// Select, View, Share, Minus.
    Back,
    /// Start, Menu, Options, Plus.
    Start,
    /// The maker's logo button.
    Guide,
    LeftStick,
    RightStick,
    DpadUp,
    DpadDown,
    DpadLeft,
    DpadRight,
    /// A further centre button: Share on an Xbox Series pad, Capture on a
    /// Nintendo one.
    Misc,
    /// Back paddles: upper right, upper left, lower right, lower left.
    Paddle1,
    Paddle2,
    Paddle3,
    Paddle4,
    /// Pressing the touchpad in.
    Touchpad,
    /// A further button on the top edge beside the left shoulder (L4).
    LeftExtra,
    /// The same beside the right shoulder (R4).
    RightExtra,
}

pub const ALL_BUTTONS: &[Button] = &[
    Button::South,
    Button::East,
    Button::West,
    Button::North,
    Button::LeftShoulder,
    Button::RightShoulder,
    Button::LeftTrigger,
    Button::RightTrigger,
    Button::Back,
    Button::Start,
    Button::Guide,
    Button::LeftStick,
    Button::RightStick,
    Button::DpadUp,
    Button::DpadDown,
    Button::DpadLeft,
    Button::DpadRight,
    Button::Misc,
    Button::Paddle1,
    Button::Paddle2,
    Button::Paddle3,
    Button::Paddle4,
    Button::Touchpad,
    Button::LeftExtra,
    Button::RightExtra,
];

impl Button {
    pub fn bit(self) -> u32 {
        1 << self as u32
    }

    pub fn name(self) -> String {
        format!("{self:?}")
    }

    pub fn from_name(name: &str) -> Option<Button> {
        ALL_BUTTONS
            .iter()
            .copied()
            .find(|b| b.name().eq_ignore_ascii_case(name))
    }

    /// What's printed on the button for a family, for text prompts.
    pub fn label(self, family: Family) -> &'static str {
        use Button::*;
        use Family::*;
        match (self, family) {
            (South, PlayStation) => "Cross",
            (East, PlayStation) => "Circle",
            (West, PlayStation) => "Square",
            (North, PlayStation) => "Triangle",
            (South, Nintendo) => "B",
            (East, Nintendo) => "A",
            (West, Nintendo) => "Y",
            (North, Nintendo) => "X",
            (South, _) => "A",
            (East, _) => "B",
            (West, _) => "X",
            (North, _) => "Y",
            (LeftShoulder, PlayStation) => "L1",
            (RightShoulder, PlayStation) => "R1",
            (LeftTrigger, PlayStation) => "L2",
            (RightTrigger, PlayStation) => "R2",
            (LeftShoulder, Nintendo) => "L",
            (RightShoulder, Nintendo) => "R",
            (LeftTrigger, Nintendo) => "ZL",
            (RightTrigger, Nintendo) => "ZR",
            (LeftShoulder, _) => "LB",
            (RightShoulder, _) => "RB",
            (LeftTrigger, _) => "LT",
            (RightTrigger, _) => "RT",
            (Back, PlayStation) => "Share",
            (Start, PlayStation) => "Options",
            (Back, Nintendo) => "-",
            (Start, Nintendo) => "+",
            (Back, SteamDeck) => "View",
            (Start, SteamDeck) => "Menu",
            (Back, _) => "Back",
            (Start, _) => "Start",
            (Guide, _) => "Home",
            (LeftStick, PlayStation) => "L3",
            (RightStick, PlayStation) => "R3",
            (LeftStick, _) => "LS",
            (RightStick, _) => "RS",
            (DpadUp, _) => "Up",
            (DpadDown, _) => "Down",
            (DpadLeft, _) => "Left",
            (DpadRight, _) => "Right",
            (Misc, Nintendo) => "Capture",
            (Misc, PlayStation) => "Mute",
            (Misc, _) => "Share",
            // The Deck's back buttons: L4 and R4 above, L5 and R5 below.
            (Paddle1, SteamDeck) => "R4",
            (Paddle2, SteamDeck) => "L4",
            (Paddle3, SteamDeck) => "R5",
            (Paddle4, SteamDeck) => "L5",
            (Paddle1, _) => "P1",
            (Paddle2, _) => "P2",
            (Paddle3, _) => "P3",
            (Paddle4, _) => "P4",
            (Touchpad, _) => "Touchpad",
            (LeftExtra, _) => "L4",
            (RightExtra, _) => "R4",
        }
    }

    /// A name for this button's prompt image, such as `playstation/south`,
    /// for an app that ships glyph art per family.
    pub fn glyph(self, family: Family) -> String {
        format!("{}/{}", family.name(), self.name().to_ascii_lowercase())
    }
}

/// A gamepad's analog inputs. Sticks run -1 to 1 with +y down; triggers
/// run 0 to 1.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum Axis {
    LeftX,
    LeftY,
    RightX,
    RightY,
    LeftTrigger,
    RightTrigger,
}

pub const ALL_AXES: &[Axis] = &[
    Axis::LeftX,
    Axis::LeftY,
    Axis::RightX,
    Axis::RightY,
    Axis::LeftTrigger,
    Axis::RightTrigger,
];

impl Axis {
    pub fn name(self) -> String {
        format!("{self:?}")
    }

    pub fn from_name(name: &str) -> Option<Axis> {
        ALL_AXES
            .iter()
            .copied()
            .find(|a| a.name().eq_ignore_ascii_case(name))
    }
}

/// Who made a pad, which decides its button labels and prompt art.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum Family {
    #[default]
    Xbox,
    PlayStation,
    Nintendo,
    SteamDeck,
}

impl Family {
    /// The family a USB vendor id belongs to. Unknown makers get Xbox
    /// labels, the layout most generic pads copy.
    pub fn from_usb(vendor: u16, product: u16) -> Family {
        match (vendor, product) {
            (0x054c, _) => Family::PlayStation,
            (0x057e, _) => Family::Nintendo,
            // Valve: the Deck's built-in controls. Its other pads take
            // Xbox labels.
            (0x28de, 0x1205) => Family::SteamDeck,
            _ => Family::Xbox,
        }
    }

    pub fn name(self) -> &'static str {
        match self {
            Family::Xbox => "xbox",
            Family::PlayStation => "playstation",
            Family::Nintendo => "nintendo",
            Family::SteamDeck => "steamdeck",
        }
    }
}

/// One gamepad slot, as of this tick.
#[derive(Clone, Debug, Default)]
pub struct Pad {
    pub connected: bool,
    pub family: Family,
    pub name: String,
    /// Buttons held, a bit each ([`Button::bit`]).
    pub held: u32,
    /// Buttons that went down since the previous tick, even if already up.
    pub pressed: u32,
    /// Buttons that came up since the previous tick.
    pub released: u32,
    /// Indexed by [`Axis`], deadzone not applied.
    pub axes: [f32; 6],
    /// It has an accelerometer and a gyroscope, read once
    /// [`Engine::motion`](crate::Engine::motion) turns them on.
    pub motion: bool,
    /// The last accelerometer reading in m/s², as the sensor feels it: at
    /// rest face up, y reads about +9.8. Axes are the pad's own, held as
    /// played: x to the player's right, y up through the face, z towards
    /// the player.
    pub accel: [f32; 3],
    /// The last gyroscope reading in radians a second, about the same
    /// axes, less its measured error while [`correct_gyro`](Self::correct_gyro).
    pub gyro: [f32; 3],
    /// The last gyroscope reading as the pad sent it.
    pub gyro_raw: [f32; 3],
    /// Take the gyroscope's measured error out of [`gyro`](Self::gyro) and
    /// [`turned`](Self::turned). On for a pad that connects, off for one a
    /// script connects, so a scripted steady turn isn't taken for error.
    pub correct_gyro: bool,
    /// The gyroscope's error, measured while the pad lies still.
    pub calibration: crate::input::Calibration,
    /// How far the pad turned since the previous tick, in radians about
    /// each axis: every reading in between, each over its own interval.
    /// For aiming, where the last reading alone would miss most of them.
    pub turned: [f32; 3],
    /// Where each finger is on the pad's touchpad, from 0 at its top left
    /// to 1 at its bottom right, or `None` while that finger is up.
    pub touches: [Option<[f32; 2]>; MAX_TOUCHES],
}

/// The most fingers tracked on one pad's touchpad.
pub const MAX_TOUCHES: usize = 2;

impl Pad {
    /// Held, or tapped since the previous tick.
    pub fn down(&self, b: Button) -> bool {
        (self.held | self.pressed) & b.bit() != 0
    }

    pub fn pressed(&self, b: Button) -> bool {
        self.pressed & b.bit() != 0
    }

    pub fn released(&self, b: Button) -> bool {
        self.released & b.bit() != 0
    }

    pub fn axis(&self, a: Axis) -> f32 {
        self.axes[a as usize]
    }
}

/// A change to a pad, from whatever reads the hardware.
#[derive(Clone, Debug, PartialEq)]
pub enum PadEvent {
    /// A pad took the slot. Sent again for a pad already there when more is
    /// learned of it (its motion sensors), which keeps what it holds.
    Connected {
        slot: usize,
        name: String,
        family: Family,
        /// It has motion sensors.
        motion: bool,
    },
    Disconnected {
        slot: usize,
    },
    Button {
        slot: usize,
        button: Button,
        down: bool,
    },
    Axis {
        slot: usize,
        axis: Axis,
        value: f32,
    },
    /// An accelerometer reading, in m/s².
    Accel {
        slot: usize,
        value: [f32; 3],
    },
    /// A gyroscope reading in radians a second, held for `seconds` since
    /// the reading before it.
    Gyro {
        slot: usize,
        value: [f32; 3],
        seconds: f32,
    },
    /// A finger on the pad's touchpad: where it is, from 0 at the top left
    /// to 1 at the bottom right, or `None` once it lifts.
    Touch {
        slot: usize,
        contact: usize,
        at: Option<[f32; 2]>,
    },
    /// The pad's own cursor moved, from the sensor on one half of it: how
    /// far, in app pixels before its player's speed. Its place is in the
    /// [`Pointers`](crate::input::Pointers), as
    /// [`Origin::Pad`](crate::input::Origin::Pad).
    Cursor {
        slot: usize,
        side: Side,
        dx: f32,
        dy: f32,
    },
}
