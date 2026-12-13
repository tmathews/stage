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

    /// Hue in degrees (0 to 360), saturation and value (0 to 1).
    pub fn to_hsv(self) -> [f32; 3] {
        let [r, g, b, _] = self.channels().map(|c| c as f32 / 255.0);
        let max = r.max(g).max(b);
        let d = max - r.min(g).min(b);
        let h = if d == 0.0 {
            0.0
        } else if max == r {
            60.0 * ((g - b) / d).rem_euclid(6.0)
        } else if max == g {
            60.0 * ((b - r) / d + 2.0)
        } else {
            60.0 * ((r - g) / d + 4.0)
        };
        let s = if max == 0.0 { 0.0 } else { d / max };
        [h, s, max]
    }

    /// A colour from hue in degrees, saturation and value, with `alpha`.
    pub fn from_hsv([h, s, v]: [f32; 3], alpha: f32) -> Color {
        let (s, v) = (s.clamp(0.0, 1.0), v.clamp(0.0, 1.0));
        let h = h.rem_euclid(360.0) / 60.0;
        let c = v * s;
        let x = c * (1.0 - (h % 2.0 - 1.0).abs());
        let (r, g, b) = match h as u32 {
            0 => (c, x, 0.0),
            1 => (x, c, 0.0),
            2 => (0.0, c, x),
            3 => (0.0, x, c),
            4 => (x, 0.0, c),
            _ => (c, 0.0, x),
        };
        let m = v - c;
        let byte = |f: f32| ((f + m) * 255.0).round().clamp(0.0, 255.0) as u8;
        let a = (alpha.clamp(0.0, 1.0) * 255.0).round() as u8;
        Color(u32::from_be_bytes([byte(r), byte(g), byte(b), a]))
    }

    /// As `#RRGGBB`, as people type colours.
    pub fn to_hex(self) -> String {
        format!("#{:06X}", self.hex())
    }

    /// `#RRGGBB` or `RRGGBB`, keeping `alpha`.
    pub fn parse_hex(s: &str, alpha: f32) -> Option<Color> {
        let s = s.trim().trim_start_matches('#');
        if s.len() != 6 {
            return None;
        }
        let rgb = u32::from_str_radix(s, 16).ok()?;
        Some(Color::rgb(rgb).with_alpha(alpha))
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

    #[test]
    fn hsv_and_hex_round_trip() {
        for rgb in [0xFF0000, 0x00FF00, 0x0000FF, 0x4B7FD1, 0x808080, 0x000000] {
            let c = Color::rgb(rgb);
            assert_eq!(Color::from_hsv(c.to_hsv(), 1.0), c, "{rgb:06X}");
            assert_eq!(Color::parse_hex(&c.to_hex(), 1.0), Some(c));
        }
        assert_eq!(Color::rgb(0x00FF00).to_hsv(), [120.0, 1.0, 1.0]);
        assert_eq!(Color::parse_hex("12345", 1.0), None);
    }
}
