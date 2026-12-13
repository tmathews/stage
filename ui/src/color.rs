//! Colours as the theme names them.

/// A colour as 0xRRGGBBAA, its alpha straight rather than premultiplied.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Color(pub u32);

impl Color {
    pub const WHITE: Color = Color::rgb(0xFFFFFF);
    pub const BLACK: Color = Color::rgb(0x000000);

    /// An opaque colour from 0xRRGGBB.
    pub const fn rgb(rgb: u32) -> Color {
        Color((rgb << 8) | 0xFF)
    }

    /// 0xRRGGBB, as Stage's draws take it.
    pub fn hex(self) -> u32 {
        self.0 >> 8
    }

    /// 0 (clear) to 1 (opaque).
    pub fn alpha(self) -> f32 {
        (self.0 & 0xFF) as f32 / 255.0
    }

    pub fn with_alpha(self, a: f32) -> Color {
        Color((self.0 & !0xFF) | (a.clamp(0.0, 1.0) * 255.0).round() as u32)
    }

    fn channels(self) -> [u8; 4] {
        self.0.to_be_bytes()
    }

    /// Lighter by `steps` in each channel (of 255), or darker when
    /// negative. Bevels and hover states are a few steps either way.
    pub fn shade(self, steps: i32) -> Color {
        let [r, g, b, a] = self.channels();
        let f = |c: u8| (c as i32 + steps).clamp(0, 255) as u8;
        Color(u32::from_be_bytes([f(r), f(g), f(b), a]))
    }

    /// Part way from `self` to `o`: 0 is `self`, 1 is `o`.
    pub fn mix(self, o: Color, t: f32) -> Color {
        let (a, b) = (self.channels(), o.channels());
        let mut out = [0u8; 4];
        for i in 0..4 {
            out[i] = (a[i] as f32 + (b[i] as f32 - a[i] as f32) * t).round() as u8;
        }
        Color(u32::from_be_bytes(out))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shading_clamps_and_keeps_alpha() {
        let c = Color(0x10F0_8080);
        assert_eq!(c.shade(32), Color(0x30FF_A080));
        assert_eq!(c.shade(-32), Color(0x00D0_6080));
        assert_eq!(Color::rgb(0x123456).hex(), 0x123456);
        assert_eq!(Color::WHITE.with_alpha(0.0).alpha(), 0.0);
    }
}
