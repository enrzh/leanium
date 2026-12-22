//! Filters and blend modes (Filter Effects 1, Compositing and Blending 1).

use crate::canvas::Pixel;
use crate::geometry::{Color, Point};

/// One function of a CSS `filter` or `backdrop-filter`.
#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Filter {
    /// Gaussian blur with this standard deviation in CSS pixels.
    Blur(f32),
    /// A shadow in the shape of the content, under it.
    DropShadow {
        /// Where it falls.
        offset: Point,
        /// The standard deviation of its blur.
        sigma: f32,
        /// Its colour.
        color: Color,
    },
    /// Multiplies the colours; 1 changes nothing.
    Brightness(f32),
    /// Moves the colours away from middle grey; 1 changes nothing.
    Contrast(f32),
    /// Removes colour; 1 leaves grey.
    Grayscale(f32),
    /// Turns the hue by some degrees.
    HueRotate(f32),
    /// Inverts the colours; 1 does so completely.
    Invert(f32),
    /// Multiplies the alpha.
    Opacity(f32),
    /// Strengthens or weakens the colours; 1 changes nothing.
    Saturate(f32),
    /// Makes brownish; 1 does so completely.
    Sepia(f32),
}

impl Filter {
    /// How far paint may spread, in CSS pixels.
    pub(crate) fn reach(&self) -> f32 {
        // The box filters that stand for the Gaussian end within 3 sigma,
        // give or take their rounding.
        let blur = |s: f32| if s > 0.0 { s * 3.0 + 2.0 } else { 0.0 };
        match *self {
            Filter::Blur(s) => blur(s),
            Filter::DropShadow { offset, sigma, .. } => {
                blur(sigma) + offset.x.abs().max(offset.y.abs())
            }
            _ => 0.0,
        }
    }

    /// What a function that treats every pixel alone does: three rows of
    /// factors for red, green and blue and an offset, and a factor for alpha.
    pub(crate) fn matrix(&self) -> Option<Matrix> {
        let scale = |k: f32, o: f32| [[k, 0.0, 0.0, o], [0.0, k, 0.0, o], [0.0, 0.0, k, o]];
        let positive = |v: f32| v.max(0.0);
        let unit = |v: f32| v.clamp(0.0, 1.0);
        let rgb = match *self {
            Filter::Blur(_) | Filter::DropShadow { .. } => return None,
            Filter::Opacity(a) => {
                return Some(Matrix {
                    rgb: scale(1.0, 0.0),
                    alpha: unit(a),
                })
            }
            Filter::Brightness(k) => scale(positive(k), 0.0),
            Filter::Contrast(k) => scale(positive(k), 0.5 - positive(k) / 2.0),
            Filter::Invert(k) => scale(1.0 - 2.0 * unit(k), unit(k)),
            Filter::Saturate(k) => saturate(positive(k)),
            // The weights for grey are those of `saturate`, but more exact.
            Filter::Grayscale(k) => saturate_with([0.2126, 0.7152, 0.0722], 1.0 - unit(k)),
            Filter::Sepia(k) => {
                const FULL: [[f32; 3]; 3] = [
                    [0.393, 0.769, 0.189],
                    [0.349, 0.686, 0.168],
                    [0.272, 0.534, 0.131],
                ];
                let k = unit(k);
                std::array::from_fn(|i| {
                    let part = |j: usize| f32::from(u8::from(i == j)) * (1.0 - k) + FULL[i][j] * k;
                    [part(0), part(1), part(2), 0.0]
                })
            }
            Filter::HueRotate(degrees) => {
                const COS: [[f32; 3]; 3] = [
                    [0.787, -0.715, -0.072],
                    [-0.213, 0.285, -0.072],
                    [-0.213, -0.715, 0.928],
                ];
                const SIN: [[f32; 3]; 3] = [
                    [-0.213, -0.715, 0.928],
                    [0.143, 0.140, -0.283],
                    [-0.787, 0.715, 0.072],
                ];
                let (sin, cos) = degrees.to_radians().sin_cos();
                std::array::from_fn(|i| {
                    let part = |j: usize| GREY[j] + cos * COS[i][j] + sin * SIN[i][j];
                    [part(0), part(1), part(2), 0.0]
                })
            }
        };
        Some(Matrix { rgb, alpha: 1.0 })
    }
}

/// How much each channel counts for brightness.
const GREY: [f32; 3] = [0.213, 0.715, 0.072];

fn saturate(k: f32) -> [[f32; 4]; 3] {
    saturate_with(GREY, k)
}

fn saturate_with(grey: [f32; 3], k: f32) -> [[f32; 4]; 3] {
    std::array::from_fn(|i| {
        let part = |j: usize| grey[j] * (1.0 - k) + f32::from(u8::from(i == j)) * k;
        [part(0), part(1), part(2), 0.0]
    })
}

/// See [`Filter::matrix`].
pub(crate) struct Matrix {
    rgb: [[f32; 4]; 3],
    alpha: f32,
}

impl Matrix {
    pub fn apply(&self, pixels: &mut [Pixel]) {
        // Neighbours are often the same.
        let mut last = ([0u8; 4], [0u8; 4]);
        for p in pixels {
            if *p != last.0 {
                last = (*p, self.one(*p));
            }
            *p = last.1;
        }
    }

    fn one(&self, p: Pixel) -> Pixel {
        // On premultiplied colours only the offset needs the alpha.
        let a = f32::from(p[3]);
        let v = [p[0], p[1], p[2]].map(f32::from);
        let out = self.rgb.map(|m| {
            let c = m[0] * v[0] + m[1] * v[1] + m[2] * v[2] + m[3] * a;
            (c.clamp(0.0, a) * self.alpha).round() as u8
        });
        [out[0], out[1], out[2], (a * self.alpha).round() as u8]
    }
}

/// CSS `mix-blend-mode`.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
#[allow(missing_docs)]
pub enum BlendMode {
    #[default]
    Normal,
    Multiply,
    Screen,
    Overlay,
    Darken,
    Lighten,
    ColorDodge,
    ColorBurn,
    HardLight,
    SoftLight,
    Difference,
    Exclusion,
    Hue,
    Saturation,
    Color,
    Luminosity,
    PlusDarker,
    PlusLighter,
}

type Rgb = [f32; 3];

fn brightness(c: Rgb) -> f32 {
    0.3 * c[0] + 0.59 * c[1] + 0.11 * c[2]
}

fn range(c: Rgb) -> f32 {
    c[0].max(c[1]).max(c[2]) - c[0].min(c[1]).min(c[2])
}

/// `c` with the brightness `l`, kept within the displayable colours.
fn with_brightness(c: Rgb, l: f32) -> Rgb {
    let d = l - brightness(c);
    let c = c.map(|v| v + d);
    let (low, high) = (c[0].min(c[1]).min(c[2]), c[0].max(c[1]).max(c[2]));
    let c = match low < 0.0 {
        true => c.map(|v| l + (v - l) * l / (l - low)),
        false => c,
    };
    match high > 1.0 {
        true => c.map(|v| l + (v - l) * (1.0 - l) / (high - l)),
        false => c,
    }
}

/// `c` with its channels spread over `s`.
fn with_range(c: Rgb, s: f32) -> Rgb {
    let low = c[0].min(c[1]).min(c[2]);
    let all = range(c);
    match all > 0.0 {
        true => c.map(|v| (v - low) * s / all),
        false => [0.0; 3],
    }
}

impl BlendMode {
    /// The mix of the backdrop `b` and the source `s`, both opaque.
    fn mix(self, b: Rgb, s: Rgb) -> Rgb {
        let each = |f: fn(f32, f32) -> f32| std::array::from_fn(|i| f(b[i], s[i]));
        fn hard(b: f32, s: f32) -> f32 {
            match s <= 0.5 {
                true => b * 2.0 * s,
                false => b + (2.0 * s - 1.0) - b * (2.0 * s - 1.0),
            }
        }
        match self {
            Self::Normal | Self::PlusDarker | Self::PlusLighter => s,
            Self::Multiply => each(|b, s| b * s),
            Self::Screen => each(|b, s| b + s - b * s),
            Self::Overlay => each(|b, s| hard(s, b)),
            Self::Darken => each(f32::min),
            Self::Lighten => each(f32::max),
            Self::ColorDodge => each(|b, s| match () {
                _ if b == 0.0 => 0.0,
                _ if s >= 1.0 => 1.0,
                _ => (b / (1.0 - s)).min(1.0),
            }),
            Self::ColorBurn => each(|b, s| match () {
                _ if b >= 1.0 => 1.0,
                _ if s <= 0.0 => 0.0,
                _ => 1.0 - ((1.0 - b) / s).min(1.0),
            }),
            Self::HardLight => each(hard),
            Self::SoftLight => each(|b, s| {
                if s <= 0.5 {
                    return b - (1.0 - 2.0 * s) * b * (1.0 - b);
                }
                let d = match b <= 0.25 {
                    true => ((16.0 * b - 12.0) * b + 4.0) * b,
                    false => b.sqrt(),
                };
                b + (2.0 * s - 1.0) * (d - b)
            }),
            Self::Difference => each(|b, s| (b - s).abs()),
            Self::Exclusion => each(|b, s| b + s - 2.0 * b * s),
            Self::Hue => with_brightness(with_range(s, range(b)), brightness(b)),
            Self::Saturation => with_brightness(with_range(b, range(s)), brightness(b)),
            Self::Color => with_brightness(s, brightness(b)),
            Self::Luminosity => with_brightness(b, brightness(s)),
        }
    }

    /// Composites a premultiplied pixel, scaled by `cover` out of 255.
    pub(crate) fn blend(self, dst: &mut Pixel, src: Pixel, cover: u8) {
        let cover = f32::from(cover) / 255.0;
        let (sa, ba) = (f32::from(src[3]) / 255.0, f32::from(dst[3]) / 255.0);
        if sa * cover == 0.0 {
            return;
        }
        let read = |p: Pixel, a: f32| -> Rgb {
            let v = |i: usize| f32::from(p[i]) / 255.0;
            match a > 0.0 {
                true => [v(0) / a, v(1) / a, v(2) / a].map(|v| v.min(1.0)),
                false => [0.0; 3],
            }
        };
        let (s, b) = (read(src, sa), read(*dst, ba));
        let sa = sa * cover;
        let out = |v: f32| (v.clamp(0.0, 1.0) * 255.0).round() as u8;
        let rgb: Rgb = match self {
            Self::PlusLighter => {
                let a = (sa + ba).min(1.0);
                *dst = std::array::from_fn(|i| match i {
                    3 => out(a),
                    _ => out((s[i] * sa + b[i] * ba).min(a)),
                });
                return;
            }
            Self::PlusDarker => {
                let a = (sa + ba).min(1.0);
                *dst = std::array::from_fn(|i| match i {
                    3 => out(a),
                    _ => out(a - ((1.0 - s[i]) * sa + (1.0 - b[i]) * ba)),
                });
                return;
            }
            _ => self.mix(b, s),
        };
        *dst = std::array::from_fn(|i| match i {
            3 => out(sa + ba - sa * ba),
            _ => out(s[i] * sa * (1.0 - ba) + b[i] * ba * (1.0 - sa) + rgb[i] * sa * ba),
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn over(mode: BlendMode, dst: Pixel, src: Pixel) -> Pixel {
        let mut d = dst;
        mode.blend(&mut d, src, 255);
        d
    }

    #[test]
    fn blend_modes_follow_their_formulas() {
        let (b, s) = ([200, 100, 50, 255], [100, 200, 250, 255]);
        let near = |a: Pixel, b: Pixel| a.iter().zip(b).all(|(a, b)| a.abs_diff(b) <= 1);
        for (mode, want) in [
            (BlendMode::Normal, s),
            (BlendMode::Multiply, [78, 78, 49, 255]),
            (BlendMode::Screen, [222, 222, 251, 255]),
            (BlendMode::Darken, [100, 100, 50, 255]),
            (BlendMode::Lighten, [200, 200, 250, 255]),
            (BlendMode::Difference, [100, 100, 200, 255]),
            (BlendMode::Exclusion, [143, 143, 202, 255]),
            (BlendMode::HardLight, [157, 188, 247, 255]),
            (BlendMode::Overlay, [188, 157, 98, 255]),
            (BlendMode::PlusLighter, [255, 255, 255, 255]),
        ] {
            let got = over(mode, b, s);
            assert!(near(got, want), "{mode:?}: {got:?}");
        }
        // Brightness and colour come from different sides.
        let grey = over(BlendMode::Luminosity, [128, 128, 128, 255], s);
        assert!(grey[0].abs_diff(grey[1]) <= 1 && grey[1].abs_diff(grey[2]) <= 1);
        let kept = over(BlendMode::Color, [128, 128, 128, 255], s);
        let l = |p: Pixel| brightness([p[0], p[1], p[2]].map(f32::from));
        assert!((l(kept) - 128.0).abs() < 2.0, "{kept:?}");
        // Nothing below: the source shows as it is. Nothing above: no change.
        assert_eq!(over(BlendMode::Multiply, [0; 4], s), s);
        assert_eq!(over(BlendMode::Multiply, b, [0; 4]), b);
    }

    #[test]
    fn color_functions_change_nothing_at_their_neutral_value() {
        let px = [10, 100, 40, 200];
        for f in [
            Filter::Brightness(1.0),
            Filter::Contrast(1.0),
            Filter::Grayscale(0.0),
            Filter::HueRotate(0.0),
            Filter::Invert(0.0),
            Filter::Opacity(1.0),
            Filter::Saturate(1.0),
            Filter::Sepia(0.0),
        ] {
            let mut p = [px];
            f.matrix().unwrap().apply(&mut p);
            let ok = p[0].iter().zip(px).all(|(a, b)| a.abs_diff(b) <= 1);
            assert!(ok, "{f:?}: {p:?}");
        }
    }
}
