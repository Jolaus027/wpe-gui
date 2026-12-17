//! Color values: what wallpapers store, and what the color picker works with.

use slint::Color;

/// A color property's value: three numbers from 0 to 1. Black if it isn't one.
pub fn parse_rgb(value: &str) -> Color {
    let parts: Vec<f32> = value.split_whitespace().take(3).filter_map(|x| x.parse::<f32>().ok()).collect();
    if parts.len() == 3 && value.split_whitespace().take(3).count() == 3 {
        let c = |x: f32| (x.clamp(0.0, 1.0) * 255.0).round() as u8;
        Color::from_rgb_u8(c(parts[0]), c(parts[1]), c(parts[2]))
    } else {
        Color::from_rgb_u8(0, 0, 0)
    }
}

pub fn hex_of(r: u8, g: u8, b: u8) -> String {
    format!("#{r:02x}{g:02x}{b:02x}")
}

/// Hue in degrees, saturation and value from 0 to 1.
pub fn rgb_to_hsv(r: u8, g: u8, b: u8) -> (f32, f32, f32) {
    let (r, g, b) = (r as f32 / 255.0, g as f32 / 255.0, b as f32 / 255.0);
    let max = r.max(g).max(b);
    let min = r.min(g).min(b);
    let d = max - min;
    let h = if d == 0.0 {
        0.0
    } else if max == r {
        60.0 * (((g - b) / d).rem_euclid(6.0))
    } else if max == g {
        60.0 * ((b - r) / d + 2.0)
    } else {
        60.0 * ((r - g) / d + 4.0)
    };
    (h, if max == 0.0 { 0.0 } else { d / max }, max)
}

pub fn hsv_to_rgb(h: f32, s: f32, v: f32) -> (u8, u8, u8) {
    let h = h.rem_euclid(360.0) / 60.0;
    let c = v * s;
    let x = c * (1.0 - (h % 2.0 - 1.0).abs());
    let (r, g, b) = match h as i32 {
        0 => (c, x, 0.0),
        1 => (x, c, 0.0),
        2 => (0.0, c, x),
        3 => (0.0, x, c),
        4 => (x, 0.0, c),
        _ => (c, 0.0, x),
    };
    let m = v - c;
    let to = |x: f32| ((x + m).clamp(0.0, 1.0) * 255.0).round() as u8;
    (to(r), to(g), to(b))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hsv_roundtrip() {
        for (r, g, b) in [(237u8, 13u8, 177u8), (0, 0, 0), (255, 255, 255), (12, 200, 90), (255, 0, 0)] {
            let (h, s, v) = rgb_to_hsv(r, g, b);
            assert_eq!(hsv_to_rgb(h, s, v), (r, g, b));
        }
    }

    #[test]
    fn rgb_parse() {
        assert_eq!(parse_rgb("1 0 0.5"), Color::from_rgb_u8(255, 0, 128));
        assert_eq!(parse_rgb("bad"), Color::from_rgb_u8(0, 0, 0));
    }
}
