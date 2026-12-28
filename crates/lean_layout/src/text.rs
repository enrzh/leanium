//! Font data per text style and the cache of shaped text.

use std::collections::HashMap;
use std::hash::{BuildHasherDefault, Hasher};
use std::rc::Rc;

use lean_paint::{
    BaseDirection, FontContext, FontFamily, FontFeature, FontId, FontRequest, GenericFamily, Orientation,
    ShapeOptions, ShapedRun,
};
use lean_style::{ComputedStyle, FontStyle, FontSynthesis, FontVariantCaps, LineHeight, TextStyle};
use lean_sys::PageVec;

use crate::boxes::NONE;
use crate::strays::{Faces, Stray};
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
    /// Which letters are shown as small capitals.
    pub small_caps: SmallCaps,
    pub letters: Letters,
    /// `line-height: normal`: lines also have room for fonts that stand in for
    /// the first one.
    pub grows: bool,
    /// Where some letters stand upright, lines are aligned at the middle of the
    /// letters, and all of the above is about that. This is how far the
    /// baseline of the font is below.
    pub drop: f32,
}

/// Letters that are shown as small capitals.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[repr(u8)]
pub enum SmallCaps {
    #[default]
    None,
    Lower,
    Upper,
    All,
}

impl SmallCaps {
    fn of(t: &TextStyle) -> Self {
        if t.font_synthesis_small_caps != FontSynthesis::Auto {
            return SmallCaps::None;
        }
        match t.font_variant_caps {
            FontVariantCaps::Normal | FontVariantCaps::TitlingCaps => SmallCaps::None,
            FontVariantCaps::SmallCaps | FontVariantCaps::PetiteCaps => SmallCaps::Lower,
            FontVariantCaps::AllSmallCaps | FontVariantCaps::AllPetiteCaps => SmallCaps::All,
            FontVariantCaps::Unicase => SmallCaps::Upper,
        }
    }

    fn has(self, c: char) -> bool {
        match self {
            SmallCaps::None => false,
            SmallCaps::Lower => c.is_lowercase(),
            SmallCaps::Upper => c.is_uppercase(),
            SmallCaps::All => c.is_lowercase() || c.is_uppercase(),
        }
    }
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
            i.request
                | (i.small_caps as u32 & 1) << 31
                | (i.small_caps as u32 >> 1) << 27
                | (i.letters as u32) << 29
                | u32::from(i.grows) << 28,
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
    /// Local-only fallback families, scoped to this page.
    locals: Rc<HashMap<String, FontFamily>>,
    /// Font info per style index.
    by_style: PageVec<u32>,
    by_text: HashMap<usize, u32>,
    by_info: HashMap<[u32; 10], u32>,
    infos: Vec<FontInfo>,
    pub faces: Faces,
    /// What `widths` found in the text it was asked about, by the place in its
    /// sums. Whoever asks takes it out.
    pub found: Vec<Stray>,
    /// Fonts, and the features to use of them.
    requests: Vec<(FontRequest, Box<[FontFeature]>)>,
    /// Styles often differ only in color or line height. One unspaced
    /// space advance, keyed by request (including features), size and axis.
    last_space: Option<(u32, u32, bool, f32)>,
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
    // Two halves that may overlap, or the few bytes there are.
    let mut last = 0;
    if let (Some(a), Some(b)) = (rest.first_chunk::<4>(), rest.last_chunk::<4>()) {
        last = u64::from(u32::from_le_bytes(*a)) << 32 | u64::from(u32::from_le_bytes(*b));
    } else if let [a, .., b] = rest {
        let middle = rest[rest.len() / 2];
        last = u64::from(*a) << 16 | u64::from(middle) << 8 | u64::from(*b);
    } else if let [a] = rest {
        last = u64::from(*a);
    }
    h = (h.rotate_left(23) ^ last).wrapping_mul(K);
    h ^ (h >> 29)
}

impl TextCache {
    /// Index simple local aliases once for this layout.
    pub fn for_page(styles: usize, faces: &[lean_style::FontFace]) -> Self {
        let mut cache = Self::new(styles);
        // Only an unambiguous alias. Ranged and downloaded faces need the
        // full matching and loading path.
        if !faces
            .iter()
            .any(|f| matches!(f.sources.as_slice(), [lean_style::FontSource::Local(_)]))
        {
            return cache;
        }
        let mut seen = std::collections::HashSet::new();
        let locals = Rc::make_mut(&mut cache.locals);
        for face in faces {
            let key = face.family.trim().to_lowercase();
            if !seen.insert(key.clone()) {
                locals.remove(&key);
                continue;
            }
            if let [lean_style::FontSource::Local(name)] = face.sources.as_slice() {
                if face.unicode_range.is_empty() && name.len() <= 256 {
                    let metrics = lean_paint::FaceMetrics::new(face.metrics);
                    locals.insert(key, FontFamily::Local(name.to_string(), metrics));
                }
            }
        }
        cache
    }

    pub fn new(styles: usize) -> Self {
        let mut by_style = PageVec::new();
        by_style.resize(styles, NONE);
        TextCache {
            locals: Rc::default(),
            by_style,
            by_text: HashMap::new(),
            by_info: HashMap::new(),
            infos: Vec::new(),
            faces: Faces::default(),
            found: Vec::new(),
            requests: Vec::new(),
            last_space: None,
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
            locals: self.locals.clone(),
            by_style: self.by_style.clone(),
            by_text: self.by_text.clone(),
            by_info: self.by_info.clone(),
            infos: self.infos.clone(),
            faces: self.faces.clone(),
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
                let (info, first) = self.measure(text, fonts);
                let n = self.infos.len() as u32;
                let i = *self.by_info.entry(info.bits()).or_insert(n);
                if i == n {
                    self.infos.push(info);
                    self.faces.push(first.filter(|_| info.grows));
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

    pub fn request(&self, font: &FontInfo) -> &FontRequest {
        &self.requests[font.request as usize].0
    }

    pub fn letters(&self, info: u32) -> Letters {
        self.infos[info as usize].letters
    }

    /// Whether text looks other than a font has it by itself.
    pub fn has_features(&self, info: u32) -> bool {
        let request = self.infos[info as usize].request;
        !self.requests[request as usize].1.is_empty()
    }

    fn measure(&mut self, t: &TextStyle, fonts: &FontContext) -> (FontInfo, Option<FontId>) {
        let (mut request, features) = (request(t), crate::looks::features(t));
        if !self.locals.is_empty() {
            for family in &mut request.families {
                if let FontFamily::Named(n) = family {
                    if let Some(local) = self.locals.get(&n.trim().to_lowercase()) {
                        *family = local.clone();
                    }
                }
            }
        }
        let size = if t.font_size.is_finite() {
            t.font_size.clamp(0.0, 10_000.0)
        } else {
            16.0
        };
        let id = fonts.primary_font(&request, size);
        let m = id.map(|id| fonts.metrics(id, size)).unwrap_or_default();
        let (mut ascent, descent) = id.map(|id| fonts.line_extent(id, size)).unwrap_or_default();
        let gap = m.line_gap.round();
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
        let letters = Letters::of(t);
        let (mut descent, mut drop) = (descent, 0.0);
        if letters != Letters::Along {
            let above = (content / 2.0).floor();
            drop = ascent - above;
            (ascent, descent) = (above, content - above);
        }
        let above = match letters {
            Letters::Along => ascent + ((line - content) / 2.0).floor(),
            // The middle of the letters is that of the line, rounded once.
            _ => (line / 2.0).floor(),
        };
        let same = |r: &(FontRequest, Box<[FontFeature]>)| r.1 == features && r.0 == request;
        let known = self.requests.iter().position(same);
        let request = known.unwrap_or_else(|| {
            self.requests.push((request, features));
            self.requests.len() - 1
        }) as u32;
        let upright = letters == Letters::Upright;
        let space = match self.last_space {
            Some((r, px, axis, width)) if (r, px, axis) == (request, size.to_bits(), upright) => {
                width
            }
            _ => {
                let (face, features) = &self.requests[request as usize];
                let options = ShapeOptions {
                    orientation: if upright {
                        Orientation::Upright
                    } else {
                        Orientation::Along
                    },
                    features,
                    ..Default::default()
                };
                #[cfg(test)]
                crate::tests::SHAPES.set(crate::tests::SHAPES.get() + 1);
                let width = fonts
                    .shape_with(" ", face, size, &options)
                    .first()
                    .map_or(size / 4.0, |r| r.advance);
                self.last_space = Some((request, size.to_bits(), upright, width));
                width
            }
        };
        let info = FontInfo {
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
            space: space + t.word_spacing,
            letter_spacing: t.letter_spacing,
            word_spacing: t.word_spacing,
            small_caps: SmallCaps::of(t),
            letters,
            grows: letters == Letters::Along && t.line_height == LineHeight::Normal,
            drop,
        };
        (info, id)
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
        if i.letters == Letters::Combined {
            return self.shape_as(i, i.size, false, text, fonts);
        }
        self.shape_plain(i, rtl, text, fonts)
    }

    fn shape_plain(
        &self,
        i: &FontInfo,
        rtl: bool,
        text: &str,
        fonts: &FontContext,
    ) -> Vec<ShapedRun> {
        if i.small_caps != SmallCaps::None && text.chars().any(|c| i.small_caps.has(c)) {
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

    /// Shapes some letters as smaller capital ones.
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
            let small = rest.starts_with(|c| i.small_caps.has(c));
            let end = rest.find(|c: char| i.small_caps.has(c) != small);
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
        let (request, features) = &self.requests[i.request as usize];
        let options = ShapeOptions {
            direction: if rtl {
                BaseDirection::Rtl
            } else {
                BaseDirection::Ltr
            },
            letter_spacing: i.letter_spacing,
            word_spacing: i.word_spacing,
            orientation: i.letters.orientation(),
            features,
            ..Default::default()
        };
        #[cfg(test)]
        crate::tests::SHAPES.set(crate::tests::SHAPES.get() + 1);
        fonts.shape_with(text, request, size, &options)
    }

    /// Text that was shaped not long ago.
    // The loop over the words of a line must not call it.
    #[inline(always)]
    pub fn known(&self, info: u32, rtl: bool, text: &str) -> Option<&[ShapedRun]> {
        let e = self.young.get(&hash(info, rtl, text))?;
        (e.info == info && e.rtl == rtl && *e.text == *text).then_some(&*e.runs)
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
        self.last_space = None;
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
            + self.faces.memory()
            + self.requests.capacity() * size_of::<(FontRequest, Box<[FontFeature]>)>()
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

/// Font selection shared by layout and inline SVG measurements.
pub fn request(t: &TextStyle) -> FontRequest {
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
        .with_width(t.font_stretch)
        .with_italic(t.font_style != FontStyle::Normal);
    request.font_synthesis = lean_paint::FontSynthesis {
        weight: t.font_synthesis_weight == FontSynthesis::Auto,
        style: t.font_synthesis_style == FontSynthesis::Auto,
    };
    request.lang = t.lang.as_deref().filter(|l| shows(l)).cloned();
    crate::looks::vary(t, &mut request);
    request
}

#[test]
fn line_height_reuses_the_space_but_font_size_does_not() {
    let fonts = crate::tests::fonts();
    let mut cache = TextCache::new(0);
    let mut text = (*ComputedStyle::default().text).clone();
    text.font_size = 16.0;
    crate::tests::SHAPES.set(0);
    let first = cache.measure(&text, &fonts).0;
    text.line_height = LineHeight::Px(50.0);
    assert_eq!(cache.measure(&text, &fonts).0.space, first.space);
    assert_eq!(crate::tests::SHAPES.get(), 1);
    text.font_size = 20.0;
    cache.measure(&text, &fonts);
    assert_eq!(crate::tests::SHAPES.get(), 2);
}
