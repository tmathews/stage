//! Gamepads, described the same way whatever drives them.
//!
//! Face buttons are named by position (south is the bottom one), because
//! that's what stays the same across makers: the bottom button is A on an
//! Xbox pad, Cross on a PlayStation one and B on a Nintendo one. The
//! [`Family`] says which, for showing the right prompt.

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
}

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
    Connected {
        slot: usize,
        name: String,
        family: Family,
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
}
