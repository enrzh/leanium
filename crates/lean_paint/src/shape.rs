//! Turning text into positioned glyphs.
//!
//! Text is split where the font, script or bidi level changes. Each piece is
//! shaped once and becomes a [`ShapedRun`].

use crate::features::FontFeature;
use crate::fonts::{clean_size, FontContext, FontId, FontRequest, Inner};
use crate::opened::{Plan, MAX_PLANS};
use harfrust::{Direction, Feature, Script, ShapePlan, ShaperFont, Tag};
use skrifa::raw::TableProvider;
use std::ops::Range;
use std::sync::Arc;
use unicode_segmentation::{GraphemeCursor, UnicodeSegmentation};

/// Extended grapheme clusters in logical order, with their byte offsets.
pub fn graphemes(text: &str) -> impl DoubleEndedIterator<Item = (usize, &str)> + '_ {
    text.grapheme_indices(true)
}

/// Whether what a reader takes for one letter (a grapheme cluster) ends, or the
/// text begins, at this offset.
pub fn is_letter_end(text: &str, at: usize) -> bool {
    text.is_char_boundary(at)
        && GraphemeCursor::new(at, text.len(), true)
            .is_boundary(text, 0)
            .unwrap_or(true)
}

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
    /// Whether this face has layered colour glyphs.
    pub has_layers: bool,
    /// The font of all glyphs.
    pub font_id: FontId,
    /// The font size.
    pub size_px: f32,
    /// Requested size before the selected face adjusted it.
    pub css_size: f32,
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
    /// The glyphs stand upright in a line that goes down. Their advances then
    /// lead down that line, and `y_offset` is from the pen down to the baseline
    /// of the glyph. `x_offset` starts at the baseline of letters that lie on
    /// their side.
    pub upright: bool,
    /// How much narrower than usual the glyphs have to be drawn; 1 if they fit.
    /// Only text from [`Orientation::Combined`] has anything else.
    pub stretch: f32,
}

/// How glyphs stand on their line (CSS `text-orientation` and
/// `text-combine-upright`).
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub enum Orientation {
    /// All along the line, as in horizontal text. In vertical lines they lie on
    /// their side.
    #[default]
    Along,
    /// For vertical lines: characters stand upright or lie on their side as
    /// their script asks for (UAX #50).
    Mixed,
    /// For vertical lines: all characters stand upright.
    Upright,
    /// For vertical lines: the whole text stands side by side in the place of
    /// one upright character.
    Combined,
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
pub struct ShapeOptions<'a> {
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
    /// How the glyphs stand. Upright ones use the vertical forms and measures
    /// of the font.
    pub orientation: Orientation,
    /// More features, which win over the ones above. Of each tag there should
    /// be one, in some order that is always the same.
    pub features: &'a [FontFeature],
}

impl Default for ShapeOptions<'_> {
    fn default() -> Self {
        Self {
            direction: BaseDirection::Ltr,
            letter_spacing: 0.0,
            word_spacing: 0.0,
            kerning: true,
            ligatures: true,
            orientation: Orientation::Along,
            features: &[],
        }
    }
}

struct Item {
    range: Range<usize>,
    font: FontId,
    script: Script,
    level: u8,
    upright: bool,
}

/// Narrower forms that a font may have for text that is combined.
#[derive(Clone, Copy, PartialEq)]
enum Narrow {
    No,
    Half,
    Third,
    Quarter,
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
        inner.with_stack(request, |inner, stack| {
            if options.orientation == Orientation::Combined {
                return combine(inner, stack, text, size, options);
            }
            shape_text(inner, stack, text, size, options, Narrow::No)
        })
    }
}

fn shape_text(
    inner: &mut Inner,
    stack: usize,
    text: &str,
    size: f32,
    options: &ShapeOptions,
    narrow: Narrow,
) -> Vec<ShapedRun> {
    let items = itemize(inner, stack, text, options);
    let lang = inner.stack_lang(stack);
    let mut runs = Vec::with_capacity(items.len());
    for item in items {
        let font = inner.sized(item.font, size);
        let lang = lang.as_ref();
        runs.extend(shape_item(inner, text, &item, font, size, lang, options, narrow));
    }
    runs
}

/// How far the middle of a line is above its baseline.
fn middle_of((ascent, descent): (f32, f32)) -> f32 {
    (ascent - descent) / 2.0
}

/// Shapes text side by side, as one upright character.
fn combine(
    inner: &mut Inner,
    stack: usize,
    text: &str,
    size: f32,
    options: &ShapeOptions,
) -> Vec<ShapedRun> {
    let along = ShapeOptions {
        orientation: Orientation::Along,
        letter_spacing: 0.0,
        word_spacing: 0.0,
        ..*options
    };
    let width = |runs: &[ShapedRun]| runs.iter().map(|r| r.advance).sum::<f32>();
    let mut runs = shape_text(inner, stack, text, size, &along, Narrow::No);
    let narrow = match text.chars().count() {
        2 => Narrow::Half,
        3 => Narrow::Third,
        4 => Narrow::Quarter,
        _ => Narrow::No,
    };
    // A little more than its place is fine.
    let most = size * 1.1;
    if width(&runs) > most && narrow != Narrow::No {
        let other = shape_text(inner, stack, text, size, &along, narrow);
        if width(&other) <= most {
            runs = other;
        }
    }
    let wide = width(&runs);
    let stretch = if wide > most { size / wide } else { 1.0 };
    let order = visual_order(&runs.iter().map(|r| r.bidi_level).collect::<Vec<_>>());
    let mut lefts = vec![0.0; runs.len()];
    let mut pen = -wide * stretch / 2.0;
    for i in order {
        lefts[i] = pen;
        pen += runs[i].advance * stretch;
    }
    let middle = match runs.first() {
        Some(r) => middle_of(inner.line_extent(r.font_id, size)),
        None => 0.0,
    };
    // The middle of the letters is that of the place.
    let first = runs.first();
    let down = first.map_or(0.0, |r| (size + r.ascent - r.descent) / 2.0);
    for (run, left) in runs.iter_mut().zip(lefts) {
        let mut pen = left;
        for g in &mut run.glyphs {
            g.x_offset = middle + pen + g.x_offset * stretch;
            g.y_offset += down;
            pen += g.x_advance * stretch;
            (g.x_advance, g.cluster) = (0.0, 0);
        }
        run.advance = 0.0;
        (run.text_range, run.bidi_level) = (0..text.len(), 0);
        (run.upright, run.stretch) = (true, stretch);
    }
    // The pen only moves on after the last one.
    let last = runs.iter_mut().rfind(|r| !r.glyphs.is_empty());
    if let Some((run, g)) = last.and_then(|r| Some((&mut r.advance, r.glyphs.last_mut()?))) {
        g.x_advance = size + options.letter_spacing;
        *run = g.x_advance;
    }
    runs
}

fn itemize(inner: &mut Inner, stack: usize, text: &str, options: &ShapeOptions) -> Vec<Item> {
    let (mut direction, orientation) = (options.direction, options.orientation);
    let upright = orientation == Orientation::Upright;
    if upright {
        // Upright letters all follow each other downwards.
        direction = BaseDirection::Ltr;
    }
    // Most text: ASCII in one font, left to right.
    if text.is_ascii() && direction != BaseDirection::Rtl {
        if let Some(font) = inner.ascii_font(stack) {
            return vec![Item {
                range: 0..text.len(),
                font,
                script: script(b"Latn"),
                level: 0,
                upright,
            }];
        }
    }
    let levels = match upright {
        true => None,
        false => bidi_levels(text, direction),
    };
    let mut items: Vec<Item> = Vec::new();
    let mut last_script = None;
    for (start, cluster) in text.grapheme_indices(true) {
        let end = start + cluster.len();
        let Some(font) = inner.font_for_cluster(stack, cluster) else {
            return Vec::new();
        };
        let level = levels.as_ref().map_or(0, |l| l[start]);
        let upright = match orientation {
            Orientation::Along | Orientation::Combined => false,
            Orientation::Mixed => stands(inner, font, cluster),
            Orientation::Upright => true,
        };
        // Upright letters are in order already.
        let level = if upright { level & !1 } else { level };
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
            Some(i)
                if i.font == font
                    && i.script == script
                    && i.level == level
                    && i.upright == upright =>
            {
                i.range.end = end;
            }
            _ => items.push(Item {
                range: start..end,
                font,
                script,
                level,
                upright,
            }),
        }
    }
    items
}

/// Whether a cluster stands upright between others that need not.
fn stands(inner: &mut Inner, font: FontId, cluster: &str) -> bool {
    use unicode_vo::Orientation::{Rotated, TransformedOrRotated};
    let Some(c) = cluster.chars().find(|c| !crate::fonts::is_ignorable(*c)) else {
        return false;
    };
    let vo = match c {
        ..'\u{A7}' => return false,
        // As in current versions of Unicode.
        '\u{2018}' | '\u{2019}' | '\u{201C}' | '\u{201D}' | '\u{FF1B}' => return true,
        _ => unicode_vo::char_orientation(c),
    };
    match vo {
        Rotated => false,
        TransformedOrRotated => inner.has_vertical_form(font, c),
        _ => true,
    }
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

#[allow(clippy::too_many_arguments)]
fn shape_item(
    inner: &mut Inner,
    text: &str,
    item: &Item,
    font_id: FontId,
    size: f32,
    lang: Option<&harfrust::Language>,
    options: &ShapeOptions,
    narrow: Narrow,
) -> Option<ShapedRun> {
    let css_size = size;
    let adjust = inner.adjustments(font_id);
    let size = adjust.size(css_size);
    let mut buffer = inner.buffer.take().unwrap_or_default();
    let loaded = inner.load(font_id)?;
    let font = loaded.face.font.clone();
    let rtl = item.level % 2 == 1;
    let direction = if item.upright {
        Direction::TopToBottom
    } else if rtl {
        Direction::RightToLeft
    } else {
        Direction::LeftToRight
    };

    let kerning = options.kerning;
    let ligatures = options.ligatures && options.letter_spacing == 0.0;
    let feature_key = u8::from(kerning) | u8::from(ligatures) << 1 | (narrow as u8) << 2;
    let mut features = Vec::new();
    if !kerning {
        features.push(Feature::new(Tag::new(b"kern"), 0, ..));
    }
    if !ligatures {
        features.push(Feature::new(Tag::new(b"liga"), 0, ..));
        features.push(Feature::new(Tag::new(b"clig"), 0, ..));
    }
    let form = match narrow {
        Narrow::No => None,
        Narrow::Half => Some(b"hwid"),
        Narrow::Third => Some(b"twid"),
        Narrow::Quarter => Some(b"qwid"),
    };
    features.extend(form.map(|tag| Feature::new(Tag::new(tag), 1, ..)));
    let own = options.features;
    // The last one of a tag counts.
    features.extend(own.iter().map(|f| Feature::new(Tag::new(&f.tag), f.value, ..)));
    let fits = |known: &Plan| {
        let p = &known.plan;
        known.usual == feature_key
            && *known.own == *own
            && p.direction() == direction
            && p.script() == Some(item.script)
            && p.language() == lang
    };
    let keep = |plans: &mut Vec<_>, plan| {
        if plans.len() >= MAX_PLANS {
            plans.remove(0);
        }
        plans.push(plan);
    };
    let known = loaded
        .plans
        .iter()
        .find(|p| fits(p))
        .map(|p| p.plan.clone());
    let plan = match known {
        Some(plan) => plan,
        None => {
            let shared = loaded.face.known().plans.iter().find(|p| fits(p)).cloned();
            let plan = shared.unwrap_or_else(|| {
                let script = Some(item.script);
                let plan = ShapePlan::new(&font, direction, script, lang, &features);
                let plan = Plan {
                    usual: feature_key,
                    own: own.into(),
                    plan: Arc::new(plan),
                };
                keep(&mut loaded.face.known().plans, plan.clone());
                plan
            });
            keep(&mut loaded.plans, plan.clone());
            plan.plan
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
    // Without vertical measures, letters are as high as lines are.
    let high = match item.upright && font.tables().vmtx().is_err() {
        true => Some(inner.line_extent(font_id, css_size)),
        false => None,
    };
    // Upright letters are in the middle between ascent and descent.
    let middle = match item.upright {
        true => middle_of(inner.line_extent(font_id, css_size)),
        false => 0.0,
    };
    let codepoints = buffer.len();
    let shaped = harfrust::shape(&ShaperFont::new(&font), &mut buffer, shape_options);

    let line = font.metrics().scaled_f32(size).h_line();
    let (ascent, descent, line_gap) = line.map_or((size * 0.8, size * 0.2, 0.0), |l| {
        (
            l.ascender.max(0.0),
            (-l.descender).max(0.0),
            l.line_gap.max(0.0),
        )
    });
    let (ascent, descent, line_gap) = adjust.line(size, ascent, descent, line_gap);
    let scale = size / f32::from(font.units_per_em().max(1));
    let mut glyphs = Vec::new();
    if shaped.is_ok() {
        glyphs.reserve_exact(buffer.len());
        let positions = buffer.glyph_positions();
        for (info, pos) in buffer.glyph_infos().iter().zip(positions) {
            let advance = match item.upright {
                true => -pos.y_advance,
                false => pos.x_advance,
            };
            let (mut advance, mut down) = (advance as f32 * scale, -(pos.y_offset as f32) * scale);
            if let Some((ascent, descent)) = high {
                // Marks have no advance.
                (advance, down) = match advance > 0.0 {
                    true => (ascent + descent, ascent),
                    false => (0.0, down),
                };
            }
            glyphs.push(Glyph {
                id: u16::try_from(info.glyph_id).unwrap_or(0),
                x_advance: advance,
                x_offset: pos.x_offset as f32 * scale + middle,
                y_offset: down,
                cluster: info.cluster,
                unsafe_to_break: info.unsafe_to_break(),
            });
        }
    }
    add_spacing(&mut glyphs, text, options);
    // Keep scratch for ordinary runs. A single huge line should not set
    // the allocation for the rest of the page, even if shaping contracted it.
    const MAX_REUSED: usize = 8192;
    if codepoints <= MAX_REUSED && buffer.len() <= MAX_REUSED {
        inner.buffer = Some(buffer);
    }
    Some(ShapedRun {
        has_layers: font.tables().colr().is_ok(),
        font_id,
        css_size,
        size_px: size,
        advance: glyphs.iter().map(|g| g.x_advance).sum(),
        glyphs,
        text_range: item.range.clone(),
        ascent,
        descent,
        line_gap,
        bidi_level: item.level,
        upright: item.upright,
        stretch: 1.0,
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
    fn large_glyph_buffers_do_not_stay_with_the_page() {
        let fonts = FontContext::new();
        let request = FontRequest::default();
        if fonts.shape("a", &request, 16.0).is_empty() {
            return;
        }
        assert!(fonts.inner.borrow().buffer.is_some());
        assert!(!fonts.shape(&"中".repeat(3000), &request, 16.0).is_empty());
        assert!(fonts.inner.borrow().buffer.is_some());
        assert!(!fonts.shape(&"a".repeat(16384), &request, 16.0).is_empty());
        assert!(fonts.inner.borrow().buffer.is_none());
        assert!(!fonts.shape("a", &request, 16.0).is_empty());
        assert!(fonts.inner.borrow().buffer.is_some());
    }

    #[test]
    fn ends_of_letters() {
        let ends = |text: &str| -> Vec<usize> {
            (0..=text.len() + 1)
                .filter(|at| is_letter_end(text, *at))
                .collect()
        };
        assert_eq!(ends("ab"), [0, 1, 2]);
        assert_eq!(ends("e\u{301}x"), [0, 3, 4]);
        // Two flags, and a family.
        assert_eq!(ends("\u{1f1e9}\u{1f1ea}\u{1f1eb}\u{1f1f7}"), [0, 8, 16]);
        assert_eq!(ends("\u{1f468}\u{200d}\u{1f467}"), [0, 11]);
        assert_eq!(ends(""), [0]);
    }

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
