//! Colours: the spaces of CSS Color 4 and 5, `color-mix()` and colours made of
//! others. Styles and painting have [`Rgba`]; what scripts read keeps the
//! space and the precision, in an [`Exact`].

use std::hash::{Hash, Hasher};

use cssparser::color::{parse_hash_color, parse_named_color};
use cssparser::{ParseError, Parser, Token};

use crate::calc;
use crate::parse::{angle, err, finite, ident, number, try_ident, try_word, Cx, Env, Res};
use crate::properties::{ComputedStyle, PropertyId, Value};
use crate::serialize;
use crate::values::{Color, Field, List, Rgba};

/// Colours in colours in colours.
const MAX_DEPTH: u32 = 32;
/// Colours in one `color-mix()`.
const MAX_MIXED: usize = 64;

type Vec3 = [f64; 3];
type Matrix = [Vec3; 3];

/// Where three numbers mean a colour.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Space {
    /// sRGB. Of 0 to 1, like the next ones.
    Rgb,
    Linear,
    P3,
    LinearP3,
    A98,
    ProPhoto,
    Rec2020,
    XyzD50,
    Xyz,
    Lab,
    Oklab,
    Lch,
    Oklch,
    /// The shares are of 0 to 1.
    Hsl,
    Hwb,
}

/// What a component is, to find the one like it in another space.
#[derive(Clone, Copy, PartialEq)]
enum Like {
    Red,
    Green,
    Blue,
    Light,
    Chroma,
    Hue,
    A,
    B,
    White,
    Black,
}

/// A colour as it was written or computed.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct Exact {
    space: Space,
    c: Vec3,
    alpha: f64,
    /// One bit for each component that is `none`, the last for alpha. They
    /// are 0 in the numbers.
    none: u8,
    /// Written as in CSS Color 3, which only knows 8 bits.
    legacy: bool,
}

const NO_ALPHA: u8 = 8;

/// The origin colour of a relative one: its channels by name, then its alpha.
#[derive(Clone, Copy)]
pub(crate) struct Channels {
    names: [&'static str; 3],
    values: Vec3,
    alpha: f64,
    none: u8,
}

impl Channels {
    /// The number a channel name stands for.
    pub fn get(&self, name: &str) -> Option<f32> {
        Some(self.of(name)?.0 as f32)
    }

    /// With whether it is `none`.
    fn of(&self, name: &str) -> Option<(f64, bool)> {
        let is = |k: &str| name.eq_ignore_ascii_case(k);
        if is("alpha") {
            return Some((self.alpha, self.none & NO_ALPHA != 0));
        }
        let i = self.names.iter().position(|n| !n.is_empty() && is(n))?;
        Some((self.values[i], self.none & 1 << i != 0))
    }
}

// ----- spaces -----

const RGB_TO_XYZ: Matrix = [
    [506752.0 / 1228815.0, 87881.0 / 245763.0, 12673.0 / 70218.0],
    [87098.0 / 409605.0, 175762.0 / 245763.0, 12673.0 / 175545.0],
    [7918.0 / 409605.0, 87881.0 / 737289.0, 1001167.0 / 1053270.0],
];
const P3_TO_XYZ: Matrix = [
    [
        608311.0 / 1250200.0,
        189793.0 / 714400.0,
        198249.0 / 1000160.0,
    ],
    [
        35783.0 / 156275.0,
        247089.0 / 357200.0,
        198249.0 / 2500400.0,
    ],
    [0.0, 32229.0 / 714400.0, 5220557.0 / 5000800.0],
];
const A98_TO_XYZ: Matrix = [
    [
        573536.0 / 994567.0,
        263643.0 / 1420810.0,
        187206.0 / 994567.0,
    ],
    [
        591459.0 / 1989134.0,
        6239551.0 / 9945670.0,
        374412.0 / 4972835.0,
    ],
    [
        53769.0 / 1989134.0,
        351524.0 / 4972835.0,
        4929758.0 / 4972835.0,
    ],
];
const REC2020_TO_XYZ: Matrix = [
    [
        63426534.0 / 99577255.0,
        20160776.0 / 139408157.0,
        47086771.0 / 278816314.0,
    ],
    [
        26158966.0 / 99577255.0,
        472592308.0 / 697040785.0,
        8267143.0 / 139408157.0,
    ],
    [0.0, 19567812.0 / 697040785.0, 295819943.0 / 278816314.0],
];
const PROPHOTO_TO_D50: Matrix = [
    [
        0.797_766_644_900_642_3,
        0.135_181_297_400_533_08,
        0.031_347_734_128_392_2,
    ],
    [
        0.288_074_828_819_401_3,
        0.711_835_234_241_873,
        0.000_089_936_938_725_64,
    ],
    [0.0, 0.0, 0.825_104_602_510_460_2],
];
const D65_TO_D50: Matrix = [
    [
        1.047_929_792_544_996_9,
        0.022_946_870_601_609_652,
        -0.050_192_266_289_205_24,
    ],
    [
        0.029_627_808_770_055_99,
        0.990_434_426_753_879_9,
        -0.017_073_799_063_418_826,
    ],
    [
        -0.009_243_040_646_204_504,
        0.015_055_191_490_298_152,
        0.751_874_281_428_137_1,
    ],
];
const XYZ_TO_LMS: Matrix = [
    [
        0.819_022_437_996_703,
        0.361_906_260_052_890_4,
        -0.128_873_781_520_987_9,
    ],
    [
        0.032_983_653_932_388_5,
        0.929_286_861_586_343_4,
        0.036_144_666_350_642_4,
    ],
    [
        0.048_177_189_359_624_2,
        0.264_239_531_752_730_8,
        0.633_547_828_469_430_9,
    ],
];
const LMS_TO_OKLAB: Matrix = [
    [
        0.210_454_268_309_314,
        0.793_617_774_702_305_4,
        -0.004_072_043_011_619_3,
    ],
    [
        1.977_998_532_431_168_4,
        -2.428_592_242_048_58,
        0.450_593_709_617_411,
    ],
    [
        0.025_904_042_465_547_8,
        0.782_771_712_457_529_6,
        -0.808_675_754_923_077_4,
    ],
];
const WHITE_D50: Vec3 = [0.3457 / 0.3585, 1.0, (1.0 - 0.3457 - 0.3585) / 0.3585];

fn mul(m: &Matrix, v: Vec3) -> Vec3 {
    m.map(|r| r[0] * v[0] + r[1] * v[1] + r[2] * v[2])
}

/// Solves `m * x = v` by Cramer's rule; the matrices above are regular.
fn unmul(m: &Matrix, v: Vec3) -> Vec3 {
    let det = |m: &Matrix| {
        m[0][0] * (m[1][1] * m[2][2] - m[1][2] * m[2][1])
            - m[0][1] * (m[1][0] * m[2][2] - m[1][2] * m[2][0])
            + m[0][2] * (m[1][0] * m[2][1] - m[1][1] * m[2][0])
    };
    let d = det(m);
    [0, 1, 2].map(|column| {
        let mut n = *m;
        for row in 0..3 {
            n[row][column] = v[row];
        }
        det(&n) / d
    })
}

/// Linear light to sRGB, the same below zero.
fn gamma(v: f64) -> f64 {
    let a = v.abs();
    let out = match a <= 0.003_130_8 {
        true => 12.92 * a,
        false => 1.055 * a.powf(1.0 / 2.4) - 0.055,
    };
    out.copysign(v)
}

/// sRGB to linear light.
fn ungamma(v: f64) -> f64 {
    let a = v.abs();
    let out = match a <= 0.040_45 {
        true => a / 12.92,
        false => ((a + 0.055) / 1.055).powf(2.4),
    };
    out.copysign(v)
}

fn hsl(h: f64, s: f64, l: f64) -> Vec3 {
    let h = h.rem_euclid(360.0) / 30.0;
    let a = s * l.min(1.0 - l);
    [0.0, 8.0, 4.0].map(|n| {
        let k = (n + h) % 12.0;
        l - a * (k - 3.0).min(9.0 - k).clamp(-1.0, 1.0)
    })
}

fn hwb(h: f64, w: f64, b: f64) -> Vec3 {
    if w + b >= 1.0 {
        return [w / (w + b); 3];
    }
    hsl(h, 1.0, 0.5).map(|c| c * (1.0 - w - b) + w)
}

/// The hue and the greatest and the least of the three.
fn hue_of([r, g, b]: Vec3) -> (f64, f64, f64) {
    let (max, min) = (r.max(g).max(b), r.min(g).min(b));
    let range = max - min;
    let hue = match () {
        _ if range <= 0.0 => 0.0,
        _ if max == r => 60.0 * (g - b) / range,
        _ if max == g => 60.0 * (b - r) / range + 120.0,
        _ => 60.0 * (r - g) / range + 240.0,
    };
    (hue.rem_euclid(360.0), max, min)
}

fn polar([l, a, b]: Vec3) -> Vec3 {
    [l, a.hypot(b), b.atan2(a).to_degrees().rem_euclid(360.0)]
}

fn unpolar([l, c, h]: Vec3) -> Vec3 {
    let (sin, cos) = h.to_radians().sin_cos();
    [l, c * cos, c * sin]
}

/// Less than what makes a difference.
const NOISE: f64 = 1e-9;

impl Space {
    /// The spaces of `color()`.
    fn of_color(name: &str) -> Option<Space> {
        let is = |k: &str| name.eq_ignore_ascii_case(k);
        Some(match () {
            _ if is("srgb") => Space::Rgb,
            _ if is("srgb-linear") => Space::Linear,
            _ if is("display-p3") => Space::P3,
            _ if is("display-p3-linear") => Space::LinearP3,
            _ if is("a98-rgb") => Space::A98,
            _ if is("prophoto-rgb") => Space::ProPhoto,
            _ if is("rec2020") => Space::Rec2020,
            _ if is("xyz") || is("xyz-d65") => Space::Xyz,
            _ if is("xyz-d50") => Space::XyzD50,
            _ => return None,
        })
    }

    /// The spaces that are functions themselves.
    fn of_function(name: &str) -> Option<Space> {
        let is = |k: &str| name.eq_ignore_ascii_case(k);
        Some(match () {
            _ if is("rgb") || is("rgba") => Space::Rgb,
            _ if is("hsl") || is("hsla") => Space::Hsl,
            _ if is("hwb") => Space::Hwb,
            _ if is("lab") => Space::Lab,
            _ if is("lch") => Space::Lch,
            _ if is("oklab") => Space::Oklab,
            _ if is("oklch") => Space::Oklch,
            _ => return None,
        })
    }

    /// The spaces to mix in.
    fn of_mix(name: &str) -> Option<Space> {
        match name.to_ascii_lowercase().as_str() {
            "rgb" | "rgba" | "hsla" => None,
            n => Space::of_color(n).or_else(|| Space::of_function(n)),
        }
    }

    fn name(self) -> &'static str {
        match self {
            Space::Rgb => "srgb",
            Space::Linear => "srgb-linear",
            Space::P3 => "display-p3",
            Space::LinearP3 => "display-p3-linear",
            Space::A98 => "a98-rgb",
            Space::ProPhoto => "prophoto-rgb",
            Space::Rec2020 => "rec2020",
            Space::XyzD50 => "xyz-d50",
            Space::Xyz => "xyz-d65",
            Space::Lab => "lab",
            Space::Oklab => "oklab",
            Space::Lch => "lch",
            Space::Oklch => "oklch",
            Space::Hsl => "hsl",
            Space::Hwb => "hwb",
        }
    }

    /// Position of the hue among the components.
    fn hue(self) -> Option<usize> {
        match self {
            Space::Hsl | Space::Hwb => Some(0),
            Space::Lch | Space::Oklch => Some(2),
            _ => None,
        }
    }

    fn parts(self) -> [Like; 3] {
        use Like::*;
        match self {
            Space::Lab | Space::Oklab => [Light, A, B],
            Space::Lch | Space::Oklch => [Light, Chroma, Hue],
            Space::Hsl => [Hue, Chroma, Light],
            Space::Hwb => [Hue, White, Black],
            _ => [Red, Green, Blue],
        }
    }

    /// Whether it is sRGB in other words.
    fn is_rgb(self) -> bool {
        matches!(self, Space::Rgb | Space::Hsl | Space::Hwb)
    }

    /// To sRGB, only for [`is_rgb`](Self::is_rgb).
    fn to_rgb(self, c: Vec3) -> Vec3 {
        match self {
            Space::Hsl => hsl(c[0], c[1], c[2]),
            Space::Hwb => hwb(c[0], c[1], c[2]),
            _ => c,
        }
    }

    /// The other way round.
    fn from_rgb(self, c: Vec3) -> Vec3 {
        let (mut hue, max, min) = hue_of(c);
        match self {
            Space::Hsl => {
                let l = (max + min) / 2.0;
                let room = l.min(1.0 - l);
                let mut s = match room != 0.0 && max - min > 1e-6 {
                    true => (max - l) / room,
                    false => 0.0,
                };
                if s < 0.0 {
                    // Brighter than white or darker than black.
                    hue = (hue + 180.0) % 360.0;
                    s = -s;
                }
                [hue, s, l]
            }
            Space::Hwb => [hue, min, 1.0 - max],
            _ => c,
        }
    }

    fn to_xyz(self, c: Vec3) -> Vec3 {
        let from_d50 = |c| unmul(&D65_TO_D50, c);
        let power = |e: f64| c.map(|v: f64| v.abs().powf(e).copysign(v));
        match self {
            Space::Rgb | Space::Hsl | Space::Hwb => mul(&RGB_TO_XYZ, self.to_rgb(c).map(ungamma)),
            Space::Linear => mul(&RGB_TO_XYZ, c),
            Space::P3 => mul(&P3_TO_XYZ, c.map(ungamma)),
            Space::LinearP3 => mul(&P3_TO_XYZ, c),
            Space::A98 => mul(&A98_TO_XYZ, power(563.0 / 256.0)),
            Space::Rec2020 => mul(&REC2020_TO_XYZ, power(2.4)),
            Space::ProPhoto => {
                let light = c.map(|v| match v.abs() <= 16.0 / 512.0 {
                    true => v / 16.0,
                    false => v.abs().powf(1.8).copysign(v),
                });
                from_d50(mul(&PROPHOTO_TO_D50, light))
            }
            Space::XyzD50 => from_d50(c),
            Space::Xyz => c,
            Space::Lab => {
                let y = (c[0] + 16.0) / 116.0;
                let f = [c[1] / 500.0 + y, y, y - c[2] / 200.0];
                let light = f.map(|t| match t > 6.0 / 29.0 {
                    true => t * t * t,
                    false => (116.0 * t - 16.0) * 27.0 / 24389.0,
                });
                from_d50([0, 1, 2].map(|i| light[i] * WHITE_D50[i]))
            }
            Space::Oklab => unmul(&XYZ_TO_LMS, unmul(&LMS_TO_OKLAB, c).map(|v| v * v * v)),
            Space::Lch => Space::Lab.to_xyz(unpolar(c)),
            Space::Oklch => Space::Oklab.to_xyz(unpolar(c)),
        }
    }

    fn from_xyz(self, c: Vec3) -> Vec3 {
        let to_d50 = |c| mul(&D65_TO_D50, c);
        let root = |c: Vec3, e: f64| c.map(|v: f64| v.abs().powf(1.0 / e).copysign(v));
        match self {
            Space::Rgb | Space::Hsl | Space::Hwb => self.from_rgb(unmul(&RGB_TO_XYZ, c).map(gamma)),
            Space::Linear => unmul(&RGB_TO_XYZ, c),
            Space::P3 => unmul(&P3_TO_XYZ, c).map(gamma),
            Space::LinearP3 => unmul(&P3_TO_XYZ, c),
            Space::A98 => root(unmul(&A98_TO_XYZ, c), 563.0 / 256.0),
            Space::Rec2020 => root(unmul(&REC2020_TO_XYZ, c), 2.4),
            Space::ProPhoto => {
                unmul(&PROPHOTO_TO_D50, to_d50(c)).map(|v| match v.abs() < 1.0 / 512.0 {
                    true => v * 16.0,
                    false => v.abs().powf(1.0 / 1.8).copysign(v),
                })
            }
            Space::XyzD50 => to_d50(c),
            Space::Xyz => c,
            Space::Lab => {
                let c = to_d50(c);
                let [x, y, z] = [0, 1, 2].map(|i| {
                    let t = c[i] / WHITE_D50[i];
                    match t > 216.0 / 24389.0 {
                        true => t.cbrt(),
                        false => (t * 24389.0 / 27.0 + 16.0) / 116.0,
                    }
                });
                [116.0 * y - 16.0, 500.0 * (x - y), 200.0 * (y - z)]
            }
            Space::Oklab => mul(&LMS_TO_OKLAB, mul(&XYZ_TO_LMS, c).map(f64::cbrt)),
            Space::Lch => polar(Space::Lab.from_xyz(c)),
            Space::Oklch => polar(Space::Oklab.from_xyz(c)),
        }
    }

    fn convert(self, to: Space, c: Vec3) -> Vec3 {
        match (self, to) {
            _ if self == to => c,
            _ if self.is_rgb() && to.is_rgb() => to.from_rgb(self.to_rgb(c)),
            (Space::Lab, Space::Lch) | (Space::Oklab, Space::Oklch) => polar(c),
            (Space::Lch, Space::Lab) | (Space::Oklch, Space::Oklab) => unpolar(c),
            _ => to.from_xyz(self.to_xyz(c)),
        }
    }

    /// Whether the hue of a colour that came from another space means nothing.
    fn is_grey(self, c: Vec3) -> bool {
        match self {
            Space::Lch => c[1] <= 0.0015 + NOISE,
            Space::Oklch => c[1] <= 0.000_004 + NOISE,
            Space::Hsl => c[1] <= 0.000_01 + 1e-7,
            Space::Hwb => c[1] + c[2] >= 0.999_99 - 1e-7,
            _ => false,
        }
    }
}

// ----- colours -----

fn unit_to_u8(v: f32) -> u8 {
    (v.clamp(0.0, 1.0) * 255.0).round() as u8
}

fn rgba(c: [f32; 3], alpha: f32) -> Rgba {
    let [r, g, b, a] = [c[0], c[1], c[2], alpha].map(unit_to_u8);
    Rgba { r, g, b, a }
}

/// A colour to mix in Oklab.
pub(crate) fn to_oklab(c: Rgba) -> [f32; 3] {
    Exact::of(c).to(Space::Oklab).c.map(|v| v as f32)
}

/// The colour for components in Oklab.
pub(crate) fn from_oklab(c: [f32; 3], alpha: f32) -> Rgba {
    let c = Space::Oklab.convert(Space::Rgb, c.map(f64::from));
    rgba(c.map(|v| v as f32), alpha)
}

impl Exact {
    fn kept(&self, id: PropertyId, rgba: Rgba) -> ExactColor {
        ExactColor {
            id,
            space: self.space,
            none: self.none,
            c: self.c.map(|v| v as f32),
            alpha: self.alpha as f32,
            rgba,
        }
    }

    pub fn of(c: Rgba) -> Exact {
        Exact {
            space: Space::Rgb,
            c: [c.r, c.g, c.b].map(|v| f64::from(v) / 255.0),
            alpha: f64::from(c.a) / 255.0,
            none: 0,
            legacy: true,
        }
    }

    /// Whether it is one of the colours that only have 8 bits.
    pub fn is_legacy(&self) -> bool {
        self.legacy && self.none == 0
    }

    /// What is painted. What sRGB does not have is cut off channel by
    /// channel, as on other browsers with such a screen.
    pub fn rgba(&self) -> Rgba {
        let c = self.space.convert(Space::Rgb, self.c);
        rgba(c.map(|v| v as f32), self.alpha as f32)
    }

    /// The same colour in another space. Components that are missing are so
    /// there too, and so is the hue of a grey.
    fn to(self, space: Space) -> Exact {
        if self.space == space {
            return self;
        }
        use Like::*;
        let is_none = |i: usize| self.none & 1 << i != 0;
        let mut c = self.space.convert(space, self.c);
        let (from, to) = (self.space.parts(), space.parts());
        let mut none = self.none & NO_ALPHA;
        for (i, part) in to.iter().enumerate() {
            let like = from.iter().position(|p| p == part);
            none |= u8::from(like.is_some_and(is_none)) << i;
        }
        // Two that mean the same together.
        for (a, b) in [([Chroma, Hue], [A, B]), ([White, Black], [Chroma, Light])] {
            for (a, b) in [(a, b), (b, a)] {
                let has = |set: &[Like; 3], two: [Like; 2]| two.iter().all(|p| set.contains(p));
                let missing = (0..3).filter(|i| a.contains(&from[*i])).all(is_none);
                if has(&from, a) && has(&to, b) && missing {
                    (0..3)
                        .filter(|i| b.contains(&to[*i]))
                        .for_each(|i| none |= 1 << i);
                }
            }
        }
        if self.none & 7 == 7 {
            none |= 7;
        }
        if let Some(h) = space.hue() {
            if self.space.is_grey(self.c) || space.is_grey(c) {
                none |= 1 << h;
                if space != Space::Hwb {
                    c[1] = 0.0;
                }
            }
        }
        let mut out = Exact {
            space,
            c,
            none,
            legacy: false,
            ..self
        };
        out.clear();
        out
    }

    /// Makes what is missing zero.
    fn clear(&mut self) {
        for i in 0..3 {
            if self.none & 1 << i != 0 || !self.c[i].is_finite() {
                self.c[i] = 0.0;
            }
        }
    }

    /// As scripts see it computed.
    pub fn text(&self) -> String {
        if self.is_legacy() {
            return serialize::color(self.rgba());
        }
        let own = matches!(self.space, Space::Hsl | Space::Hwb);
        if own && self.none == 0 {
            let c = self.space.convert(Space::Rgb, self.c);
            return Exact {
                space: Space::Rgb,
                c,
                legacy: false,
                ..*self
            }
            .text();
        }
        let is_none = |i: usize| self.none & 1 << i != 0;
        let part = |i: usize| match () {
            _ if is_none(i) => "none".into(),
            _ if own && i > 0 => decimal(self.c[i] * 100.0) + "%",
            _ if self.space.hue() == Some(i) => decimal(self.c[i].rem_euclid(360.0)),
            _ => decimal(self.c[i]),
        };
        let parts = [part(0), part(1), part(2)].join(" ");
        let alpha = match () {
            _ if is_none(3) => " / none".into(),
            _ if self.alpha < 1.0 => format!(" / {}", decimal(self.alpha)),
            _ => String::new(),
        };
        let name = self.space.name();
        match self.space {
            _ if own => format!("{name}({parts}{alpha})"),
            Space::Lab | Space::Oklab | Space::Lch | Space::Oklch => {
                format!("{name}({parts}{alpha})")
            }
            _ => format!("color({name} {parts}{alpha})"),
        }
    }
}

fn decimal(v: f64) -> String {
    let v = (v * 1e6).round() / 1e6;
    // Nobody needs more than six digits that mean something.
    let digits = match v.abs() {
        a if a >= 1.0 => (5 - a.log10().floor().min(5.0) as i32).max(0),
        _ => 6,
    };
    let by = 10_f64.powi(digits);
    ((v * by).round() / by + 0.0).to_string()
}

// ----- parsing -----

/// Parses a colour. Those that are not written as in CSS Color 3 are also
/// kept in `cx.exact`.
pub(crate) fn color(input: &mut Parser, cx: &Cx) -> Res<Color> {
    // Nearly all of them; there is nothing to convert.
    let start = input.state();
    let plain = match input.next()? {
        Token::Hash(h) | Token::IDHash(h) => hash_rgba(h).map(Color::Rgba),
        Token::Ident(name) => named_color(name, cx),
        _ => None,
    };
    if let Some(c) = plain {
        return Ok(c);
    }
    input.reset(&start);
    let Some(c) = exact(input, cx, 0)? else {
        return Ok(Color::Current);
    };
    if !c.is_legacy() {
        cx.modern.set(true);
        let mut all = cx.exact.take();
        if all.len() < 4 {
            all.push(c);
        }
        cx.exact.set(all);
    }
    Ok(Color::Rgba(c.rgba()))
}

/// `None` is `currentcolor`.
fn exact(input: &mut Parser, cx: &Cx, depth: u32) -> Res<Option<Exact>> {
    if depth > MAX_DEPTH {
        return err();
    }
    let start = input.position();
    let token = input.next()?.clone();
    match &token {
        Token::Hash(h) | Token::IDHash(h) => return hash_color(h).map(Some),
        Token::Ident(name) => {
            if let Some(c) = named_color(name, cx) {
                return Ok(match c {
                    Color::Current => None,
                    Color::Rgba(c) => Some(Exact::of(c)),
                });
            }
        }
        Token::Function(name) => {
            let name = name.clone();
            return input.parse_nested_block(|i| color_function(&name, i, cx, depth + 1));
        }
        _ => {}
    }
    // Quirk: `color: ff6600`.
    if cx.unitless.get() {
        let text = input.slice_from(start).trim();
        if matches!(text.len(), 3 | 6) {
            return hash_color(text).map(Some);
        }
    }
    err()
}

/// One where the colour itself is needed.
fn known(input: &mut Parser, cx: &Cx, depth: u32) -> Res<Exact> {
    Ok(exact(input, cx, depth)?.unwrap_or_else(|| {
        cx.dependent.set(true);
        cx.uses_current.set(true);
        Exact::of(cx.current)
    }))
}

fn hash_rgba(h: &str) -> Option<Rgba> {
    let (r, g, b, a) = parse_hash_color(h.as_bytes()).ok()?;
    let a = unit_to_u8(a);
    Some(Rgba { r, g, b, a })
}

fn hash_color(h: &str) -> Res<Exact> {
    hash_rgba(h).map_or_else(err, |c| Ok(Exact::of(c)))
}

fn named_color(name: &str, cx: &Cx) -> Option<Color> {
    let is = |k: &str| name.eq_ignore_ascii_case(k);
    if is("currentcolor") {
        return Some(Color::Current);
    }
    if is("transparent") {
        return Some(Color::TRANSPARENT);
    }
    if let Ok((r, g, b)) = parse_named_color(name) {
        return Some(Color::Rgba(Rgba::rgb(r, g, b)));
    }
    const SYSTEM: [(&str, u32, u32); 20] = [
        ("-webkit-focus-ring-color", 0x005fcc, 0x99c8ff),
        ("canvas", 0xffffff, 0x121212),
        ("canvastext", 0x000000, 0xffffff),
        ("linktext", 0x0000ee, 0x9ecbff),
        ("visitedtext", 0x551a8b, 0xd0a8ff),
        ("activetext", 0xff0000, 0xff8080),
        ("buttonface", 0xefefef, 0x454545),
        ("buttontext", 0x000000, 0xffffff),
        ("buttonborder", 0x000000, 0xa0a0a0),
        ("field", 0xffffff, 0x303030),
        ("fieldtext", 0x000000, 0xffffff),
        ("highlight", 0xb5d5ff, 0x285ba0),
        ("highlighttext", 0x000000, 0xffffff),
        ("selecteditem", 0x0066cc, 0x285ba0),
        ("selecteditemtext", 0xffffff, 0xffffff),
        ("accentcolor", 0x0066cc, 0x0066cc),
        ("accentcolortext", 0xffffff, 0xffffff),
        ("mark", 0xffff00, 0xffff00),
        ("marktext", 0x000000, 0x000000),
        ("graytext", 0x808080, 0xa0a0a0),
    ];
    /// The names of CSS 2, and which of the others they mean.
    const OLD: [(&str, &[&str]); 6] = [
        (
            "canvas",
            &[
                "activecaption",
                "appworkspace",
                "background",
                "inactivecaption",
                "infobackground",
                "menu",
                "scrollbar",
                "window",
            ],
        ),
        (
            "canvastext",
            &["captiontext", "infotext", "menutext", "windowtext"],
        ),
        (
            "buttonborder",
            &["activeborder", "inactiveborder", "windowframe"],
        ),
        (
            "buttonborder",
            &[
                "threeddarkshadow",
                "threedhighlight",
                "threedlightshadow",
                "threedshadow",
            ],
        ),
        (
            "buttonface",
            &["buttonhighlight", "buttonshadow", "threedface"],
        ),
        ("graytext", &["inactivecaptiontext"]),
    ];
    let old = OLD.iter().find(|o| o.1.iter().any(|k| is(k)));
    let is = |k: &str| old.map_or(is(k), |o| o.0 == k);
    let &(_, light, dark) = SYSTEM.iter().find(|(k, ..)| is(k))?;
    cx.dependent.set(true);
    let v = if cx.dark { dark } else { light };
    Some(Color::Rgba(Rgba::rgb(
        (v >> 16) as u8,
        (v >> 8) as u8,
        v as u8,
    )))
}

/// A colour channel: a number, a percentage of `full`, or `none`.
fn channel(input: &mut Parser, cx: &Cx, full: f64) -> Res<Option<f64>> {
    if try_word(input, "none") {
        return Ok(None);
    }
    if let Some(of) = cx.channels.get() {
        if let Some((v, none)) = try_ident(input, |s| of.of(s)) {
            return Ok((!none).then_some(v));
        }
    }
    if let Ok(p) = input.try_parse(|i| i.expect_percentage()) {
        return Ok(Some(f64::from(finite(p)) * full));
    }
    percentage_or_number(input, cx, full).map(Some)
}

/// Also calculations, which may be percentages.
fn percentage_or_number(input: &mut Parser, cx: &Cx, full: f64) -> Res<f64> {
    if let Ok(v) = input.try_parse(|i| number(i, cx)) {
        return Ok(f64::from(v));
    }
    crate::parse::percentage(input, cx).map(|p| f64::from(p) * full)
}

fn hue(input: &mut Parser, cx: &Cx) -> Res<Option<f64>> {
    if let Ok(a) = input.try_parse(|i| angle(i, cx)) {
        return Ok(Some(f64::from(a)));
    }
    if input.try_parse(|i| i.expect_percentage()).is_ok() {
        return err();
    }
    channel(input, cx, 1.0)
}

/// What is after the channels. Without anything it is that of the origin.
fn alpha(input: &mut Parser, cx: &Cx, commas: bool) -> Res<Option<f64>> {
    if input.is_exhausted() {
        return Ok(match cx.channels.get() {
            Some(c) => (c.none & NO_ALPHA == 0).then_some(c.alpha),
            None => Some(1.0),
        });
    }
    match commas {
        true => input.expect_comma()?,
        false => input.expect_delim('/')?,
    }
    if commas && input.try_parse(|i| i.expect_ident_matching("none")).is_ok() {
        return err();
    }
    Ok(channel(input, cx, 1.0)?.map(|a| a.clamp(0.0, 1.0)))
}

/// Whether there is a comma after the first value.
fn has_commas(i: &mut Parser) -> bool {
    let state = i.state();
    let _ = i.next();
    let found = i.expect_comma().is_ok();
    i.reset(&state);
    found
}

fn color_function(name: &str, i: &mut Parser, cx: &Cx, depth: u32) -> Res<Option<Exact>> {
    let is = |k: &str| name.eq_ignore_ascii_case(k);
    // Names of an outer colour mean nothing in here.
    let outer = cx.channels.take();
    let color = match () {
        _ if is("light-dark") => light_dark(i, cx, depth),
        _ if is("contrast-color") => contrast(i, cx, depth).map(Some),
        _ if is("color-mix") => color_mix(i, cx, depth).map(Some),
        _ if is("alpha") => with_alpha(i, cx, depth).map(Some),
        _ => channels(name, i, cx, depth).map(Some),
    };
    cx.channels.set(outer);
    color
}

fn light_dark(i: &mut Parser, cx: &Cx, depth: u32) -> Res<Option<Exact>> {
    let light = exact(i, cx, depth)?;
    i.expect_comma()?;
    let dark = exact(i, cx, depth)?;
    cx.dependent.set(true);
    Ok(if cx.dark { dark } else { light })
}

fn contrast(i: &mut Parser, cx: &Cx, depth: u32) -> Res<Exact> {
    let c = known(i, cx, depth)?.rgba();
    let light = Space::Rgb.to_xyz(Exact::of(c).c)[1];
    // The one with the higher contrast, white if they are equal.
    let white = 1.05 / (light + 0.05) >= (light + 0.05) / 0.05;
    Ok(Exact::of(match white {
        true => Rgba::rgb(255, 255, 255),
        false => Rgba::BLACK,
    }))
}

/// `alpha(from <color> / <alpha>)`.
fn with_alpha(i: &mut Parser, cx: &Cx, depth: u32) -> Res<Exact> {
    i.expect_ident_matching("from")?;
    let mut c = known(i, cx, depth)?;
    c.legacy = false;
    cx.channels.set(Some(Channels {
        names: [""; 3],
        values: c.c,
        alpha: c.alpha,
        none: c.none,
    }));
    if i.is_exhausted() {
        return err();
    }
    let a = alpha(i, cx, false)?;
    c.set_alpha(a);
    Ok(c)
}

impl Exact {
    fn set_alpha(&mut self, alpha: Option<f64>) {
        self.none &= !NO_ALPHA;
        if alpha.is_none() {
            self.none |= NO_ALPHA;
        }
        self.alpha = alpha.unwrap_or(0.0);
    }
}

/// The functions with three channels.
fn channels(name: &str, i: &mut Parser, cx: &Cx, depth: u32) -> Res<Exact> {
    let from = match try_word(i, "from") {
        true => Some(known(i, cx, depth)?),
        false => None,
    };
    let space = match Space::of_function(name) {
        Some(s) => s,
        None if name.eq_ignore_ascii_case("color") => ident(i, Space::of_color)?,
        None => return err(),
    };
    // What one stands for in the function, and what is all of it.
    let is_color = name.eq_ignore_ascii_case("color");
    let (scale, full) = match space {
        _ if is_color => ([1.0; 3], [1.0; 3]),
        Space::Rgb => ([255.0; 3], [255.0; 3]),
        Space::Hsl | Space::Hwb => ([1.0, 100.0, 100.0], [360.0, 100.0, 100.0]),
        Space::Lab => ([1.0; 3], [100.0, 125.0, 125.0]),
        Space::Lch => ([1.0; 3], [100.0, 150.0, 360.0]),
        Space::Oklab => ([1.0; 3], [1.0, 0.4, 0.4]),
        _ => ([1.0; 3], [1.0, 0.4, 360.0]),
    };
    if let Some(from) = from {
        let c = from.to(space);
        cx.channels.set(Some(Channels {
            names: match space {
                Space::Hsl => ["h", "s", "l"],
                Space::Hwb => ["h", "w", "b"],
                Space::Lab | Space::Oklab => ["l", "a", "b"],
                Space::Lch | Space::Oklch => ["l", "c", "h"],
                Space::Xyz | Space::XyzD50 => ["x", "y", "z"],
                _ => ["r", "g", "b"],
            },
            values: [0, 1, 2].map(|i| c.c[i] * scale[i]),
            alpha: c.alpha,
            none: c.none,
        }));
    }
    let old = matches!(space, Space::Rgb | Space::Hsl) && !is_color;
    let commas = old && from.is_none() && has_commas(i);
    let state = i.state();
    let first = i.next()?.clone();
    i.reset(&state);
    let mut out = Exact {
        space,
        c: [0.0; 3],
        alpha: 1.0,
        none: 0,
        legacy: space.is_rgb() && !is_color && from.is_none(),
    };
    for n in 0..3 {
        if n > 0 && commas {
            i.expect_comma()?;
        }
        let v = match space.hue() == Some(n) {
            true => hue(i, cx)?,
            // All of them are numbers or all are percentages.
            _ if commas && matches!(first, Token::Percentage { .. }) => {
                Some(f64::from(finite(i.expect_percentage()?)) * full[n])
            }
            _ if commas && matches!(first, Token::Number { .. }) && space == Space::Rgb => {
                Some(f64::from(number(i, cx)?))
            }
            _ if commas && space == Space::Hsl => {
                Some(f64::from(crate::parse::percentage(i, cx)?) * full[n])
            }
            false => channel(i, cx, full[n])?,
        };
        if v.is_none() {
            out.none |= 1 << n;
        }
        out.c[n] = v.unwrap_or(0.0) / scale[n];
    }
    if commas && out.none != 0 {
        return err();
    }
    out.set_alpha(alpha(i, cx, commas)?);
    match space {
        Space::Rgb if out.legacy => out.c = out.c.map(|v| v.clamp(0.0, 1.0)),
        Space::Hsl if out.legacy => {
            out.c[1] = out.c[1].clamp(0.0, 1.0);
            out.c[2] = out.c[2].clamp(0.0, 1.0);
        }
        Space::Hwb if out.legacy => {
            out.c[1] = out.c[1].max(0.0);
            out.c[2] = out.c[2].max(0.0);
        }
        Space::Lab => out.c[0] = out.c[0].clamp(0.0, 100.0),
        Space::Oklab => out.c[0] = out.c[0].clamp(0.0, 1.0),
        Space::Lch => out.c = [out.c[0].clamp(0.0, 100.0), out.c[1].max(0.0), out.c[2]],
        Space::Oklch => out.c = [out.c[0].clamp(0.0, 1.0), out.c[1].max(0.0), out.c[2]],
        _ => {}
    }
    Ok(out)
}

/// `color-mix()`.
fn color_mix(i: &mut Parser, cx: &Cx, depth: u32) -> Res<Exact> {
    let mut space = Space::Oklab;
    let mut way = String::new();
    if try_word(i, "in") {
        space = ident(i, Space::of_mix)?;
        if space.hue().is_some() {
            way = try_ident(i, |s| {
                let known = ["shorter", "longer", "increasing", "decreasing"];
                known
                    .iter()
                    .any(|k| s.eq_ignore_ascii_case(k))
                    .then(|| s.to_owned())
            })
            .unwrap_or_default();
            if !way.is_empty() {
                i.expect_ident_matching("hue")?;
            }
        }
        i.expect_comma()?;
    }
    let share = |i: &mut Parser| {
        let is_plain = i.try_parse(|i| i.expect_percentage());
        // Calculated ones stop at the ends.
        is_plain
            .or_else(|_| {
                let p = i.try_parse(|i| crate::parse::percentage(i, cx));
                p.map(|p| p.clamp(0.0, 1.0))
            })
            .ok()
    };
    let mut all = i.parse_comma_separated(|i| -> Res<(Exact, Option<f64>)> {
        let before = share(i);
        let c = known(i, cx, depth)?;
        match before.or_else(|| share(i)) {
            Some(p) if !(0.0..=1.0).contains(&p) => err(),
            p => Ok((c, p.map(f64::from))),
        }
    })?;
    if all.len() > MAX_MIXED {
        return err();
    }
    // Those without a share divide what is left.
    let given: f64 = all.iter().filter_map(|c| c.1).sum();
    let open = all.iter().filter(|c| c.1.is_none()).count();
    for c in &mut all {
        c.1.get_or_insert((1.0 - given).max(0.0) / open as f64);
    }
    let sum: f64 = all.iter().filter_map(|c| c.1).sum();
    let mut all = all
        .into_iter()
        .map(|(c, p)| (c.to(space), p.unwrap_or(0.0)));
    let (mut out, mut so_far) = all.next().ok_or_else(|| ParseError::custom(()))?;
    for (c, share) in all {
        so_far += share;
        let t = match so_far > 0.0 {
            true => share / so_far,
            // Of nothing at all, but still some colour.
            false => 0.5,
        };
        out = mix(out, c, t, &way);
    }
    out.legacy = false;
    if sum < 1.0 {
        out.alpha *= sum;
    }
    Ok(out)
}

/// The colour that has the share `t` of the second one, both in one space.
fn mix(mut x: Exact, mut y: Exact, t: f64, way: &str) -> Exact {
    // What one does not have it gets from the other.
    let none = x.none & y.none;
    for i in 0..3 {
        match (x.none & 1 << i != 0, y.none & 1 << i != 0) {
            (true, false) => x.c[i] = y.c[i],
            (false, true) => y.c[i] = x.c[i],
            _ => {}
        }
    }
    match (x.none & NO_ALPHA != 0, y.none & NO_ALPHA != 0) {
        (true, false) => x.alpha = y.alpha,
        (false, true) => y.alpha = x.alpha,
        (true, true) => (x.alpha, y.alpha) = (1.0, 1.0),
        _ => {}
    }
    let hue = x.space.hue();
    if let Some(h) = hue {
        (x.c[h], y.c[h]) = (x.c[h].rem_euclid(360.0), y.c[h].rem_euclid(360.0));
        y.c[h] = fix_hue(x.c[h], y.c[h], way);
    }
    let (a, b) = (x.alpha * (1.0 - t), y.alpha * t);
    let alpha = a + b;
    // Colours are weighted by their alpha, hues are not.
    let c = [0, 1, 2].map(|i| match () {
        _ if hue == Some(i) || alpha <= 0.0 => x.c[i] * (1.0 - t) + y.c[i] * t,
        _ => (x.c[i] * a + y.c[i] * b) / alpha,
    });
    Exact {
        c,
        alpha: if none & NO_ALPHA != 0 { 0.0 } else { alpha },
        none,
        legacy: false,
        space: x.space,
    }
}

/// The way between the colours of a gradient: `in <space> [<way> hue]`.
#[derive(Clone, Debug, Default, PartialEq)]
pub(crate) struct Road {
    /// `None` if nothing is written: sRGB, or Oklab if one of the colours is
    /// not written as in CSS Color 3.
    space: Option<Space>,
    way: String,
}

/// Steps between two colours: along a line, and around the circle of hues.
const STEPS: (usize, usize) = (16, 32);
/// Colours in between for all of a gradient.
const MAX_BETWEEN: usize = 1024;

impl Road {
    pub fn parse(i: &mut Parser) -> Res<Road> {
        i.expect_ident_matching("in")?;
        let space = ident(i, Space::of_mix)?;
        let mut way = String::new();
        if space.hue().is_some() {
            let known = ["shorter", "longer", "increasing", "decreasing"];
            let one = |s: &str| known.iter().find(|k| s.eq_ignore_ascii_case(k)).copied();
            if let Some(w) = try_ident(i, one) {
                i.expect_ident_matching("hue")?;
                way.push_str(w);
            }
        }
        Ok(Road { space: Some(space), way })
    }

    /// As it is written, empty for none.
    pub fn text(&self) -> String {
        match self.space {
            None => String::new(),
            Some(s) if matches!(&*self.way, "" | "shorter") => format!("in {}", s.name()),
            Some(s) => format!("in {} {} hue", s.name(), self.way),
        }
    }

    /// The way that is taken between these colours.
    pub fn settled(mut self, all: &[Option<Exact>]) -> Road {
        if self.space.is_none() && all.iter().flatten().any(|c| !c.is_legacy()) {
            self.space = Some(Space::Oklab);
        }
        self
    }

    /// Whether a different currentColor could require intermediate stops.
    pub fn samples(&self, bent: bool, count: usize) -> bool {
        count <= MAX_BETWEEN / 2 && (bent || self.space.unwrap_or(Space::Rgb) != Space::Rgb)
    }

    /// Colours at the same distance from each other between two, without them.
    /// None where a line in sRGB does, which painting draws by itself, unless
    /// it is `bent`; and none if a colour is only known later. `count` is that
    /// of the colours of the gradient.
    pub fn between(&self, a: Option<Exact>, b: Option<Exact>, bent: bool, count: usize) -> Vec<Color> {
        let (Some(a), Some(b)) = (a, b) else {
            return Vec::new();
        };
        let space = self.space.unwrap_or(Space::Rgb);
        let around = space.hue().is_some();
        if !self.samples(bent, count) || a.rgba() == b.rgba() && !(around && self.way == "longer") {
            return Vec::new();
        }
        let steps = if around { STEPS.1 } else { STEPS.0 };
        let steps = steps.min(MAX_BETWEEN / count.max(1));
        let (a, b) = (a.to(space), b.to(space));
        (1..steps)
            .map(|i| Color::Rgba(mix(a, b, i as f64 / steps as f64, &self.way).rgba()))
            .collect()
    }
}

/// Keep the stop as specified, but resolve currentcolor for gradient interpolation.
/// `known` records the dependency so a color change rebuilds the intermediate stops.
pub(crate) fn with_exact(input: &mut Parser, cx: &Cx) -> Res<(Color, Option<Exact>)> {
    let start = input.state();
    let c = color(input, cx)?;
    let end = input.state();
    input.reset(&start);
    let known = Some(known(input, cx, 0)?);
    input.reset(&end);
    Ok((c, known))
}

/// Moves the second hue so that going from `a` to it takes the right way
/// around the circle.
fn fix_hue(a: f64, b: f64, way: &str) -> f64 {
    let up = (b - a).rem_euclid(360.0);
    let is = |s: &str| way.eq_ignore_ascii_case(s);
    a + match () {
        _ if is("increasing") => up,
        _ if is("decreasing") && up > 0.0 => up - 360.0,
        _ if is("longer") && up < 180.0 => up - 360.0,
        _ if is("longer") => up,
        _ if up > 180.0 => up - 360.0,
        _ => up,
    }
}

// ----- the text of declarations -----

/// Whether it is one of the functions here, in lower case.
pub(crate) fn is_function(name: &str) -> bool {
    let others = [
        "color",
        "color-mix",
        "alpha",
        "contrast-color",
        "light-dark",
    ];
    others.contains(&name) || Space::of_function(name).is_some()
}

/// The text of a valid colour as CSSOM shows it in a declaration, or `None`
/// if it is nothing but its parts.
pub(crate) fn specified(text: &str) -> Option<String> {
    let (env, style) = (Env::default(), Default::default());
    specified_text(&mut Parser::new(text), &Cx::probe(&env, &style), 0).ok()
}

/// The text of a colour without anything that it depends on.
fn fixed_text(input: &mut Parser, cx: &Cx, depth: u32) -> Res<String> {
    let before = cx.dependent.replace(false);
    let c = exact(input, cx, depth)?;
    match c.filter(|_| !cx.dependent.replace(before)) {
        Some(c) => Ok(c.text()),
        None => err(),
    }
}

fn specified_text(input: &mut Parser, cx: &Cx, depth: u32) -> Res<String> {
    if depth > MAX_DEPTH {
        return err();
    }
    let start = input.state();
    let name = match input.next()?.clone() {
        Token::Ident(name) => return Ok(name.to_ascii_lowercase()),
        Token::Function(name) => name.to_ascii_lowercase(),
        _ => {
            input.reset(&start);
            return fixed_text(input, cx, depth);
        }
    };
    let depth = depth + 1;
    let text = input.try_parse(|i| {
        i.parse_nested_block(|i| -> Res<String> {
            Ok(match &*name {
                "light-dark" => {
                    let light = specified_text(i, cx, depth)?;
                    i.expect_comma()?;
                    format!("light-dark({light}, {})", specified_text(i, cx, depth)?)
                }
                "contrast-color" => format!("{name}({})", specified_text(i, cx, depth)?),
                "color-mix" => mix_text(i, cx, depth)?,
                _ => channels_text(&name, i, cx, depth)?,
            })
        })
    });
    text.or_else(|_| {
        input.reset(&start);
        fixed_text(input, cx, depth)
    })
}

/// A calculation, if there is one.
fn math_text(i: &mut Parser) -> Option<String> {
    i.try_parse(|i| match i.next()?.clone() {
        Token::Function(name) => calc::text(&name, i, true).map_or_else(err, Ok),
        _ => err(),
    })
    .ok()
}

/// Relative colours, and those of today with calculations. The others have
/// the text of their value.
fn channels_text(name: &str, i: &mut Parser, cx: &Cx, depth: u32) -> Res<String> {
    let from = match try_word(i, "from") {
        true => Some(specified_text(i, cx, depth)?),
        false => None,
    };
    let kind = Space::of_function(name);
    let mut out = match (name, kind) {
        ("alpha" | "color", _) => name,
        (_, Some(Space::Rgb)) => "rgb",
        (_, Some(space)) => space.name(),
        _ => return err(),
    }
    .to_owned();
    out.push('(');
    if let Some(from) = &from {
        out.push_str("from ");
        out.push_str(from);
    }
    if name == "color" {
        if from.is_some() {
            out.push(' ');
        }
        out.push_str(ident(i, Space::of_color)?.name());
    }
    let full = match kind {
        Some(Space::Lab) => [100.0, 125.0, 125.0],
        Some(Space::Lch) => [100.0, 150.0, 1.0],
        Some(Space::Oklab | Space::Oklch) => [1.0, 0.4, 0.4],
        _ => [1.0; 3],
    };
    let mut calculated = false;
    for full in full.iter().take(if name == "alpha" { 0 } else { 3 }) {
        if !out.ends_with('(') {
            out.push(' ');
        }
        let part = part_text(i, *full, from.is_some())?;
        calculated |= part.contains('(');
        out.push_str(&part);
    }
    if !i.is_exhausted() {
        i.expect_delim('/')?;
        let part = part_text(i, 1.0, from.is_some())?;
        calculated |= part.contains('(');
        let part = match part.parse::<f64>() {
            Ok(v) if from.is_none() => decimal(v.clamp(0.0, 1.0)),
            _ => part,
        };
        if from.is_some() || part != "1" {
            out.push_str(" / ");
            out.push_str(&part);
        }
        i.expect_exhausted()?;
    }
    let is_old = kind.is_some_and(Space::is_rgb);
    if from.is_none() && (is_old || !calculated) {
        return err();
    }
    out.push(')');
    Ok(out)
}

/// A channel. Of relative colours percentages and angles stay.
fn part_text(i: &mut Parser, full: f64, relative: bool) -> Res<String> {
    if let Some(text) = math_text(i) {
        return Ok(text);
    }
    Ok(match i.next()? {
        Token::Ident(name) => name.to_ascii_lowercase(),
        Token::Number { value, .. } => decimal((*value).into()),
        Token::Percentage { unit_value, .. } => match relative {
            true => decimal(f64::from(*unit_value) * 100.0) + "%",
            false => decimal(f64::from(*unit_value) * full),
        },
        Token::Dimension { value, unit, .. } => match relative {
            true => decimal((*value).into()) + &unit.to_ascii_lowercase(),
            false => {
                let turn = crate::parse::degrees((*value).into(), unit);
                decimal(
                    turn.ok_or_else(|| ParseError::custom(()))?
                        .rem_euclid(360.0),
                )
            }
        },
        _ => return err(),
    })
}

fn mix_text(i: &mut Parser, cx: &Cx, depth: u32) -> Res<String> {
    let mut out = String::from("color-mix(");
    if try_word(i, "in") {
        let space = ident(i, Space::of_mix)?;
        let way = try_ident(i, |s| Some(s.to_ascii_lowercase()));
        if way.is_some() {
            i.expect_ident_matching("hue")?;
        }
        i.expect_comma()?;
        let way = way.filter(|w| w != "shorter");
        if space != Space::Oklab {
            out = out + "in " + space.name();
            if let Some(way) = way {
                out = out + " " + &way + " hue";
            }
            out.push_str(", ");
        }
    }
    let mut calculated = false;
    let mut share = |i: &mut Parser| -> Option<(f64, String)> {
        if let Ok(p) = i.try_parse(|i| i.expect_percentage()) {
            let p = f64::from(p) * 100.0;
            return Some((p, decimal(p) + "%"));
        }
        let text = i.try_parse(|i| math_text(i).ok_or(())).ok()?;
        calculated = true;
        Some((0.0, text))
    };
    let mut all = i.parse_comma_separated(|i| -> Res<(String, Option<(f64, String)>)> {
        let before = share(i);
        let c = specified_text(i, cx, depth)?;
        Ok((c, before.or_else(|| share(i))))
    })?;
    if !calculated && all.iter().any(|c| c.1.is_some()) {
        let given: f64 = all.iter().flat_map(|c| &c.1).map(|p| p.0).sum();
        let open = all.iter().filter(|c| c.1.is_none()).count();
        let rest = (100.0 - given).max(0.0) / open as f64;
        for c in &mut all {
            c.1.get_or_insert_with(|| (rest, decimal(rest) + "%"));
        }
        let of = |i: usize| all.get(i).and_then(|c| c.1.as_ref()).map_or(0.0, |p| p.0);
        let even = (1..all.len()).all(|i| of(i) == of(0));
        if even && of(0) * all.len() as f64 >= 100.0 {
            all.iter_mut().for_each(|c| c.1 = None);
        }
    }
    for (n, (color, share)) in all.iter().enumerate() {
        if n > 0 {
            out.push_str(", ");
        }
        out.push_str(color);
        if let Some((_, share)) = share {
            out.push(' ');
            out.push_str(share);
        }
    }
    out.push(')');
    Ok(out)
}

// ----- what a style keeps -----

/// The colour of a property as scripts read it, where [`Rgba`] is not all.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ExactColor {
    id: PropertyId,
    space: Space,
    none: u8,
    c: [f32; 3],
    alpha: f32,
    /// What it is painted as.
    rgba: Rgba,
}

impl Field for ExactColor {
    fn feed<H: Hasher>(&self, h: &mut H) {
        (self.id, self.space as u8, self.none).hash(h);
        self.c.iter().for_each(|v| v.feed(h));
        self.alpha.feed(h);
    }
}

/// The fixed colour of a value that is one.
fn color_of(v: &Value) -> Option<Rgba> {
    match v {
        Value::Color(c) => Some(*c),
        Value::BorderTopColor(c)
        | Value::BorderRightColor(c)
        | Value::BorderBottomColor(c)
        | Value::BorderLeftColor(c)
        | Value::BackgroundColor(c)
        | Value::TextDecorationColor(c)
        | Value::TextEmphasisColor(c)
        | Value::TextFillColor(c)
        | Value::TextStrokeColor(c)
        | Value::ColumnRuleColor(c)
        | Value::OutlineColor(c)
        | Value::CaretColor(Some(c))
        | Value::AccentColor(Some(c)) => match c {
            Color::Rgba(c) => Some(*c),
            Color::Current => None,
        },
        _ => None,
    }
}

fn is_current(v: &Value) -> bool {
    matches!(
        v,
        Value::BorderTopColor(Color::Current)
            | Value::BorderRightColor(Color::Current)
            | Value::BorderBottomColor(Color::Current)
            | Value::BorderLeftColor(Color::Current)
            | Value::BackgroundColor(Color::Current)
            | Value::TextDecorationColor(Color::Current)
            | Value::TextEmphasisColor(Color::Current)
            | Value::TextFillColor(Color::Current)
            | Value::TextStrokeColor(Color::Current)
            | Value::ColumnRuleColor(Color::Current)
            | Value::OutlineColor(Color::Current)
    )
}

/// Which side of a border a value is the colour of.
fn side(id: PropertyId) -> Option<usize> {
    use PropertyId::*;
    [
        BorderTopColor,
        BorderRightColor,
        BorderBottomColor,
        BorderLeftColor,
    ]
    .iter()
    .position(|i| *i == id)
}

/// Keeps the one of `all`, the colours of a declaration, that the value has.
/// Of `border-color` there are four, one for each side. Gives whether the
/// value was written in the way of CSS Color 4, as far as is known.
pub(crate) fn keep(style: &mut ComputedStyle, v: &Value, all: &[Exact]) -> bool {
    let id = v.id();
    let own = side(id).filter(|_| all.len() == SIDES);
    if own.is_some_and(|i| all[i].is_legacy()) {
        return false;
    }
    let Some(rgba) = color_of(v) else { return true };
    let is = |e: &&Exact| e.rgba() == rgba;
    let exact = match own {
        Some(i) => Some(&all[i]).filter(is),
        None => all.iter().find(is),
    };
    if let Some(exact) = exact {
        replace(style, id, Some(exact.kept(id, rgba)));
    }
    true
}

/// After a value was set by an animation: what scripts read instead.
pub(crate) fn put(style: &mut ComputedStyle, v: &Value, exact: Option<Exact>) {
    let own = exact.and_then(|e| Some(e.kept(v.id(), color_of(v)?)));
    if own.is_some() || kept(style, v.id()).iter().any(|e| e.id == v.id()) {
        replace(style, v.id(), own);
    }
}

/// How many colours `border-color` has in the end.
pub(crate) const SIDES: usize = 4;

/// Whether a value is nothing but a colour.
pub(crate) fn is_color(v: &Value) -> bool {
    color_of(v).is_some() || is_current(v)
}

/// The colour with 8 bits that a value is.
pub(crate) fn plain_of(v: &Value, current: Rgba) -> Option<Exact> {
    match color_of(v) {
        Some(c) => Some(Exact::of(c)),
        None => is_current(v).then(|| Exact::of(current)),
    }
}

/// The value with another colour in it.
pub(crate) fn with_color(mut v: Value, new: Rgba) -> Value {
    match &mut v {
        Value::Color(c) => *c = new,
        Value::BorderTopColor(c)
        | Value::BorderRightColor(c)
        | Value::BorderBottomColor(c)
        | Value::BorderLeftColor(c)
        | Value::BackgroundColor(c)
        | Value::TextDecorationColor(c)
        | Value::TextEmphasisColor(c)
        | Value::TextFillColor(c)
        | Value::TextStrokeColor(c)
        | Value::ColumnRuleColor(c)
        | Value::OutlineColor(c)
        | Value::CaretColor(Some(c))
        | Value::AccentColor(Some(c)) => *c = Color::Rgba(new),
        _ => {}
    }
    v
}

/// What an animation shows between two colours of which one is of CSS Color 4.
pub(crate) fn between(a: Exact, b: Exact, t: f64) -> Exact {
    let ready = |c: Exact| {
        let mut c = c.to(Space::Oklab);
        // `transparent` has no colour of its own.
        if c.legacy && c.alpha == 0.0 {
            c.none |= 7;
        }
        c
    };
    let mut c = mix(ready(a), ready(b), t, "shorter");
    c.c[0] = c.c[0].clamp(0.0, 1.0);
    c.alpha = c.alpha.clamp(0.0, 1.0);
    c
}

/// Those of a style that a property is among.
fn kept(style: &ComputedStyle, id: PropertyId) -> &List<ExactColor> {
    match id.inherited() {
        true => &style.fine().exact_text,
        false => &style.extra().exact_colors,
    }
}

fn replace(style: &mut ComputedStyle, id: PropertyId, own: Option<ExactColor>) {
    let mut list = kept(style, id).to_vec();
    list.retain(|e| e.id != id);
    list.extend(own);
    style.set(&match id.inherited() {
        true => Value::ExactText(list.into()),
        false => Value::ExactColors(list.into()),
    });
}

/// Before a property gets another value than the inherited one.
#[inline]
pub(crate) fn forget(style: &mut ComputedStyle, id: PropertyId) {
    let fine = style.text.fine.as_ref();
    if fine.is_some_and(|f| f.exact_text.iter().any(|e| e.id == id)) {
        replace(style, id, None);
    }
}

/// After a property that is not inherited took the value of the parent.
pub(crate) fn inherit(style: &mut ComputedStyle, id: PropertyId, parent: &ComputedStyle) {
    if let Some(own) = kept(parent, id).iter().find(|e| e.id == id) {
        replace(style, id, Some(*own));
    }
}

/// The text of a property with such a colour.
pub(crate) fn exact_text(style: &ComputedStyle, id: PropertyId) -> Option<String> {
    exact_of(style, id).map(|e| e.text())
}

/// The colour of a property, if it has more than 8 bits. One that is not the
/// colour of the style any more does not count.
pub(crate) fn exact_of(style: &ComputedStyle, id: PropertyId) -> Option<Exact> {
    let known = |id: PropertyId| kept(style, id).iter().find(|e| e.id == id);
    if style.extra().exact_colors.is_empty() && style.fine().exact_text.is_empty() {
        return None;
    }
    let value = style.value(id);
    let (kept, rgba) = match color_of(&value) {
        Some(c) => (known(id)?, c),
        None if is_current(&value) => (known(PropertyId::Color)?, style.text.color),
        None => return None,
    };
    if kept.rgba != rgba {
        return None;
    }
    Some(Exact {
        space: kept.space,
        c: kept.c.map(f64::from),
        alpha: kept.alpha.into(),
        none: kept.none,
        legacy: false,
    })
}
