//! Font data per text style and the cache of shaped text.

use std::collections::HashMap;
use std::hash::{BuildHasherDefault, Hasher};
use std::rc::Rc;

use lean_paint::{
    BaseDirection, FontContext, FontFamily, FontRequest, GenericFamily, ShapeOptions, ShapedRun,
};
use lean_style::{ComputedStyle, FontStyle, FontSynthesis, FontVariantCaps, LineHeight, TextStyle};
use lean_sys::PageVec;

use crate::boxes::NONE;
use crate::turn::Letters;
use crate::words::{Joins, Words};

/// Bytes of shaped text kept while laying out and painting.
const SHAPE_BUDGET: usize = 2 << 20;

/// What layout needs to know about a text style.
#[derive(Clone, Copy, Debug)]
pub struct FontInfo {
    pub request: u32,
    pub size: f32,
    /// Content area above and below the baseline.
    pub ascent: f32,
    pub descent: f32,
    /// Extent of an inline box above and below the baseline: the content
    /// area plus half the leading on each side.
    pub above: f32,
    pub below: f32,
    pub x_height: f32,
    pub space: f32,
    pub letter_spacing: f32,
    pub word_spacing: f32,
    /// Lowercase letters are shown as small capitals.
    pub small_caps: bool,
    pub letters: Letters,
    /// Where some letters stand upright, lines are aligned at the middle of the
    /// letters, and all of the above is about that. This is how far the
    /// baseline of the font is below.
    pub drop: f32,
}

/// Size of small capitals.
const SMALL: f32 = 0.8;

impl FontInfo {
    pub fn line_height(&self) -> f32 {
        self.above + self.below
    }

    fn bits(&self) -> [u32; 10] {
        let i = self;
        let f = f32::to_bits;
        [
            i.request | u32::from(i.small_caps) << 31 | (i.letters as u32) << 29,
            f(i.size),
            f(i.ascent),
            f(i.descent),
            f(i.above),
            f(i.below),
            f(i.x_height),
            f(i.space),
            f(i.letter_spacing),
            f(i.word_spacing),
        ]
    }
}

pub type Shaped = Rc<[ShapedRun]>;

struct Entry {
    info: u32,
    rtl: bool,
    text: Box<str>,
    runs: Shaped,
}

/// Keys are hashes already.
#[derive(Default)]
struct Identity(u64);

impl Hasher for Identity {
    fn finish(&self) -> u64 {
        self.0
    }
    fn write(&mut self, bytes: &[u8]) {
        for b in bytes {
            self.0 = self.0.rotate_left(8) ^ u64::from(*b);
        }
    }
    fn write_u64(&mut self, v: u64) {
        self.0 = v;
    }
}

type Shelf = HashMap<u64, Entry, BuildHasherDefault<Identity>>;

pub struct TextCache {
    /// Font info per style index.
    by_style: PageVec<u32>,
    by_text: HashMap<usize, u32>,
    by_info: HashMap<[u32; 10], u32>,
    infos: Vec<FontInfo>,
    requests: Vec<FontRequest>,
    /// Two generations: when `young` is full it replaces `old`.
    young: Shelf,
    old: Shelf,
    young_bytes: usize,
    old_bytes: usize,
    pub words: Words,
    /// By font info.
    pub joins: Vec<Option<Box<Joins>>>,
    /// The number of `infos` it started with.
    forked: usize,
}

pub fn hash(info: u32, rtl: bool, text: &str) -> u64 {
    const K: u64 = 0x9E37_79B9_7F4A_7C15;
    let mut h = (u64::from(info) << 1 | u64::from(rtl)).wrapping_mul(K) ^ text.len() as u64;
    let (chunks, rest) = text.as_bytes().as_chunks::<8>();
    for c in chunks {
        let v = u64::from_le_bytes(*c);
        h = (h.rotate_left(23) ^ v).wrapping_mul(K);
    }
    for b in rest {
        h = (h.rotate_left(9) ^ u64::from(*b)).wrapping_mul(K);
    }
    h ^ (h >> 29)
}

impl TextCache {
    pub fn new(styles: usize) -> Self {
        let mut by_style = PageVec::new();
        by_style.resize(styles, NONE);
        TextCache {
            by_style,
            by_text: HashMap::new(),
            by_info: HashMap::new(),
            infos: Vec::new(),
            requests: Vec::new(),
            young: Shelf::default(),
            old: Shelf::default(),
            young_bytes: 0,
            old_bytes: 0,
            words: Words::default(),
            joins: Vec::new(),
            forked: usize::MAX,
        }
    }

    /// A cache for another version of the page, while this one is still
    /// painted. It gets what only layout needs.
    pub fn fork(&mut self) -> TextCache {
        TextCache {
            by_style: self.by_style.clone(),
            by_text: self.by_text.clone(),
            by_info: self.by_info.clone(),
            infos: self.infos.clone(),
            requests: self.requests.clone(),
            words: std::mem::take(&mut self.words),
            joins: std::mem::take(&mut self.joins),
            forked: self.infos.len(),
            ..TextCache::new(0)
        }
    }

    /// Takes over the shaped text of the cache that this one was
    /// [forked](Self::fork) from.
    pub fn inherit(&mut self, from: &mut TextCache) {
        // Otherwise the numbers of fonts may mean something else.
        if self.forked == from.infos.len() {
            self.young.extend(from.young.drain());
            self.young_bytes += from.young_bytes;
        }
    }

    /// Index of the font info for a style.
    pub fn index(&mut self, style: u32, styles: &[Rc<ComputedStyle>], fonts: &FontContext) -> u32 {
        if self.by_style.len() < styles.len() {
            self.by_style.resize(styles.len(), NONE);
        }
        let known = self.by_style[style as usize];
        if known != NONE {
            return known;
        }
        let text = &styles[style as usize].text;
        // The styles outlive this cache, so addresses are not reused.
        let key = Rc::as_ptr(text) as usize;
        let i = match self.by_text.get(&key) {
            Some(&i) => i,
            None => {
                // Styles that only differ in color and such share their words.
                let info = self.measure(text, fonts);
                let n = self.infos.len() as u32;
                let i = *self.by_info.entry(info.bits()).or_insert(n);
                if i == n {
                    self.infos.push(info);
                }
                self.by_text.insert(key, i);
                i
            }
        };
        self.by_style[style as usize] = i;
        i
    }

    pub fn info(
        &mut self,
        style: u32,
        styles: &[Rc<ComputedStyle>],
        fonts: &FontContext,
    ) -> FontInfo {
        let i = self.index(style, styles, fonts);
        self.infos[i as usize]
    }

    pub fn of(&self, info: u32) -> FontInfo {
        self.infos[info as usize]
    }

    pub fn letters(&self, info: u32) -> Letters {
        self.infos[info as usize].letters
    }

    fn measure(&mut self, t: &TextStyle, fonts: &FontContext) -> FontInfo {
        let request = request(t);
        let size = if t.font_size.is_finite() {
            t.font_size.clamp(0.0, 10_000.0)
        } else {
            16.0
        };
        let id = fonts.primary_font(&request, size);
        let m = id.map(|id| fonts.metrics(id, size)).unwrap_or_default();
        let (mut ascent, descent, gap) = (m.ascent.round(), m.descent.round(), m.line_gap.round());
        if cfg!(target_os = "macos") {
            // Browsers on macOS give these three old families more room, and
            // pages are designed around the resulting line heights.
            let name = id.and_then(|id| fonts.family_name(id)).unwrap_or_default();
            if matches!(&*name, "Times" | "Helvetica" | "Courier") {
                ascent += ((ascent + descent) * 0.15 + 0.5).floor();
            }
        }
        let content = ascent + descent;
        let line = match t.line_height {
            LineHeight::Normal => content + gap,
            LineHeight::Number(n) => n * size,
            LineHeight::Px(v) => v,
        };
        let line = if line.is_finite() {
            line.clamp(0.0, 1e6)
        } else {
            content
        };
        let letters = Letters::of(t.writing_mode, t.text_orientation);
        let (mut descent, mut drop) = (descent, 0.0);
        if letters != Letters::Along {
            drop = ascent - content / 2.0;
            (ascent, descent) = (content / 2.0, content / 2.0);
        }
        let above = ascent + ((line - content) / 2.0).floor();
        let space = fonts
            .shape(" ", &request, size)
            .first()
            .map_or(size / 4.0, |r| r.advance);
        let known = self.requests.iter().position(|r| *r == request);
        let request = known.unwrap_or_else(|| {
            self.requests.push(request);
            self.requests.len() - 1
        }) as u32;
        FontInfo {
            request,
            size,
            ascent,
            descent,
            above,
            below: line - above,
            x_height: if letters != Letters::Along {
                0.0
            } else if m.x_height > 0.0 {
                m.x_height
            } else {
                size / 2.0
            },
            space: match letters {
                Letters::Upright => content,
                _ => space,
            } + t.word_spacing,
            letter_spacing: t.letter_spacing,
            word_spacing: t.word_spacing,
            small_caps: t.font_variant_caps == FontVariantCaps::SmallCaps
                && t.font_synthesis_small_caps == FontSynthesis::Auto,
            letters,
            drop,
        }
    }

    /// Shapes text without looking into the cache.
    pub fn shape_now(
        &self,
        info: u32,
        rtl: bool,
        text: &str,
        fonts: &FontContext,
    ) -> Vec<ShapedRun> {
        let i = &self.infos[info as usize];
        let upright = i.letters == Letters::Upright;
        if upright || i.letters != Letters::Along && text.chars().any(|c| i.letters.stands(c)) {
            return self.standing(i, rtl, text, fonts);
        }
        self.shape_plain(i, rtl, text, fonts)
    }

    /// Shapes text with upright letters: each is a run of its own, whose glyphs
    /// are placed around its middle.
    fn standing(
        &self,
        i: &FontInfo,
        rtl: bool,
        text: &str,
        fonts: &FontContext,
    ) -> Vec<ShapedRun> {
        let mut out = Vec::new();
        let mut at = 0;
        while let Some(c) = text[at..].chars().next() {
            let rest = &text[at..];
            if !i.letters.stands(c) {
                let end = rest.find(|c| i.letters.stands(c)).unwrap_or(rest.len());
                for mut r in self.shape_plain(i, rtl, &rest[..end], fonts) {
                    for g in &mut r.glyphs {
                        g.cluster += at as u32;
                        if i.letters == Letters::Upright {
                            r.advance += i.ascent + i.descent - g.x_advance;
                            g.x_advance = i.ascent + i.descent;
                        }
                    }
                    r.text_range = r.text_range.start + at..r.text_range.end + at;
                    out.push(r);
                }
                at += end;
                continue;
            }
            // What follows may belong to it.
            let (mut end, mut joined) = (c.len_utf8(), false);
            for c in rest[end..].chars() {
                let mark = matches!(c as u32,
                    0x300..=0x36F | 0x200D | 0x3099 | 0x309A | 0xFE00..=0xFE0F | 0x1F3FB..=0x1F3FF);
                if !mark && !joined {
                    break;
                }
                joined = c == '\u{200D}';
                end += c.len_utf8();
            }
            let high = match Letters::Mixed.stands(c) {
                true => i.size,
                false => i.ascent + i.descent,
            };
            let plain = FontInfo {
                letter_spacing: 0.0,
                ..*i
            };
            let runs = self.shape_plain(&plain, false, &rest[..end], fonts);
            let wide: f32 = runs.iter().map(|r| r.advance).sum();
            let (mut pen, mut room) = (-wide / 2.0, high + i.letter_spacing);
            for mut r in runs {
                r.advance = room;
                for g in &mut r.glyphs {
                    g.x_offset += pen;
                    pen += g.x_advance;
                    g.x_advance = std::mem::take(&mut room);
                    g.cluster = at as u32;
                }
                r.text_range = at..at + end;
                out.push(r);
            }
            at += end;
        }
        out
    }

    fn shape_plain(
        &self,
        i: &FontInfo,
        rtl: bool,
        text: &str,
        fonts: &FontContext,
    ) -> Vec<ShapedRun> {
        if i.small_caps && text.chars().any(char::is_lowercase) {
            return self.small_caps(i, rtl, text, fonts);
        }
        // The levels only disagree with the letters when `unicode-bidi` or a
        // control character turns them around.
        let turned = text.chars().any(|c| match rtl {
            true => c.is_ascii_alphanumeric(),
            false => matches!(c as u32, 0x590..=0x8FF),
        });
        if turned {
            let mark = if rtl { '\u{202E}' } else { '\u{202D}' };
            let mut runs = self.shape_as(i, i.size, rtl, &format!("{mark}{text}"), fonts);
            for r in &mut runs {
                r.glyphs.retain(|g| g.cluster >= 3);
                for g in &mut r.glyphs {
                    g.cluster -= 3;
                }
                let range = r.text_range.clone();
                r.text_range = range.start.saturating_sub(3)..range.end.saturating_sub(3);
                r.advance = r.glyphs.iter().map(|g| g.x_advance).sum();
            }
            runs.retain(|r| !r.glyphs.is_empty());
            return runs;
        }
        self.shape_as(i, i.size, rtl, text, fonts)
    }

    /// Shapes lowercase letters as smaller capital ones.
    fn small_caps(
        &self,
        i: &FontInfo,
        rtl: bool,
        text: &str,
        fonts: &FontContext,
    ) -> Vec<ShapedRun> {
        let mut out = Vec::new();
        let mut at = 0;
        while at < text.len() {
            let rest = &text[at..];
            let small = rest.starts_with(char::is_lowercase);
            let end = rest.find(|c: char| c.is_lowercase() != small);
            let part = &rest[..end.unwrap_or(rest.len())];
            // Where each byte of the shaped text comes from.
            let (mut upper, mut from) = (String::new(), Vec::new());
            for (k, c) in part.char_indices() {
                if small {
                    upper.extend(c.to_uppercase());
                } else {
                    upper.push(c);
                }
                from.resize(upper.len(), at + k);
            }
            from.push(at + part.len());
            let size = if small { i.size * SMALL } else { i.size };
            let source = |b: usize| from[b.min(from.len() - 1)];
            for mut r in self.shape_as(i, size, rtl, &upper, fonts) {
                for g in &mut r.glyphs {
                    g.cluster = source(g.cluster as usize) as u32;
                }
                r.text_range = source(r.text_range.start)..source(r.text_range.end);
                out.push(r);
            }
            at += part.len();
        }
        out
    }

    fn shape_as(
        &self,
        i: &FontInfo,
        size: f32,
        rtl: bool,
        text: &str,
        fonts: &FontContext,
    ) -> Vec<ShapedRun> {
        let options = ShapeOptions {
            direction: if rtl {
                BaseDirection::Rtl
            } else {
                BaseDirection::Ltr
            },
            letter_spacing: i.letter_spacing,
            word_spacing: i.word_spacing,
            ..Default::default()
        };
        fonts.shape_with(text, &self.requests[i.request as usize], size, &options)
    }

    /// Shapes text of one style and direction.
    pub fn shape(&mut self, info: u32, rtl: bool, text: &str, fonts: &FontContext) -> Shaped {
        let key = hash(info, rtl, text);
        let fits = |e: &Entry| e.info == info && e.rtl == rtl && *e.text == *text;
        if let Some(e) = self.young.get(&key).filter(|e| fits(e)) {
            return e.runs.clone();
        }
        let entry = match self.old.remove(&key) {
            Some(e) => {
                self.old_bytes = self.old_bytes.saturating_sub(bytes(&e));
                Some(e).filter(fits)
            }
            None => None,
        };
        let entry = entry.unwrap_or_else(|| Entry {
            info,
            rtl,
            text: text.into(),
            runs: self.shape_now(info, rtl, text, fonts).into(),
        });
        let runs = entry.runs.clone();
        let size = bytes(&entry);
        if self.young_bytes + size > SHAPE_BUDGET / 2 {
            self.old = std::mem::take(&mut self.young);
            self.old_bytes = std::mem::take(&mut self.young_bytes);
        }
        if size <= SHAPE_BUDGET / 2 {
            self.young_bytes += size;
            if let Some(e) = self.young.insert(key, entry) {
                self.young_bytes = self.young_bytes.saturating_sub(bytes(&e));
            }
        }
        runs
    }

    pub fn purge(&mut self) {
        self.young = Shelf::default();
        self.old = Shelf::default();
        (self.young_bytes, self.old_bytes) = (0, 0);
        self.words = Words::default();
    }

    /// Drops what is not needed for painting. While a window is being resized,
    /// the same words are measured again and again, so they stay then.
    pub fn trim(&mut self, resized: bool) {
        if !resized {
            self.words = Words::default();
        }
        if self.old_bytes > 0 {
            self.old = Shelf::default();
            self.old_bytes = 0;
        }
    }

    pub fn memory(&self) -> usize {
        self.by_style.bytes()
            + self.by_text.capacity() * 16
            + self.by_info.capacity() * 48
            + self.infos.capacity() * size_of::<FontInfo>()
            + self.requests.capacity() * size_of::<FontRequest>()
            + (self.young.capacity() + self.old.capacity()) * 8
            + self.young_bytes
            + self.old_bytes
            + self.words.memory()
            + self.joins.iter().flatten().count() * size_of::<Joins>()
    }
}

fn bytes(e: &Entry) -> usize {
    size_of::<Entry>()
        + e.text.len()
        + e.runs
            .iter()
            .map(|r| size_of::<ShapedRun>() + r.glyphs.capacity() * size_of::<lean_paint::Glyph>())
            .sum::<usize>()
}

/// Whether text in a language may look different from the same characters in
/// another: Han characters, and languages that fonts have own forms for. Each
/// one that fonts are asked for costs time and memory, and pages like those of
/// Wikipedia link to more than a hundred.
fn shows(lang: &str) -> bool {
    const OWN_FORMS: &str = " zh yue wuu nan hak ja ko \
        az ba bg ca crh gn kk lt mo mt nl pl ro sr mk tr tt uk vi \
        ar fa ks ku ps sd ug ur hi mr ne sa bn as mn ";
    let first = lang.split(['-', '_']).next().unwrap_or("");
    let first = first.to_ascii_lowercase();
    first.len() > 1 && OWN_FORMS.split(' ').any(|l| l == first)
}

fn request(t: &TextStyle) -> FontRequest {
    use lean_style::FontFamily as F;
    let mut families: Vec<FontFamily> = t
        .font_family
        .iter()
        .map(|f| match f {
            F::Named(n) => FontFamily::Named(n.to_string()),
            F::Serif => FontFamily::Generic(GenericFamily::Serif),
            F::SansSerif => FontFamily::Generic(GenericFamily::SansSerif),
            F::Monospace => FontFamily::Generic(GenericFamily::Monospace),
            F::Cursive => FontFamily::Generic(GenericFamily::Cursive),
            F::Fantasy => FontFamily::Generic(GenericFamily::Fantasy),
            F::SystemUi => FontFamily::Generic(GenericFamily::SystemUi),
            F::Emoji => FontFamily::Generic(GenericFamily::Emoji),
            F::Math => FontFamily::Generic(GenericFamily::Math),
        })
        .collect();
    if families.is_empty() {
        families.push(FontFamily::Generic(GenericFamily::Serif));
    }
    let mut request = FontRequest::new(families)
        .with_weight(t.font_weight)
        .with_italic(t.font_style != FontStyle::Normal);
    request.lang = t.lang.as_deref().filter(|l| shows(l)).cloned();
    request
}
