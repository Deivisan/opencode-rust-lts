//! Blended channels round to the nearest byte, with ties rounded up.

/// A color as 8-bit channels (`RGBA.toInts()`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct Rgba {
    pub r: u8,
    pub g: u8,
    pub b: u8,
    pub a: u8,
}

impl Rgba {
    pub const fn new(r: u8, g: u8, b: u8, a: u8) -> Self {
        Self { r, g, b, a }
    }
}

pub fn rgb(r: u8, g: u8, b: u8) -> Rgba {
    Rgba::new(r, g, b, 255)
}

fn byte(value: f64) -> u8 {
    (value.clamp(0.0, 255.0) + 0.5).floor() as u8
}

pub fn blend(from: Rgba, to: Rgba, amount: f64) -> Rgba {
    let mix = |left: u8, right: u8| byte(f64::from(left) + (f64::from(right) - f64::from(left)) * amount);
    Rgba::new(mix(from.r, to.r), mix(from.g, to.g), mix(from.b, to.b), mix(from.a, to.a))
}

/// `count` colors from `from` toward `to`, without either end (`createColorRampTheme`).
pub fn ramp(count: usize, from: Rgba, to: Rgba) -> Vec<Rgba> {
    (0..count).map(|index| blend(from, to, (index + 1) as f64 / (count + 1) as f64)).collect()
}

/// `RGBA.fromValues(r, g, b, alpha)` for a color's channels and a 0..1 alpha.
pub fn with_alpha(color: Rgba, alpha: f64) -> Rgba {
    Rgba::new(color.r, color.g, color.b, byte(alpha * 255.0))
}
