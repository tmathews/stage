//! Keyboard keys by position, not by what the layout prints on them.
//!
//! Games bind movement to where keys sit (WASD on an AZERTY keyboard is
//! still the left hand's cluster), so a [`Key`] names a physical key by its
//! US-layout label. Text comes separately, already translated by the layout.

/// A physical key, named by its US-layout label.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum Key {
    A,
    B,
    C,
    D,
    E,
    F,
    G,
    H,
    I,
    J,
    K,
    L,
    M,
    N,
    O,
    P,
    Q,
    R,
    S,
    T,
    U,
    V,
    W,
    X,
    Y,
    Z,
    Num0,
    Num1,
    Num2,
    Num3,
    Num4,
    Num5,
    Num6,
    Num7,
    Num8,
    Num9,
    F1,
    F2,
    F3,
    F4,
    F5,
    F6,
    F7,
    F8,
    F9,
    F10,
    F11,
    F12,
    Escape,
    Enter,
    Tab,
    Backspace,
    Space,
    Delete,
    Insert,
    Left,
    Right,
    Up,
    Down,
    Home,
    End,
    PageUp,
    PageDown,
    LeftShift,
    RightShift,
    LeftCtrl,
    RightCtrl,
    LeftAlt,
    RightAlt,
    LeftSuper,
    RightSuper,
    Minus,
    Equal,
    LeftBracket,
    RightBracket,
    Backslash,
    Semicolon,
    Apostrophe,
    Grave,
    Comma,
    Period,
    Slash,
    CapsLock,
    Pad0,
    Pad1,
    Pad2,
    Pad3,
    Pad4,
    Pad5,
    Pad6,
    Pad7,
    Pad8,
    Pad9,
    PadEnter,
    PadPlus,
    PadMinus,
    PadMultiply,
    PadDivide,
    PadPeriod,
}

/// Every key, in declaration order: for rebinding screens and parsing.
#[rustfmt::skip]
pub const ALL_KEYS: &[Key] = {
    use Key::*;
    &[
        A, B, C, D, E, F, G, H, I, J, K, L, M,
        N, O, P, Q, R, S, T, U, V, W, X, Y, Z,
        Num0, Num1, Num2, Num3, Num4, Num5, Num6, Num7, Num8, Num9,
        F1, F2, F3, F4, F5, F6, F7, F8, F9, F10, F11, F12,
        Escape, Enter, Tab, Backspace, Space, Delete, Insert,
        Left, Right, Up, Down, Home, End, PageUp, PageDown,
        LeftShift, RightShift, LeftCtrl, RightCtrl, LeftAlt, RightAlt, LeftSuper, RightSuper,
        Minus, Equal, LeftBracket, RightBracket, Backslash, Semicolon, Apostrophe,
        Grave, Comma, Period, Slash, CapsLock,
        Pad0, Pad1, Pad2, Pad3, Pad4, Pad5, Pad6, Pad7, Pad8, Pad9,
        PadEnter, PadPlus, PadMinus, PadMultiply, PadDivide, PadPeriod,
    ]
};

impl Key {
    /// A stable name for saved bindings: the variant's name.
    pub fn name(self) -> String {
        format!("{self:?}")
    }

    /// The key a saved name stands for, ignoring case.
    pub fn from_name(name: &str) -> Option<Key> {
        ALL_KEYS
            .iter()
            .copied()
            .find(|k| k.name().eq_ignore_ascii_case(name))
    }

    /// The key behind a Linux input event code (`KEY_*`), the scancode set
    /// both evdev and Wayland report.
    #[rustfmt::skip]
    pub fn from_evdev(code: u32) -> Option<Key> {
        use Key::*;
        Some(match code {
            1 => Escape,
            2 => Num1, 3 => Num2, 4 => Num3, 5 => Num4, 6 => Num5,
            7 => Num6, 8 => Num7, 9 => Num8, 10 => Num9, 11 => Num0,
            12 => Minus, 13 => Equal, 14 => Backspace, 15 => Tab,
            16 => Q, 17 => W, 18 => E, 19 => R, 20 => T, 21 => Y, 22 => U,
            23 => I, 24 => O, 25 => P, 26 => LeftBracket, 27 => RightBracket,
            28 => Enter, 29 => LeftCtrl,
            30 => A, 31 => S, 32 => D, 33 => F, 34 => G, 35 => H, 36 => J,
            37 => K, 38 => L, 39 => Semicolon, 40 => Apostrophe, 41 => Grave,
            42 => LeftShift, 43 => Backslash,
            44 => Z, 45 => X, 46 => C, 47 => V, 48 => B, 49 => N, 50 => M,
            51 => Comma, 52 => Period, 53 => Slash, 54 => RightShift,
            55 => PadMultiply, 56 => LeftAlt, 57 => Space, 58 => CapsLock,
            59 => F1, 60 => F2, 61 => F3, 62 => F4, 63 => F5,
            64 => F6, 65 => F7, 66 => F8, 67 => F9, 68 => F10,
            71 => Pad7, 72 => Pad8, 73 => Pad9, 74 => PadMinus,
            75 => Pad4, 76 => Pad5, 77 => Pad6, 78 => PadPlus,
            79 => Pad1, 80 => Pad2, 81 => Pad3, 82 => Pad0, 83 => PadPeriod,
            87 => F11, 88 => F12,
            96 => PadEnter, 97 => RightCtrl, 98 => PadDivide, 100 => RightAlt,
            102 => Home, 103 => Up, 104 => PageUp, 105 => Left, 106 => Right,
            107 => End, 108 => Down, 109 => PageDown, 110 => Insert, 111 => Delete,
            125 => LeftSuper, 126 => RightSuper,
            _ => return None,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_round_trip() {
        for &k in ALL_KEYS {
            assert_eq!(Key::from_name(&k.name()), Some(k));
        }
        assert_eq!(Key::from_name("leftshift"), Some(Key::LeftShift));
        assert_eq!(Key::from_name("nope"), None);
    }

    #[test]
    fn evdev_codes() {
        assert_eq!(Key::from_evdev(17), Some(Key::W));
        assert_eq!(Key::from_evdev(105), Some(Key::Left));
        assert_eq!(Key::from_evdev(0), None);
    }
}
