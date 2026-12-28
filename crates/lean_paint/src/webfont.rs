//! `@font-face`: WOFF and WOFF2 files, descriptors and face matching.

use std::cmp::Reverse;
use std::fmt;
use std::io::Read;
use std::ops::Range;
use std::sync::Arc;

/// Limit for an unpacked font file.
const MAX_FONT_BYTES: usize = 64 << 20;
/// Points of a glyph. The tables of a font have 16 bits for the last one.
const MAX_POINTS: u32 = 1 << 16;

/// Why a font was rejected.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum FontError {
    /// The data is not TrueType, OpenType, WOFF or WOFF2, or it is damaged.
    Unsupported,
    /// The unpacked font would be larger than 64 MB.
    TooLarge,
}

impl fmt::Display for FontError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Unsupported => "unsupported or damaged font",
            Self::TooLarge => "font is too large",
        })
    }
}

impl std::error::Error for FontError {}

/// Unpacks WOFF and WOFF2 to TrueType or OpenType data. Other data is passed
/// through unchecked.
///
/// The functions that register fonts do this themselves. Call it on another
/// thread first to keep that work off the main thread.
pub fn unpack_font(data: Vec<u8>) -> Result<Vec<u8>, FontError> {
    match data.get(..4) {
        Some(b"wOFF") => unpack_woff(&data),
        Some(b"wOF2") => {
            let glyphs = glyph_tables(&data).ok_or(FontError::Unsupported)?;
            let unpacked = wuff::decompress_woff2_with_custom_brotli(&data, &mut |data, size| {
                if size > MAX_FONT_BYTES {
                    return Err(FontError::TooLarge.into());
                }
                let mut out = Vec::with_capacity(size);
                // One more than expected shows that there is too much data.
                brotli_decompressor::Decompressor::new(data, 4096)
                    .take(size as u64 + 1)
                    .read_to_end(&mut out)?;
                if out.len() != size {
                    return Err(FontError::Unsupported.into());
                }
                // `wuff` makes room for all points before it sees that they
                // are too many, with six times the bytes they have here.
                let mut tables = glyphs.iter().map(|t| out.get(t.clone()));
                if !tables.all(|t| t.and_then(has_few_points) == Some(true)) {
                    return Err(FontError::Unsupported.into());
                }
                Ok(out)
            });
            let font = unpacked.map_err(|_| FontError::Unsupported)?;
            if font.len() > MAX_FONT_BYTES {
                return Err(FontError::TooLarge);
            }
            Ok(font)
        }
        _ => Ok(data),
    }
}

fn u16_at(data: &[u8], at: usize) -> Option<u16> {
    Some(u16::from_be_bytes(*data.get(at..)?.first_chunk()?))
}

fn u32_at(data: &[u8], at: usize) -> Option<usize> {
    Some(u32::from_be_bytes(*data.get(at..)?.first_chunk()?) as usize)
}

/// Where the glyphs are in the unpacked data of a WOFF2 file, if they are
/// stored in the way of that format (section 5.1).
fn glyph_tables(data: &[u8]) -> Option<Vec<Range<usize>>> {
    const HEADER: usize = 48;
    let count = u16_at(data, 12)?;
    let mut rest = data.get(HEADER..)?;
    let mut found = Vec::new();
    let mut start = 0usize;
    for _ in 0..count {
        let flags = byte(&mut rest)?;
        let tag = match flags & 63 {
            10 => *b"glyf",
            11 => *b"loca",
            63 => {
                let (tag, after) = rest.split_first_chunk::<4>()?;
                rest = after;
                *tag
            }
            _ => [0; 4],
        };
        // The version of these two that means "as it is" is not 0.
        let version = flags >> 6;
        let changed = match &tag {
            b"glyf" | b"loca" => version == 0,
            _ => version != 0,
        };
        let mut size = base_128(&mut rest)?;
        if changed {
            size = base_128(&mut rest)?;
        }
        let end = start.checked_add(size)?;
        if changed && tag == *b"glyf" {
            found.push(start..end);
        }
        start = end;
    }
    Some(found)
}

/// Whether no glyph has more points than a font can have. `None` if the table
/// is cut off.
fn has_few_points(table: &[u8]) -> Option<bool> {
    const HEADER: usize = 36;
    let glyphs = usize::from(u16_at(table, 4)?);
    let rest = table.get(HEADER..)?;
    let (contours, rest) = rest.split_at_checked(u32_at(table, 8)?)?;
    let mut points = rest.get(..u32_at(table, 12)?)?;
    for contours in contours.as_chunks::<2>().0.iter().take(glyphs) {
        let contours = match u16::from_be_bytes(*contours) {
            // Made of other glyphs.
            u16::MAX => 0,
            n => n,
        };
        let mut sum = 0;
        for _ in 0..contours {
            sum += short(&mut points)?;
            if sum > MAX_POINTS {
                return Some(false);
            }
        }
    }
    Some(true)
}

fn byte(data: &mut &[u8]) -> Option<u8> {
    let (first, rest) = data.split_first()?;
    *data = rest;
    Some(*first)
}

/// A `UIntBase128` (WOFF2 section 4.1).
fn base_128(data: &mut &[u8]) -> Option<usize> {
    let mut out = 0u32;
    for _ in 0..5 {
        let b = byte(data)?;
        out = out.checked_mul(128)? | u32::from(b & 127);
        if b < 128 {
            return usize::try_from(out).ok();
        }
    }
    None
}

/// A `255UInt16` (WOFF2 section 6).
fn short(data: &mut &[u8]) -> Option<u32> {
    let more = |data: &mut &[u8]| byte(data).map(u32::from);
    Some(match byte(data)? {
        253 => more(data)? << 8 | more(data)?,
        254 => 506 + more(data)?,
        255 => 253 + more(data)?,
        b => u32::from(b),
    })
}

/// WOFF 1.0: a table directory of its own and tables packed with zlib.
fn unpack_woff(data: &[u8]) -> Result<Vec<u8>, FontError> {
    const HEADER: usize = 44;
    const ENTRY: usize = 20;
    struct Table {
        tag: usize,
        offset: usize,
        packed: usize,
        size: usize,
        checksum: usize,
    }
    let bad = FontError::Unsupported;
    let flavor = u32_at(data, 4).ok_or(bad)?;
    let count = usize::from(u16_at(data, 12).ok_or(bad)?);
    if count == 0 {
        return Err(bad);
    }
    let mut tables = Vec::with_capacity(count.min(data.len() / ENTRY));
    let mut total = 12 + 16 * count;
    for i in 0..count {
        let field = |n: usize| u32_at(data, HEADER + i * ENTRY + n * 4).ok_or(bad);
        let table = Table {
            tag: field(0)?,
            offset: field(1)?,
            packed: field(2)?,
            size: field(3)?,
            checksum: field(4)?,
        };
        total = total.saturating_add(table.size.saturating_add(3) & !3);
        if total > MAX_FONT_BYTES {
            return Err(FontError::TooLarge);
        }
        tables.push(table);
    }
    // Readers search the directory, so it has to be sorted.
    tables.sort_by_key(|t| t.tag);

    let mut out = Vec::with_capacity(total);
    let log = count.ilog2();
    out.extend((flavor as u32).to_be_bytes());
    for v in [count, 16 << log, log as usize, 16 * (count - (1 << log))] {
        out.extend((v as u16).to_be_bytes());
    }
    let mut offset = 12 + 16 * count;
    for t in &tables {
        for v in [t.tag, t.checksum, offset, t.size] {
            out.extend((v as u32).to_be_bytes());
        }
        offset += (t.size + 3) & !3;
    }
    for t in &tables {
        let start = out.len();
        let end = t.offset.checked_add(t.packed).ok_or(bad)?;
        let packed = data.get(t.offset..end).ok_or(bad)?;
        if t.packed == t.size {
            out.extend_from_slice(packed);
        } else {
            // Stops at the declared size, however much there is.
            flate2::read::ZlibDecoder::new(packed)
                .take(t.size as u64)
                .read_to_end(&mut out)
                .map_err(|_| bad)?;
        }
        if out.len() - start != t.size {
            return Err(bad);
        }
        out.resize(out.len().next_multiple_of(4), 0);
    }
    Ok(out)
}

/// The slant of a face, from the `font-style` descriptor.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub enum FontFaceStyle {
    /// `normal`
    #[default]
    Normal,
    /// `italic`
    Italic,
    /// `oblique`, with any angle
    Oblique,
}

/// CSS face metrics in ten-thousandths of an em, with zero meaning absent.
#[derive(Clone, Copy, Default, PartialEq, Eq, Hash, Debug)]
pub struct FaceMetrics([u16; 4]);

impl FaceMetrics {
    /// Size adjustment and ascent, descent and line-gap overrides as fractions.
    pub fn new(values: [Option<f32>; 4]) -> Self {
        Self(values.map(|v| v.map_or(0, |f| ((f * 10000.0).round() as u16).saturating_add(1))))
    }

    fn value(self, index: usize, em: f32, default: f32) -> f32 {
        match self.0[index] {
            0 => default,
            v => em * (f32::from(v - 1) / 10000.0),
        }
    }

    pub(crate) fn overrides_ascent_or_descent(self) -> bool {
        self.0[1] != 0 || self.0[2] != 0
    }

    pub(crate) fn size(self, size: f32) -> f32 {
        crate::fonts::clean_size(self.value(0, size, size))
    }

    pub(crate) fn line(self, size: f32, a: f32, d: f32, gap: f32) -> (f32, f32, f32) {
        (
            self.value(1, size, a),
            self.value(2, size, d),
            self.value(3, size, gap),
        )
    }
}

/// The descriptors of an `@font-face` rule.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct FontFace {
    /// CSS metric descriptors.
    pub metrics: FaceMetrics,
    /// `font-family`, unquoted.
    pub family: String,
    /// `font-weight` as lowest and highest weight. Equal unless the font is
    /// variable.
    pub weight: (u16, u16),
    /// `font-style`.
    pub style: FontFaceStyle,
    /// Range of `font-stretch` in tenths of a percent, see [`font_width`].
    pub width: (u16, u16),
    /// `unicode-range` as first and last character of each range; empty for
    /// all characters. See [`parse_unicode_range`].
    pub unicode_range: Vec<(u32, u32)>,
}

impl FontFace {
    /// A regular face for all characters.
    pub fn new(family: impl Into<String>) -> Self {
        Self {
            metrics: FaceMetrics::default(),
            family: family.into(),
            weight: (400, 400),
            width: (NORMAL_WIDTH, NORMAL_WIDTH),
            style: FontFaceStyle::Normal,
            unicode_range: Vec::new(),
        }
    }
}

/// [`font_width`] of 100%.
pub(crate) const NORMAL_WIDTH: u16 = 1000;

/// A `font-stretch` as a fraction (1 is normal) in the unit of [`FontFace::width`].
pub fn font_width(fraction: f32) -> u16 {
    (fraction * f32::from(NORMAL_WIDTH)).round() as u16
}

/// How well a range of widths fits, best first: the side, then the distance.
/// Narrow text looks at narrower faces first, wide text at wider ones.
pub fn width_rank((low, high): (u16, u16), width: u16) -> (u8, u16) {
    let narrow = width <= NORMAL_WIDTH;
    if low > width {
        (if narrow { 2 } else { 1 }, low - width)
    } else if high < width {
        (if narrow { 1 } else { 2 }, width - high)
    } else {
        (0, 0)
    }
}

/// Parses the value of a `unicode-range` descriptor, such as
/// `U+0025-00FF, u+4??`. Returns `None` if it is invalid.
pub fn parse_unicode_range(css: &str) -> Option<Vec<(u32, u32)>> {
    css.split(',')
        .map(|part| {
            let part = part.trim();
            let digits = part.strip_prefix("U+").or(part.strip_prefix("u+"))?;
            let hex = |s: &str| {
                let valid = (1..=6).contains(&s.len()) && s.bytes().all(|b| b.is_ascii_hexdigit());
                valid.then(|| u32::from_str_radix(s, 16).ok()).flatten()
            };
            let (from, to) = match digits.split_once('-') {
                Some((a, b)) => (hex(a)?, hex(b)?),
                None => {
                    let known = digits.trim_end_matches('?').len();
                    let wild = digits.len() - known;
                    if wild > 0 && known + wild > 6 {
                        return None;
                    }
                    // Without wildcards both are the same number.
                    let fill = |c: &str| hex(&(digits[..known].to_owned() + &c.repeat(wild)));
                    (fill("0")?, fill("F")?)
                }
            };
            (from <= to && to <= 0x10_FFFF).then_some((from, to))
        })
        .collect()
}

/// A registered face.
pub(crate) struct WebFace {
    /// `None` once the page that brought it is gone.
    pub data: Option<Arc<Vec<u8>>>,
    pub face: FontFace,
    /// Limits of the weight axis, if there is one.
    pub weight_axis: Option<(f32, f32)>,
    /// Limits of the width axis.
    pub width_axis: Option<(f32, f32)>,
    pub size_axis: Option<(f32, f32)>,
    /// Axis setting that slants the face, if it has one.
    pub slant: Option<([u8; 4], f32)>,
}

impl WebFace {
    /// Whether the unicode range includes a character.
    pub fn allows(&self, c: char) -> bool {
        let ranges = &self.face.unicode_range;
        ranges.is_empty() || ranges.iter().any(|r| (r.0..=r.1).contains(&(c as u32)))
    }

    /// Order of preference for a request (CSS Fonts 4 section 5.2); lowest
    /// first. Faces with equal ranks complement each other.
    pub fn rank(&self, width: u16, weight: u16, italic: bool) -> ((u8, u16), u8, u8, u16) {
        use FontFaceStyle::*;
        let style = match (italic, self.face.style) {
            (true, Italic) | (false, Normal) => 0,
            (_, Oblique) => 1,
            _ => 2,
        };
        let (low, high) = self.face.weight;
        let (side, distance) = if (low..=high).contains(&weight) {
            (0, 0)
        } else if low > weight {
            // Medium weights look up to 500 first, light ones down first.
            let side = match weight {
                400..=500 if low <= 500 => 1,
                400..=500 => 3,
                0..400 => 2,
                _ => 1,
            };
            (side, low - weight)
        } else {
            (if weight < 400 { 1 } else { 2 }, weight - high)
        };
        (width_rank(self.face.width, width), style, side, distance)
    }
}

/// Best first, later rules first on ties. Keep fallback ranks for characters
/// outside the better faces' unicode ranges, as in the shell's font selection.
pub(crate) fn matching(
    faces: &[(u32, &WebFace)],
    width: u16,
    weight: u16,
    italic: bool,
) -> Vec<u32> {
    let rank = |f: &WebFace| f.rank(width, weight, italic);
    let full = faces
        .iter()
        .filter(|f| f.1.face.unicode_range.is_empty())
        .map(|f| rank(f.1))
        .min();
    let mut out: Vec<_> = faces
        .iter()
        .map(|&(i, face)| (rank(face), Reverse(i)))
        .filter(|(r, _)| full.is_none_or(|limit| *r <= limit))
        .collect();
    out.sort_unstable();
    out.into_iter().map(|(_, Reverse(i))| i).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 64 MB of points in one glyph took 384 MB more.
    #[test]
    fn glyphs_have_as_many_points_as_a_font_can_count() {
        let table = |contours: &[u16], points: &[u8]| {
            let mut out = vec![0; 36];
            out[4..6].copy_from_slice(&(contours.len() as u16).to_be_bytes());
            out[8..12].copy_from_slice(&(contours.len() as u32 * 2).to_be_bytes());
            out[12..16].copy_from_slice(&(points.len() as u32).to_be_bytes());
            out.extend(contours.iter().flat_map(|c| c.to_be_bytes()));
            out.extend(points);
            out
        };
        // 253 and two bytes: 0x8000 points each.
        let half = [253, 0x80, 0];
        assert_eq!(has_few_points(&table(&[2], &half.repeat(2))), Some(true));
        assert_eq!(has_few_points(&table(&[3], &half.repeat(3))), Some(false));
        // Not of one glyph, and one that is made of others.
        let glyphs = [2, u16::MAX, 0, 2];
        assert_eq!(has_few_points(&table(&glyphs, &half.repeat(4))), Some(true));
        assert_eq!(has_few_points(&table(&[3], &half.repeat(2))), None);
        assert_eq!(has_few_points(&[0; 20]), None);
        assert_eq!(short(&mut &[254, 9][..]), Some(515));
        assert_eq!(short(&mut &[255, 9][..]), Some(262));
        assert_eq!(short(&mut &[252][..]), Some(252));
    }

    #[test]
    fn glyph_tables_are_found_in_the_directory() {
        let file = |count: u8, directory: &[u8]| {
            let mut out = vec![0; 48];
            out[13] = count;
            out.extend(directory);
            glyph_tables(&out)
        };
        // `head` with 54 bytes, `glyf` with 200 and `loca` with none, both
        // changed, and one more by name, as it is.
        let directory = [
            &[1, 54, 10, 0x82, 0x00, 0x81, 0x48, 11, 9, 0][..],
            &[63 | 3 << 6],
            b"glyf",
            &[7],
        ];
        assert_eq!(file(4, &directory.concat()), Some(vec![54..254]));
        assert_eq!(file(5, &directory.concat()), None);
        assert_eq!(base_128(&mut &[0xFF; 9][..]), None);
    }

    #[test]
    fn unicode_ranges() {
        let parse = parse_unicode_range;
        assert_eq!(
            parse("U+26, u+0-7F , U+0025-00FF, u+4??"),
            Some(vec![(0x26, 0x26), (0, 0x7F), (0x25, 0xFF), (0x400, 0x4FF)])
        );
        assert_eq!(parse("U+??????"), None);
        assert_eq!(parse("U+10????"), Some(vec![(0x10_0000, 0x10_FFFF)]));
        for bad in [
            "",
            "26",
            "U+",
            "U+12-",
            "U+5-4",
            "U+110000",
            "U+1234567",
            "U+ü?",
            "U+4?5",
        ] {
            assert_eq!(parse(bad), None, "{bad}");
        }
    }

    #[test]
    fn weights_are_matched_like_css() {
        let make = |weight: u16, style| WebFace {
            data: None,
            face: FontFace {
                weight: (weight, weight),
                style,
                ..FontFace::new("x")
            },
            weight_axis: None,
            width_axis: None,
            size_axis: None,
            slant: None,
        };
        let pick = |have: &[u16], want: u16| {
            let faces: Vec<WebFace> = have
                .iter()
                .map(|w| make(*w, FontFaceStyle::Normal))
                .collect();
            let list: Vec<_> = (0u32..).zip(&faces).collect();
            have[matching(&list, 1000, want, false)[0] as usize]
        };
        assert_eq!(pick(&[300, 500, 700], 400), 500);
        assert_eq!(pick(&[300, 600], 400), 300);
        assert_eq!(pick(&[600, 900], 450), 600);
        assert_eq!(pick(&[200, 400], 300), 200);
        assert_eq!(pick(&[400, 700], 300), 400);
        assert_eq!(pick(&[400, 900], 600), 900);
        assert_eq!(pick(&[300, 400], 700), 400);
        // Style comes before weight.
        let faces = [
            make(400, FontFaceStyle::Normal),
            make(900, FontFaceStyle::Oblique),
        ];
        let list: Vec<_> = (0u32..).zip(&faces).collect();
        assert_eq!(matching(&list, 1000, 400, true), [1]);
        assert_eq!(matching(&list, 1000, 900, false), [0]);
        assert_eq!(matching(&[], 1000, 400, true), []);

        let mut subset = make(700, FontFaceStyle::Normal);
        subset.face.unicode_range = vec![(0, 255)];
        let list = [(0, &subset), (1, &faces[0]), (2, &faces[1])];
        assert_eq!(matching(&list, 1000, 700, false), [0, 1]);
    }

    #[test]
    fn widths_are_matched_like_css() {
        let pick = |have: &[(u16, u16)], want: f32| {
            let want = font_width(want);
            have.iter()
                .min_by_key(|r| width_rank(**r, want))
                .map(|r| r.0)
        };
        let one = |w: u16| (w, w);
        assert_eq!(pick(&[one(750), one(1000), one(1250)], 1.0), Some(1000));
        assert_eq!(pick(&[one(750), one(1250)], 1.0), Some(750));
        assert_eq!(pick(&[one(1250), one(1500)], 0.75), Some(1250));
        assert_eq!(pick(&[one(500), one(750), one(1000)], 0.875), Some(750));
        assert_eq!(pick(&[one(1000), one(1500)], 1.25), Some(1500));
        assert_eq!(pick(&[one(750), one(1000)], 1.25), Some(1000));
        assert_eq!(pick(&[one(1000), (500, 900)], 0.625), Some(500));
        assert_eq!(
            (font_width(-1.0), font_width(f32::NAN), font_width(1e9)),
            (0, 0, u16::MAX)
        );
        // Width comes before style.
        let make = |width: u16, style| WebFace {
            data: None,
            face: FontFace {
                width: one(width),
                style,
                ..FontFace::new("x")
            },
            weight_axis: None,
            width_axis: None,
            size_axis: None,
            slant: None,
        };
        let faces = [
            make(1000, FontFaceStyle::Normal),
            make(750, FontFaceStyle::Italic),
        ];
        let list: Vec<_> = (0u32..).zip(&faces).collect();
        assert_eq!(matching(&list, 750, 400, false), [1]);
        assert_eq!(matching(&list, 1000, 400, true), [0]);
    }
}
