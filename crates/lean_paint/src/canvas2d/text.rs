//! Lines of text for a canvas.

use super::types::{CanvasFont, CanvasTextMetrics};
use crate::fonts::{FontContext, FontFamily, FontId, FontRequest};
use crate::shape::{visual_order, BaseDirection, ShapeOptions, ShapedRun};
use std::collections::HashMap;

/// Size of small capitals, as in layout.
const SMALL: f32 = 0.8;

/// A font with its families looked up.
pub(super) struct Font {
    pub style: CanvasFont,
    request: FontRequest,
}

/// A glyph relative to the start of the line, y down.
pub(super) struct Placed {
    pub font: FontId,
    pub id: u16,
    pub size: f32,
    pub x: f32,
    pub y: f32,
}

pub(super) struct Line {
    pub glyphs: Vec<Placed>,
    pub width: f32,
}

/// The entries of a CSS `font-family` list.
fn families(list: &str) -> Vec<FontFamily> {
    let mut out = Vec::new();
    let mut chars = list.chars();
    loop {
        let (mut name, mut quoted, mut more) = (String::new(), false, false);
        while let Some(c) = chars.next() {
            match c {
                ',' => {
                    more = true;
                    break;
                }
                '"' | '\'' => {
                    quoted = true;
                    name.clear();
                    name.extend(chars.by_ref().take_while(|d| *d != c));
                }
                '\\' => name.extend(chars.next()),
                _ if quoted => {}
                c => name.push(c),
            }
        }
        if quoted {
            out.push(FontFamily::Named(name));
        } else if !name.trim().is_empty() {
            // Unquoted names are words with one space between them.
            let words: Vec<&str> = name.split_ascii_whitespace().collect();
            out.push(FontFamily::from_css(&words.join(" ")));
        }
        if !more || out.len() >= 32 {
            return out;
        }
    }
}

impl Font {
    pub fn new(style: &CanvasFont) -> Self {
        Self {
            request: FontRequest::new(families(&style.families))
                .with_weight(style.weight.clamp(1, 1000))
                .with_width(style.stretch)
                .with_italic(style.italic),
            style: style.clone(),
        }
    }

    pub fn is_visible(&self) -> bool {
        self.style.size > 0.0 && self.style.size.is_finite()
    }

    pub fn line(&self, text: &str, fonts: &FontContext) -> Line {
        let s = &self.style;
        let clean = |v: f32| {
            if v.is_finite() {
                v.clamp(-1e5, 1e5)
            } else {
                0.0
            }
        };
        let features: Vec<_> = s.caps_features.iter().map(|&tag| crate::FontFeature { tag, value: 1 }).collect();
        let options = ShapeOptions {
            features: &features,
            direction: match s.rtl {
                true => BaseDirection::Rtl,
                false => BaseDirection::Ltr,
            },
            kerning: s.kerning,
            ligatures: s.ligatures,
            letter_spacing: clean(s.letter_spacing),
            word_spacing: clean(s.word_spacing),
            ..ShapeOptions::default()
        };
        let mut runs: Vec<ShapedRun> = Vec::new();
        let mut shape = |text: &str, size: f32| {
            runs.extend(fonts.shape_with(text, &self.request, size, &options));
        };
        if s.all_small_caps {
            shape(&text.to_uppercase(), s.size * SMALL);
        } else if s.small_caps && text.chars().any(char::is_lowercase) {
            let mut rest = text;
            while !rest.is_empty() {
                let small = rest.starts_with(char::is_lowercase);
                let end = rest.find(|c: char| c.is_lowercase() != small);
                let (part, next) = rest.split_at(end.unwrap_or(rest.len()));
                match small {
                    true => shape(&part.to_uppercase(), s.size * SMALL),
                    false => shape(part, s.size),
                }
                rest = next;
            }
        } else {
            shape(text, s.size);
        }
        let levels: Vec<u8> = runs.iter().map(|r| r.bidi_level).collect();
        let mut line = Line {
            glyphs: Vec::with_capacity(runs.iter().map(|r| r.glyphs.len()).sum()),
            width: 0.0,
        };
        for i in visual_order(&levels) {
            let run = &runs[i];
            for g in &run.glyphs {
                line.glyphs.push(Placed {
                    font: run.font_id,
                    id: g.id,
                    size: run.size_px,
                    x: line.width + g.x_offset,
                    y: g.y_offset,
                });
                line.width += g.x_advance;
            }
        }
        line
    }

    /// From the anchor to the start of the line and to its baseline, before
    /// it is made narrower.
    pub fn anchor(&self, width: f32, fonts: &FontContext) -> (f32, f32) {
        let s = &self.style;
        let x = match (s.align, s.rtl) {
            (4, _) => -width / 2.0,
            (0, false) | (1, true) | (2, _) => 0.0,
            _ => -width,
        };
        if s.baseline == 0 {
            return (x, 0.0);
        }
        let m = fonts.primary_metrics(&self.request, s.size);
        // The em square divided as the font divides its line.
        let all = m.ascent + m.descent;
        let up = if all > 0.0 {
            m.ascent / all * s.size
        } else {
            s.size * 0.8
        };
        let down = s.size - up;
        let y = match s.baseline {
            1 => up,
            2 => m.ascent * 0.8,
            3 => (up - down) / 2.0,
            4 => -m.descent,
            _ => -down,
        };
        (x, y)
    }
}

/// Measures a line of text as [`CanvasCommand::Text`](crate::CanvasCommand::Text)
/// draws it. Alignment and baseline of the font do not matter: all distances
/// are from the left end of the alphabetic baseline.
pub fn measure_canvas_text(
    fonts: &FontContext,
    font: &CanvasFont,
    text: &str,
) -> CanvasTextMetrics {
    let font = Font::new(font);
    if !font.is_visible() {
        return CanvasTextMetrics::default();
    }
    let line = font.line(text, fonts);
    let m = fonts.primary_metrics(&font.request, font.style.size);
    let mut ink: Option<[f32; 4]> = None;
    // Texts repeat their letters.
    let mut boxes: HashMap<(u32, u16, u32), Option<[f32; 4]>> = HashMap::new();
    for g in &line.glyphs {
        let known = boxes.entry((g.font.0, g.id, g.size.to_bits()));
        let b = *known.or_insert_with(|| {
            let shared = fonts.share(g.font)?;
            if shared.has_bitmap(g.id) {
                // Pictures fill the square of the font.
                return Some([0.0, -m.ascent, g.size, m.descent]);
            }
            let b = shared.glyph_path(g.id, g.size)?.compute_tight_bounds()?;
            Some([b.left(), b.top(), b.right(), b.bottom()])
        });
        if let Some(b) = b {
            let b = [b[0] + g.x, b[1] + g.y, b[2] + g.x, b[3] + g.y];
            ink = Some(ink.map_or(b, |i| {
                [
                    i[0].min(b[0]),
                    i[1].min(b[1]),
                    i[2].max(b[2]),
                    i[3].max(b[3]),
                ]
            }));
        }
    }
    let [l, t, r, b] = ink.unwrap_or_default().map(f64::from);
    // No minus zeros.
    CanvasTextMetrics {
        width: line.width.into(),
        ink: [0.0 - l, r, 0.0 - t, b],
        font: [m.ascent.into(), m.descent.into()],
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fonts::GenericFamily;

    #[test]
    fn family_lists_follow_css() {
        let named = |s: &str| FontFamily::Named(s.into());
        assert_eq!(
            families("Fira  Sans, \"serif\", 'a, b',serif, "),
            [
                named("Fira Sans"),
                named("serif"),
                named("a, b"),
                FontFamily::Generic(GenericFamily::Serif)
            ]
        );
        assert!(families("").is_empty() && families(" , ,").is_empty());
        assert_eq!(families("\"open"), [named("open")]);
    }
}
