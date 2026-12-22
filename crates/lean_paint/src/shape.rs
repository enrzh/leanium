//! Turning text into positioned glyphs.
//!
//! Text is split where the font, script or bidi level changes. Each piece is
//! shaped once and becomes a [`ShapedRun`].

use crate::fonts::{clean_size, FontContext, FontId, FontRequest, Inner};
use harfrust::{Direction, Feature, Script, ShapePlan, ShaperFont, Tag};
use std::ops::Range;
use std::sync::Arc;
use unicode_segmentation::UnicodeSegmentation;

/// One shaped glyph, in CSS pixels.
#[derive(Clone, Copy, PartialEq, Debug)]
pub struct Glyph {
    /// How far the pen moves after this glyph.
    pub x_advance: f32,
    /// Shift from the pen position, positive is right.
    pub x_offset: f32,
    /// Shift from the baseline, positive is down.
    pub y_offset: f32,
    /// Byte offset, in the shaped text, of the cluster this glyph belongs to.
    pub cluster: u32,
    /// Glyph id in the run's font.
    pub id: u16,
    /// True if breaking the line before this glyph's cluster could change
    /// shapes, as inside an Arabic word. Shape both parts again in that case.
    pub unsafe_to_break: bool,
}

/// A stretch of text in one font, script and direction.
#[derive(Clone, PartialEq, Debug)]
pub struct ShapedRun {
    /// The font of all glyphs.
    pub font_id: FontId,
    /// The font size.
    pub size_px: f32,
    /// Glyphs from left to right, also in right-to-left runs.
    pub glyphs: Vec<Glyph>,
    /// The bytes of the text passed to `shape` that this run covers.
    pub text_range: Range<usize>,
    /// Sum of all glyph advances.
    pub advance: f32,
    /// Height above the baseline, positive.
    pub ascent: f32,
    /// Depth below the baseline, positive.
    pub descent: f32,
    /// Extra space the font asks for between lines.
    pub line_gap: f32,
    /// Unicode bidi embedding level; odd levels run right to left.
    pub bidi_level: u8,
}

/// Paragraph direction for the bidi algorithm.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub enum BaseDirection {
    /// CSS `direction: ltr`.
    #[default]
    Ltr,
    /// CSS `direction: rtl`.
    Rtl,
    /// From the first strong character (CSS `unicode-bidi: plaintext`).
    Auto,
}

/// Text properties that affect shaping but not font choice.
#[derive(Clone, Copy, PartialEq, Debug)]
pub struct ShapeOptions {
    /// Paragraph direction.
    pub direction: BaseDirection,
    /// Extra space after each cluster, in pixels. Turns ligatures off if not zero.
    pub letter_spacing: f32,
    /// Extra space after each space character, in pixels.
    pub word_spacing: f32,
    /// Pair kerning.
    pub kerning: bool,
    /// Standard ligatures.
    pub ligatures: bool,
}

impl Default for ShapeOptions {
    fn default() -> Self {
        Self {
            direction: BaseDirection::Ltr,
            letter_spacing: 0.0,
            word_spacing: 0.0,
            kerning: true,
            ligatures: true,
        }
    }
}

struct Item {
    range: Range<usize>,
    font: FontId,
    script: Script,
    level: u8,
}

impl FontContext {
    /// Shapes text with default options. See [`shape_with`](Self::shape_with).
    pub fn shape(&self, text: &str, request: &FontRequest, size_px: f32) -> Vec<ShapedRun> {
        self.shape_with(text, request, size_px, &ShapeOptions::default())
    }

    /// Shapes text into runs, in logical order. [`visual_order`] gives the
    /// order to place them on a line.
    ///
    /// Together the runs cover the whole text. The result is empty only for
    /// empty text or if no font could be loaded. Control characters,
    /// including tabs and newlines, take no space; layout handles them.
    pub fn shape_with(
        &self,
        text: &str,
        request: &FontRequest,
        size_px: f32,
        options: &ShapeOptions,
    ) -> Vec<ShapedRun> {
        // Clusters are 32-bit offsets.
        if text.is_empty() || text.len() > u32::MAX as usize {
            return Vec::new();
        }
        let size = clean_size(size_px);
        let inner = &mut *self.inner.borrow_mut();
        let stack = inner.stack(request);
        let items = itemize(inner, stack, text, options.direction);
        let lang = inner.stack_lang(stack);
        let mut runs = Vec::with_capacity(items.len());
        for item in items {
            let font = inner.sized(item.font, size);
            runs.extend(shape_item(
                inner,
                text,
                &item,
                font,
                size,
                lang.as_ref(),
                options,
            ));
        }
        runs
    }
}

fn itemize(inner: &mut Inner, stack: usize, text: &str, direction: BaseDirection) -> Vec<Item> {
    // Most text: ASCII in one font, left to right.
    if text.is_ascii() && direction != BaseDirection::Rtl {
        if let Some(font) = inner.ascii_font(stack) {
            return vec![Item {
                range: 0..text.len(),
                font,
                script: script(b"Latn"),
                level: 0,
            }];
        }
    }
    let levels = bidi_levels(text, direction);
    let mut items: Vec<Item> = Vec::new();
    let mut last_script = None;
    for (start, cluster) in text.grapheme_indices(true) {
        let end = start + cluster.len();
        let Some(font) = inner.font_for_cluster(stack, cluster) else {
            return Vec::new();
        };
        let level = levels.as_ref().map_or(0, |l| l[start]);
        let own = cluster
            .chars()
            .map(|c| harfrust::unicode::script(c as u32))
            .find(|s| ![Script::COMMON, Script::INHERITED, Script::UNKNOWN].contains(s));
        if let (Some(s), None) = (own, last_script) {
            // Leading punctuation takes the first real script.
            for item in &mut items {
                item.script = s;
            }
        }
        last_script = own.or(last_script);
        let script = last_script.unwrap_or(script(b"Latn"));
        match items.last_mut() {
            Some(i) if i.font == font && i.script == script && i.level == level => {
                i.range.end = end;
            }
            _ => items.push(Item {
                range: start..end,
                font,
                script,
                level,
            }),
        }
    }
    items
}

fn script(tag: &[u8; 4]) -> Script {
    Script::from_iso15924_tag(Tag::new(tag)).unwrap_or(Script::COMMON)
}

/// Levels per byte, or `None` if everything is at level zero.
fn bidi_levels(text: &str, direction: BaseDirection) -> Option<Vec<u8>> {
    // Right-to-left scripts and bidi controls start at U+0590.
    let plain = text.chars().all(|c| {
        let c = c as u32;
        c < 0x590
            || (0x900..0x200E).contains(&c)
            || (0x2070..0xFB00).contains(&c)
            || (0x1F000..0x20_0000).contains(&c)
    });
    if plain && direction != BaseDirection::Rtl {
        return None;
    }
    let base = match direction {
        BaseDirection::Ltr => Some(unicode_bidi::Level::ltr()),
        BaseDirection::Rtl => Some(unicode_bidi::Level::rtl()),
        BaseDirection::Auto => None,
    };
    let info = unicode_bidi::BidiInfo::new(text, base);
    Some(info.levels.iter().map(|l| l.number()).collect())
}

fn shape_item(
    inner: &mut Inner,
    text: &str,
    item: &Item,
    font_id: FontId,
    size: f32,
    lang: Option<&harfrust::Language>,
    options: &ShapeOptions,
) -> Option<ShapedRun> {
    const MAX_PLANS: usize = 8;
    let mut buffer = inner.buffer.take().unwrap_or_default();
    let loaded = inner.load(font_id)?;
    let font = loaded.font.clone();
    let rtl = item.level % 2 == 1;
    let direction = if rtl {
        Direction::RightToLeft
    } else {
        Direction::LeftToRight
    };

    let kerning = options.kerning;
    let ligatures = options.ligatures && options.letter_spacing == 0.0;
    let feature_key = u8::from(kerning) | u8::from(ligatures) << 1;
    let mut features = Vec::new();
    if !kerning {
        features.push(Feature::new(Tag::new(b"kern"), 0, ..));
    }
    if !ligatures {
        features.push(Feature::new(Tag::new(b"liga"), 0, ..));
        features.push(Feature::new(Tag::new(b"clig"), 0, ..));
    }
    let known = loaded
        .plans
        .iter()
        .zip(&loaded.plan_features)
        .position(|(p, f)| {
            *f == feature_key
                && p.direction() == direction
                && p.script() == Some(item.script)
                && p.language() == lang
        });
    let plan = match known {
        Some(i) => loaded.plans[i].clone(),
        None => {
            let plan = Arc::new(ShapePlan::new(
                &font,
                direction,
                Some(item.script),
                lang,
                &features,
            ));
            if loaded.plans.len() >= MAX_PLANS {
                loaded.plans.remove(0);
                loaded.plan_features.remove(0);
            }
            loaded.plans.push(plan.clone());
            loaded.plan_features.push(feature_key);
            plan
        }
    };

    buffer.reset();
    buffer.set_direction(direction);
    buffer.set_script(Some(item.script));
    buffer.set_language(lang.cloned());
    // Neighbouring text lets Arabic letters join across a font change.
    buffer.set_pre_context(&text[..item.range.start]);
    buffer.set_post_context(&text[item.range.end..]);
    for (i, c) in text[item.range.clone()].char_indices() {
        // Fonts have no useful glyphs for control characters.
        let c = if c.is_control() { '\u{200B}' } else { c };
        buffer.push(c as u32, (item.range.start + i) as u32);
    }
    let shape_options = harfrust::ShapeOptions::new()
        .plan(Some(&plan))
        .features(&features)
        .point_size((size > 0.0).then_some(size));
    let shaped = harfrust::shape(&ShaperFont::new(&font), &mut buffer, shape_options);

    let line = font.metrics().scaled_f32(size).h_line();
    let (ascent, descent, line_gap) = line.map_or((size * 0.8, size * 0.2, 0.0), |l| {
        (
            l.ascender.max(0.0),
            (-l.descender).max(0.0),
            l.line_gap.max(0.0),
        )
    });
    let scale = size / f32::from(font.units_per_em().max(1));
    let mut glyphs = Vec::new();
    if shaped.is_ok() {
        glyphs.reserve_exact(buffer.len());
        let positions = buffer.glyph_positions();
        for (info, pos) in buffer.glyph_infos().iter().zip(positions) {
            glyphs.push(Glyph {
                id: u16::try_from(info.glyph_id).unwrap_or(0),
                x_advance: pos.x_advance as f32 * scale,
                x_offset: pos.x_offset as f32 * scale,
                y_offset: -(pos.y_offset as f32) * scale,
                cluster: info.cluster,
                unsafe_to_break: info.unsafe_to_break(),
            });
        }
    }
    add_spacing(&mut glyphs, text, options);
    inner.buffer = Some(buffer);
    Some(ShapedRun {
        font_id,
        size_px: size,
        advance: glyphs.iter().map(|g| g.x_advance).sum(),
        glyphs,
        text_range: item.range.clone(),
        ascent,
        descent,
        line_gap,
        bidi_level: item.level,
    })
}

fn add_spacing(glyphs: &mut [Glyph], text: &str, options: &ShapeOptions) {
    let clean = |v: f32| if v.is_finite() { v } else { 0.0 };
    let (letter, word) = (clean(options.letter_spacing), clean(options.word_spacing));
    if letter == 0.0 && word == 0.0 {
        return;
    }
    for i in 0..glyphs.len() {
        let cluster = glyphs[i].cluster;
        if glyphs.get(i + 1).is_some_and(|n| n.cluster == cluster) {
            continue;
        }
        let first = text.get(cluster as usize..).and_then(|t| t.chars().next());
        match first {
            Some(' ' | '\u{A0}') => glyphs[i].x_advance += letter + word,
            Some(c) if !crate::fonts::is_ignorable(c) => glyphs[i].x_advance += letter,
            _ => {}
        }
    }
}

impl ShapedRun {
    /// True if the run reads from right to left.
    pub fn is_rtl(&self) -> bool {
        self.bidi_level % 2 == 1
    }

    /// Start offsets of the clusters, in text order. A line can only break,
    /// and a caret can only stand, at one of these or at the end of the run.
    pub fn cluster_boundaries(&self) -> Vec<usize> {
        let mut out: Vec<usize> = self.glyphs.iter().map(|g| g.cluster as usize).collect();
        if self.is_rtl() {
            out.reverse();
        }
        out.dedup();
        out
    }

    /// Clusters in text order as (start, end, advance).
    fn clusters(&self) -> impl Iterator<Item = (usize, usize, f32)> + '_ {
        let n = self.glyphs.len();
        let at = move |i: usize| {
            if self.is_rtl() {
                &self.glyphs[n - 1 - i]
            } else {
                &self.glyphs[i]
            }
        };
        let mut i = 0;
        std::iter::from_fn(move || {
            if i >= n {
                return None;
            }
            let start = at(i).cluster;
            let mut advance = 0.0;
            while i < n && at(i).cluster == start {
                advance += at(i).x_advance;
                i += 1;
            }
            let end = if i < n {
                at(i).cluster as usize
            } else {
                self.text_range.end
            };
            Some((start as usize, end, advance))
        })
    }

    /// Width of the text from the start of the run up to `byte_offset`
    /// (an offset into the shaped text). Offsets inside a cluster, such as a
    /// ligature, get a share by byte count.
    pub fn advance_to(&self, byte_offset: usize) -> f32 {
        let mut sum = 0.0;
        for (start, end, advance) in self.clusters() {
            if byte_offset >= end {
                sum += advance;
                continue;
            }
            if byte_offset > start {
                sum += advance * (byte_offset - start) as f32 / (end - start) as f32;
            }
            break;
        }
        sum
    }

    /// The last cluster boundary whose text still fits in `width`, for
    /// breaking inside a word. Returns the end of the run if all of it fits.
    pub fn offset_for_width(&self, width: f32) -> usize {
        let mut sum = 0.0;
        for (start, _, advance) in self.clusters() {
            sum += advance;
            // Tolerates rounding when `width` came from adding the same advances.
            if sum > width + 0.01 {
                return start;
            }
        }
        self.text_range.end
    }

    /// Splits the run before `byte_offset` without shaping again.
    ///
    /// Returns `None` if that is not a cluster boundary strictly inside the
    /// run, or if the parts have to be shaped again because shapes interact
    /// there.
    pub fn split_at(&self, byte_offset: usize) -> Option<(ShapedRun, ShapedRun)> {
        let offset = u32::try_from(byte_offset).ok()?;
        if byte_offset <= self.text_range.start || byte_offset >= self.text_range.end {
            return None;
        }
        let at_break = self.glyphs.iter().find(|g| g.cluster == offset)?;
        if at_break.unsafe_to_break {
            return None;
        }
        let part = |range: Range<usize>| {
            let glyphs: Vec<Glyph> = self
                .glyphs
                .iter()
                .filter(|g| range.contains(&(g.cluster as usize)))
                .copied()
                .collect();
            ShapedRun {
                advance: glyphs.iter().map(|g| g.x_advance).sum(),
                glyphs,
                text_range: range,
                ..self.clone_header()
            }
        };
        Some((
            part(self.text_range.start..byte_offset),
            part(byte_offset..self.text_range.end),
        ))
    }

    fn clone_header(&self) -> ShapedRun {
        ShapedRun {
            glyphs: Vec::new(),
            text_range: 0..0,
            ..*self
        }
    }
}

/// Order in which to place runs on a line from left to right, given their
/// bidi levels in logical order (UAX #9 rule L2).
pub fn visual_order(levels: &[u8]) -> Vec<usize> {
    let mut order: Vec<usize> = (0..levels.len()).collect();
    let Some(max) = levels.iter().copied().max() else {
        return order;
    };
    // Usual case: everything left to right.
    let Some(lowest_odd) = levels.iter().copied().filter(|l| l % 2 == 1).min() else {
        return order;
    };
    for level in (lowest_odd..=max).rev() {
        let mut i = 0;
        while i < levels.len() {
            if levels[order[i]] < level {
                i += 1;
                continue;
            }
            let start = i;
            while i < levels.len() && levels[order[i]] >= level {
                i += 1;
            }
            order[start..i].reverse();
        }
    }
    order
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn visual_order_follows_l2() {
        assert_eq!(visual_order(&[0, 0]), [0, 1]);
        assert_eq!(visual_order(&[0, 1, 1, 0]), [0, 2, 1, 3]);
        // A number inside right-to-left text keeps its own direction.
        assert_eq!(visual_order(&[1, 2, 1]), [2, 1, 0]);
        assert_eq!(visual_order(&[2, 1, 0]), [1, 0, 2]);
        assert!(visual_order(&[]).is_empty());
    }
}
