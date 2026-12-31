//! The color wheel a light's color is picked on, and the colors picked last.

use serde::{Deserialize, Serialize};
use slint::{Image, Rgba8Pixel, SharedPixelBuffer};

/// How many picked colors the app remembers.
pub const RECENT: usize = 6;

/// A color as lights take it: brightness is separate.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Color {
    /// Degrees, 0 to 359.
    pub hue: u16,
    /// Percent; 0 is white.
    pub saturation: u16,
}

impl Color {
    /// The color at a place on the wheel, in whole degrees and percent.
    pub fn new(hue: f64, saturation: f64) -> Color {
        Color { hue: hue.rem_euclid(360.0).round() as u16 % 360, saturation: saturation.clamp(0.0, 100.0).round() as u16 }
    }

    /// Too near on the wheel to tell apart as two swatches.
    fn looks_like(self, other: Color) -> bool {
        let at = |c: Color| {
            let (sin, cos) = f64::from(c.hue).to_radians().sin_cos();
            (sin * f64::from(c.saturation), cos * f64::from(c.saturation))
        };
        let ((ax, ay), (bx, by)) = (at(self), at(other));
        (ax - bx).hypot(ay - by) < 6.0
    }
}

/// Put `color` first. It replaces one that looks the same, so finding a shade
/// with a few taps close together doesn't push the others out.
pub fn remember(recent: &mut Vec<Color>, color: Color) {
    recent.retain(|c| !c.looks_like(color));
    recent.insert(0, color);
    recent.truncate(RECENT);
}

/// Every hue around the circle, red at the top and on clockwise, from white
/// in the middle to full color at the edge. `size` pixels wide and high.
pub fn wheel(size: u32) -> Image {
    let mut buffer = SharedPixelBuffer::<Rgba8Pixel>::new(size, size);
    let radius = size as f32 / 2.0;
    for (i, pixel) in buffer.make_mut_slice().iter_mut().enumerate() {
        let x = (i as u32 % size) as f32 + 0.5 - radius;
        let y = (i as u32 / size) as f32 + 0.5 - radius;
        let from_center = x.hypot(y);
        let (r, g, b) = rgb(x.atan2(-y).to_degrees().rem_euclid(360.0), (from_center / radius).min(1.0));
        // A soft edge, one pixel wide.
        let alpha = (radius - from_center).clamp(0.0, 1.0);
        *pixel = Rgba8Pixel { r, g, b, a: (alpha * 255.0).round() as u8 };
    }
    Image::from_rgba8(buffer)
}

/// Full brightness; `hue` in degrees, `saturation` 0 to 1.
fn rgb(hue: f32, saturation: f32) -> (u8, u8, u8) {
    let channel = |offset: f32| {
        let k = (offset + hue / 60.0) % 6.0;
        ((1.0 - saturation * k.min(4.0 - k).clamp(0.0, 1.0)) * 255.0).round() as u8
    };
    (channel(5.0), channel(3.0), channel(1.0))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_wheel_has_every_hue_around_white() {
        assert_eq!(rgb(0.0, 1.0), (255, 0, 0));
        assert_eq!(rgb(60.0, 1.0), (255, 255, 0));
        assert_eq!(rgb(120.0, 1.0), (0, 255, 0));
        assert_eq!(rgb(240.0, 1.0), (0, 0, 255));
        assert_eq!(rgb(240.0, 0.0), (255, 255, 255));

        let wheel = wheel(101).to_rgba8().unwrap();
        let at = |x: usize, y: usize| wheel.as_slice()[y * 101 + x];
        assert_eq!(at(0, 0).a, 0, "nothing outside the circle");
        let (middle, top, right) = (at(50, 50), at(50, 2), at(98, 50));
        assert!(middle.r > 250 && middle.g > 250 && middle.b > 250);
        assert!(top.r == 255 && top.g < 20 && top.b < 20, "red at the top: {top:?}");
        // 90 degrees: between yellow and green.
        assert!(right.g == 255 && right.b < 20 && (120..=140).contains(&right.r), "clockwise: {right:?}");
    }

    #[test]
    fn the_last_six_colors_are_kept_newest_first() {
        let mut recent = Vec::new();
        for hue in [0, 50, 100, 150, 200, 250, 300] {
            remember(&mut recent, Color { hue, saturation: 100 });
        }
        let hues = |r: &[Color]| r.iter().map(|c| c.hue).collect::<Vec<_>>();
        assert_eq!(hues(&recent), [300, 250, 200, 150, 100, 50]);
        // Picked again: moves to the front, once.
        remember(&mut recent, Color { hue: 150, saturation: 100 });
        assert_eq!(hues(&recent), [150, 300, 250, 200, 100, 50]);
        // A hair beside it: the same swatch, now with the new shade.
        remember(&mut recent, Color { hue: 152, saturation: 99 });
        assert_eq!(hues(&recent), [152, 300, 250, 200, 100, 50]);
        // Near white every hue looks alike.
        remember(&mut recent, Color { hue: 10, saturation: 2 });
        remember(&mut recent, Color { hue: 190, saturation: 1 });
        assert_eq!(hues(&recent), [190, 152, 300, 250, 200, 100]);
    }

    #[test]
    fn a_place_on_the_wheel_becomes_whole_numbers() {
        assert_eq!(Color::new(359.7, 99.6), Color { hue: 0, saturation: 100 });
        assert_eq!(Color::new(-90.0, 120.0), Color { hue: 270, saturation: 100 });
    }
}
