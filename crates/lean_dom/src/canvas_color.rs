//! CSS colours for canvas styles and colour inputs.

/// The named colours and their values, sorted by name.
const NAMES: &str = "aliceblue f0f8ff antiquewhite faebd7 aqua 00ffff aquamarine 7fffd4 azure f0ffff \
beige f5f5dc bisque ffe4c4 black 000000 blanchedalmond ffebcd blue 0000ff blueviolet 8a2be2 brown a52a2a \
burlywood deb887 cadetblue 5f9ea0 chartreuse 7fff00 chocolate d2691e coral ff7f50 cornflowerblue 6495ed \
cornsilk fff8dc crimson dc143c cyan 00ffff darkblue 00008b darkcyan 008b8b darkgoldenrod b8860b \
darkgray a9a9a9 darkgreen 006400 darkgrey a9a9a9 darkkhaki bdb76b darkmagenta 8b008b darkolivegreen 556b2f \
darkorange ff8c00 darkorchid 9932cc darkred 8b0000 darksalmon e9967a darkseagreen 8fbc8f darkslateblue 483d8b \
darkslategray 2f4f4f darkslategrey 2f4f4f darkturquoise 00ced1 darkviolet 9400d3 deeppink ff1493 \
deepskyblue 00bfff dimgray 696969 dimgrey 696969 dodgerblue 1e90ff firebrick b22222 floralwhite fffaf0 \
forestgreen 228b22 fuchsia ff00ff gainsboro dcdcdc ghostwhite f8f8ff gold ffd700 goldenrod daa520 gray 808080 \
green 008000 greenyellow adff2f grey 808080 honeydew f0fff0 hotpink ff69b4 indianred cd5c5c indigo 4b0082 \
ivory fffff0 khaki f0e68c lavender e6e6fa lavenderblush fff0f5 lawngreen 7cfc00 lemonchiffon fffacd \
lightblue add8e6 lightcoral f08080 lightcyan e0ffff lightgoldenrodyellow fafad2 lightgray d3d3d3 \
lightgreen 90ee90 lightgrey d3d3d3 lightpink ffb6c1 lightsalmon ffa07a lightseagreen 20b2aa lightskyblue 87cefa \
lightslategray 778899 lightslategrey 778899 lightsteelblue b0c4de lightyellow ffffe0 lime 00ff00 \
limegreen 32cd32 linen faf0e6 magenta ff00ff maroon 800000 mediumaquamarine 66cdaa mediumblue 0000cd \
mediumorchid ba55d3 mediumpurple 9370db mediumseagreen 3cb371 mediumslateblue 7b68ee mediumspringgreen 00fa9a \
mediumturquoise 48d1cc mediumvioletred c71585 midnightblue 191970 mintcream f5fffa mistyrose ffe4e1 \
moccasin ffe4b5 navajowhite ffdead navy 000080 oldlace fdf5e6 olive 808000 olivedrab 6b8e23 orange ffa500 \
orangered ff4500 orchid da70d6 palegoldenrod eee8aa palegreen 98fb98 paleturquoise afeeee palevioletred db7093 \
papayawhip ffefd5 peachpuff ffdab9 peru cd853f pink ffc0cb plum dda0dd powderblue b0e0e6 purple 800080 \
rebeccapurple 663399 red ff0000 rosybrown bc8f8f royalblue 4169e1 saddlebrown 8b4513 salmon fa8072 \
sandybrown f4a460 seagreen 2e8b57 seashell fff5ee sienna a0522d silver c0c0c0 skyblue 87ceeb slateblue 6a5acd \
slategray 708090 slategrey 708090 snow fffafa springgreen 00ff7f steelblue 4682b4 tan d2b48c teal 008080 \
thistle d8bfd8 tomato ff6347 turquoise 40e0d0 violet ee82ee wheat f5deb3 white ffffff whitesmoke f5f5f5 \
yellow ffff00 yellowgreen 9acd32";

/// sRGB, each part from 0 to 1, not premultiplied.
pub type Rgba = [f32; 4];

/// Parses a colour. `None` if it is none, or a keyword that depends on where
/// it is used.
pub fn parse(text: &str) -> Option<Rgba> {
    let text = text.trim_matches(|c: char| c.is_ascii_whitespace());
    if let Some(hex) = text.strip_prefix('#') {
        return parse_hex(hex);
    }
    // No colour is that long; keeps hostile strings cheap.
    if text.len() > 200 {
        return None;
    }
    let text = text.to_ascii_lowercase();
    if text == "transparent" {
        return Some([0.0; 4]);
    }
    if let Some((name, rest)) = text.split_once('(') {
        return function(name, rest.strip_suffix(')')?, false);
    }
    let mut words = NAMES.split_ascii_whitespace();
    while let (Some(name), Some(value)) = (words.next(), words.next()) {
        if name == text {
            return parse_hex(value);
        }
    }
    None
}

fn parse_hex(hex: &str) -> Option<Rgba> {
    if !hex.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    let size = match hex.len() {
        3 | 4 => 1,
        6 | 8 => 2,
        _ => return None,
    };
    let mut out = [0.0, 0.0, 0.0, 1.0];
    for (o, digits) in out.iter_mut().zip(hex.as_bytes().chunks(size)) {
        let digits = std::str::from_utf8(digits).ok()?;
        let value = u8::from_str_radix(digits, 16).ok()?;
        *o = f32::from(if size == 1 { value * 17 } else { value }) / 255.0;
    }
    Some(out)
}

#[derive(Clone, Copy)]
enum Part {
    Number(f64),
    Percent(f64),
    Angle(f64),
    None,
}

impl Part {
    fn read(text: &str) -> Option<Part> {
        if text == "none" {
            return Some(Part::None);
        }
        let units = [
            ("%", 0.0),
            ("deg", 1.0),
            ("grad", 0.9),
            ("rad", 180.0 / std::f64::consts::PI),
            ("turn", 360.0),
        ];
        for (unit, scale) in units {
            if let Some(number) = text.strip_suffix(unit).and_then(number) {
                return Some(if scale == 0.0 {
                    Part::Percent(number)
                } else {
                    Part::Angle(number * scale)
                });
            }
        }
        number(text).map(Part::Number)
    }

    /// `whole` is what 100% stands for.
    fn value(self, whole: f64) -> Option<f64> {
        match self {
            Part::Number(n) => Some(n),
            Part::Percent(p) => Some(p / 100.0 * whole),
            Part::Angle(_) => None,
            Part::None => Some(0.0),
        }
    }

    fn degrees(self) -> Option<f64> {
        match self {
            Part::Number(n) | Part::Angle(n) => Some(n.rem_euclid(360.0)),
            Part::Percent(_) => None,
            Part::None => Some(0.0),
        }
    }
}

/// Without the names of infinities, which Rust reads as well.
fn number(text: &str) -> Option<f64> {
    let plain = text.bytes().any(|b| b.is_ascii_digit())
        && text
            .bytes()
            .all(|b| matches!(b, b'0'..=b'9' | b'.' | b'-' | b'+' | b'e'));
    text.parse().ok().filter(|v: &f64| plain && v.is_finite())
}

fn function(name: &str, inner: &str, keep_p3: bool) -> Option<Rgba> {
    let spaced = inner.replace(',', " , ").replace('/', " / ");
    let mut words: Vec<&str> = spaced.split_ascii_whitespace().collect();
    let space = if name == "color" {
        Some((!words.is_empty()).then(|| words.remove(0))?)
    } else {
        None
    };
    // `a, b, c, d` or `a b c / d`.
    let commas = words.get(1) == Some(&",");
    if commas && !matches!(name, "rgb" | "rgba" | "hsl" | "hsla") {
        return None;
    }
    let mut parts = [Part::None; 4];
    let mut count = 0;
    for (i, word) in words.iter().enumerate() {
        let separator = match (commas, i) {
            (true, 1 | 3 | 5) => Some(","),
            (false, 3) => Some("/"),
            _ => None,
        };
        if let Some(separator) = separator {
            if *word != separator {
                return None;
            }
            continue;
        }
        *parts.get_mut(count)? = Part::read(word)?;
        count += 1;
    }
    if count < 3 || words.last() == Some(&",") || words.last() == Some(&"/") {
        return None;
    }
    let alpha = if count == 4 {
        parts[3].value(1.0)?
    } else {
        1.0
    };
    let [a, b, c, _] = parts;
    let rgb = match name {
        "rgb" | "rgba" => {
            let mut rgb = [0.0; 3];
            for (o, p) in rgb.iter_mut().zip([a, b, c]) {
                // Eight bits each, as everywhere.
                *o = p.value(255.0)?.clamp(0.0, 255.0).round() / 255.0;
            }
            rgb
        }
        "hsl" | "hsla" => {
            let (s, l) = (fraction(b)?, fraction(c)?);
            hue(a.degrees()?).map(|x| l + s * (1.0 - (2.0 * l - 1.0).abs()) * (x - 0.5))
        }
        "hwb" => {
            let (mut w, mut b) = (fraction(b)?, fraction(c)?);
            if w + b > 1.0 {
                (w, b) = (w / (w + b), b / (w + b));
            }
            hue(a.degrees()?).map(|x| x * (1.0 - w - b) + w)
        }
        "oklab" => oklab(a.value(1.0)?, b.value(0.4)?, c.value(0.4)?),
        "oklch" => {
            let (chroma, h) = (b.value(0.4)?.max(0.0), c.degrees()?.to_radians());
            oklab(a.value(1.0)?, chroma * h.cos(), chroma * h.sin())
        }
        "lab" => lab(a.value(100.0)?, b.value(125.0)?, c.value(125.0)?),
        "lch" => {
            let (chroma, h) = (b.value(150.0)?.max(0.0), c.degrees()?.to_radians());
            lab(a.value(100.0)?, chroma * h.cos(), chroma * h.sin())
        }
        "color" => {
            let v = [a.value(1.0)?, b.value(1.0)?, c.value(1.0)?];
            match space? {
                "srgb" => v,
                "srgb-linear" => v.map(encode),
                "display-p3" if keep_p3 => {
                    let [r, g, b] = v.map(|x| x as f32);
                    return Some([r, g, b, alpha.clamp(0.0, 1.0) as f32]);
                }
                "display-p3" => from_p3(v.map(decode)),
                _ => return None,
            }
        }
        _ => return None,
    };
    let [r, g, b] = rgb.map(|v| v.clamp(0.0, 1.0) as f32);
    Some([r, g, b, alpha.clamp(0.0, 1.0) as f32])
}

fn fraction(part: Part) -> Option<f64> {
    let value = match part {
        Part::Number(n) => n / 100.0,
        other => other.value(1.0)?,
    };
    Some(value.clamp(0.0, 1.0))
}

fn hue(degrees: f64) -> [f64; 3] {
    [0.0, 240.0, 120.0].map(|shift| {
        let x = (degrees + shift).rem_euclid(360.0) / 60.0;
        ((x - 3.0).abs() - 1.0).clamp(0.0, 1.0)
    })
}

/// From light to the value stored for it, and back.
fn encode(v: f64) -> f64 {
    if v.abs() <= 0.003_130_8 {
        v * 12.92
    } else {
        v.signum() * (1.055 * v.abs().powf(1.0 / 2.4) - 0.055)
    }
}

fn decode(v: f64) -> f64 {
    if v.abs() <= 0.040_45 {
        v / 12.92
    } else {
        v.signum() * ((v.abs() + 0.055) / 1.055).powf(2.4)
    }
}

fn times(m: [[f64; 3]; 3], v: [f64; 3]) -> [f64; 3] {
    m.map(|row| row[0] * v[0] + row[1] * v[1] + row[2] * v[2])
}

fn oklab(l: f64, a: f64, b: f64) -> [f64; 3] {
    let lms = times(
        [
            [1.0, 0.396_337_777_4, 0.215_803_757_3],
            [1.0, -0.105_561_345_8, -0.063_854_172_8],
            [1.0, -0.089_484_177_5, -1.291_485_548],
        ],
        [l.clamp(0.0, 1.0), a, b],
    );
    times(
        [
            [4.076_741_662_1, -3.307_711_591_3, 0.230_969_929_2],
            [-1.268_438_004_6, 2.609_757_401_1, -0.341_319_396_5],
            [-0.004_196_086_3, -0.703_418_614_7, 1.707_614_701],
        ],
        lms.map(|v| v * v * v),
    )
    .map(encode)
}

/// CIE Lab with the white of D50.
fn lab(l: f64, a: f64, b: f64) -> [f64; 3] {
    let y = (l.clamp(0.0, 100.0) + 16.0) / 116.0;
    let f = |t: f64| {
        if t > 6.0 / 29.0 {
            t * t * t
        } else {
            (t - 16.0 / 116.0) * 3.0 * (6.0f64 / 29.0).powi(2)
        }
    };
    let xyz = [
        f(y + a / 500.0) * 0.964_22,
        f(y),
        f(y - b / 200.0) * 0.825_21,
    ];
    // To D65 and linear sRGB in one step.
    times(
        [
            [3.133_856_1, -1.616_866_7, -0.490_614_6],
            [-0.978_768_4, 1.916_141_5, 0.033_454],
            [0.071_945_3, -0.228_991_4, 1.405_242_7],
        ],
        xyz,
    )
    .map(encode)
}

fn from_p3(v: [f64; 3]) -> [f64; 3] {
    times(
        [
            [1.224_940_2, -0.224_940_2, 0.0],
            [-0.042_056_9, 1.042_056_9, 0.0],
            [-0.019_637_6, -0.078_636_1, 1.098_273_5],
        ],
        v,
    )
    .map(encode)
}

// Keep native P3 coordinates, including values outside the sRGB gamut.
fn input_p3(text: &str) -> Option<Rgba> {
    if text.len() > 200 {
        return None;
    }
    let lower = text.trim_ascii().to_ascii_lowercase();
    let inner = lower.strip_prefix("color(")?.strip_suffix(')')?;
    if inner.split_ascii_whitespace().next()? != "display-p3" {
        return None;
    }
    function("color", inner, true)
}

/// The sRGB swatch of a colour control, with opaque black for invalid values.
pub fn input_srgb(text: &str, alpha: bool) -> [u8; 4] {
    let mut rgba = parse(text).unwrap_or([0.0, 0.0, 0.0, 1.0]);
    if !alpha {
        rgba[3] = 1.0;
    }
    rgba.map(|v| (v * 255.0).round() as u8)
}

/// Serialize a color control, with optional transparency and Display P3.
pub fn input_color(text: &str, alpha: bool, p3: bool) -> String {
    if !alpha && !p3 {
        let [r, g, b, _] = input_srgb(text, false);
        return format!("#{r:02x}{g:02x}{b:02x}");
    }
    let direct = if p3 { input_p3(text) } else { None };
    let [r, g, b, a] = direct
        .or_else(|| parse(text))
        .unwrap_or([0.0, 0.0, 0.0, 1.0]);
    let rgb = [r, g, b].map(f64::from);
    let channels = if p3 && direct.is_none() {
        times(
            [
                [0.822_461_97, 0.177_538_03, 0.0],
                [0.033_194_2, 0.966_805_8, 0.0],
                [0.017_082_63, 0.072_397_44, 0.910_519_93],
            ],
            rgb.map(decode),
        )
        .map(encode)
    } else if p3 {
        rgb
    } else {
        rgb.map(|v| (v * 255.0).round() / 255.0)
    };
    let space = if p3 { "display-p3" } else { "srgb" };
    let [r, g, b] = channels.map(|v| if v.is_finite() { v as f32 } else { 0.0 });
    let opacity = if alpha && a < 1.0 {
        let a = if p3 { a } else { (a * 255.0).round() / 255.0 };
        format!(" / {a}")
    } else {
        String::new()
    };
    format!("color({space} {r} {g} {b}{opacity})")
}

/// As the getters of canvas styles return it.
pub fn show([r, g, b, a]: Rgba) -> String {
    let [r, g, b] = [r, g, b].map(|v| (v * 255.0).round() as u8);
    if a >= 1.0 {
        return format!("#{r:02x}{g:02x}{b:02x}");
    }
    // The shortest number that gives the same of 256 steps, as in CSS.
    let step = (a * 255.0).round();
    let short = (step / 255.0 * 100.0).round() / 100.0;
    let shown = if (short * 255.0).round() == step {
        short
    } else {
        (step / 255.0 * 1000.0).round() / 1000.0
    };
    format!("rgba({r}, {g}, {b}, {shown})")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn colors() {
        for (text, want) in [
            ("red", "#ff0000"),
            (" ReBeccaPurple\n", "#663399"),
            ("yellowgreen", "#9acd32"),
            ("#abc", "#aabbcc"),
            ("#abcd", "rgba(170, 187, 204, 0.867)"),
            ("#01020380", "rgba(1, 2, 3, 0.5)"),
            ("transparent", "rgba(0, 0, 0, 0)"),
            ("rgb(1,2,3)", "#010203"),
            ("rgba( 300 , -5, 2.6 , .5 )", "rgba(255, 0, 3, 0.5)"),
            ("rgb(10% 20% 30% / 40%)", "rgba(26, 51, 77, 0.4)"),
            ("hsl(120, 100%, 25%)", "#008000"),
            ("hsla(0.5turn 100% 50% / 1)", "#00ffff"),
            ("hwb(0 0% 0%)", "#ff0000"),
            ("oklch(0.628 0.2577 29.23)", "#ff0000"),
            ("oklab(1 0 0)", "#ffffff"),
            ("lab(100 0 0)", "#ffffff"),
            ("color(srgb 1 0.5 0)", "#ff8000"),
            ("color(display-p3 1 1 1)", "#ffffff"),
        ] {
            assert_eq!(parse(text).map(show).as_deref(), Some(want), "{text}");
        }
        for text in [
            "",
            "#",
            "#12",
            "#ggg",
            "#\u{e9}",
            "nocolor",
            "rgb()",
            "rgb(1,2)",
            "rgb(1 2 3 4)",
            "rgb(1,2,3",
            "rgb(1,2,3,)",
            "rgb(1,,2,3)",
            "rgb(nan,1,2)",
            "rgb(inf 0 0)",
            "rgb(1deg 2 3)",
            "color()",
            "color(x 1 2 3)",
            "hsl(1%,2%,3%)",
            "currentcolor",
            "rgb(1 2 3 / )",
            "rgb(1 2 3 / 1 / 2)",
        ] {
            assert_eq!(parse(text), None, "{text}");
        }
    }
}
