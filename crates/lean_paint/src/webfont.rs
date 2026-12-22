//! `@font-face`: WOFF and WOFF2 files, descriptors and face matching.

use std::cmp::Reverse;
use std::fmt;
use std::io::Read;
use std::sync::Arc;

/// Limit for an unpacked font file.
const MAX_FONT_BYTES: usize = 64 << 20;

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

/// The descriptors of an `@font-face` rule.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct FontFace {
    /// `font-family`, unquoted.
    pub family: String,
    /// `font-weight` as lowest and highest weight. Equal unless the font is
    /// variable.
    pub weight: (u16, u16),
    /// `font-style`.
    pub style: FontFaceStyle,
    /// `unicode-range` as first and last character of each range; empty for
    /// all characters. See [`parse_unicode_range`].
    pub unicode_range: Vec<(u32, u32)>,
}

impl FontFace {
    /// A regular face for all characters.
    pub fn new(family: impl Into<String>) -> Self {
        Self {
            family: family.into(),
            weight: (400, 400),
            style: FontFaceStyle::Normal,
            unicode_range: Vec::new(),
        }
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
    pub fn rank(&self, weight: u16, italic: bool) -> (u8, u8, u16) {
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
        (style, side, distance)
    }
}

/// The faces to use for a request, best first: all that share the best rank,
/// with later rules before earlier ones.
pub(crate) fn matching(faces: &[(u32, &WebFace)], weight: u16, italic: bool) -> Vec<u32> {
    let rank = |f: &WebFace| f.rank(weight, italic);
    let Some(best) = faces.iter().map(|f| rank(f.1)).min() else {
        return Vec::new();
    };
    let mut out: Vec<u32> = faces
        .iter()
        .filter(|f| rank(f.1) == best)
        .map(|f| f.0)
        .collect();
    out.sort_unstable_by_key(|i| Reverse(*i));
    out
}

#[cfg(test)]
mod tests {
    use super::*;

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
            size_axis: None,
            slant: None,
        };
        let pick = |have: &[u16], want: u16| {
            let faces: Vec<WebFace> = have
                .iter()
                .map(|w| make(*w, FontFaceStyle::Normal))
                .collect();
            let list: Vec<_> = (0u32..).zip(&faces).collect();
            have[matching(&list, want, false)[0] as usize]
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
        assert_eq!(matching(&list, 400, true), [1]);
        assert_eq!(matching(&list, 900, false), [0]);
        assert_eq!(matching(&[], 400, true), []);
    }
}
