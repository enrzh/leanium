//! Font discovery, CSS matching, per-character fallback and font loading.
//!
//! A [`FontId`] names a face plus its synthesised settings (weight axis, fake
//! bold, slant). Ids stay valid for the life of the context. The font data
//! behind an id is memory-mapped on demand and dropped again under budget
//! pressure, so only the small record per id is permanent. Fonts of the system
//! are shared by all contexts (see `opened.rs`).

use crate::features::{tune, Axis, FontVariation};
use crate::glyphs::GlyphCache;
use crate::installed;
use crate::opened::{self, Face, Plan};
use crate::webfont::FaceMetrics;
use crate::webfont::{font_width, matching, unpack_font, FontError, FontFace, FontFaceStyle, WebFace, NORMAL_WIDTH};
use fontique::{
    Attributes, Blob, Collection, FallbackKey, FamilyId, FamilyInfo, FontInfo, FontInfoOverride,
    FontStyle, FontWeight, FontWidth, Language, ScriptExt,
};
use harfrust::Buffer;
use skrifa::raw::TableProvider;
use skrifa::Font;
use std::cell::RefCell;
use std::collections::HashMap;
use std::hash::{Hash, Hasher};
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::Arc;

/// Identifies a face with its synthesised settings inside one [`FontContext`].
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub struct FontId(pub(crate) u32);

/// A CSS generic font family.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub enum GenericFamily {
    /// `serif`
    Serif,
    /// `sans-serif`
    SansSerif,
    /// `monospace` and `ui-monospace`
    Monospace,
    /// `cursive`
    Cursive,
    /// `fantasy`
    Fantasy,
    /// `system-ui`, `ui-sans-serif`
    SystemUi,
    /// `emoji`
    Emoji,
    /// `math`
    Math,
}

/// One entry of a CSS `font-family` list.
#[derive(Clone, PartialEq, Eq, Hash, Debug)]
pub enum FontFamily {
    /// A family name, matched without regard to case.
    Named(String),
    /// A local face named by CSS, bypassing downloaded families.
    Local(String, FaceMetrics),
    /// A generic family.
    Generic(GenericFamily),
}

impl FontFamily {
    /// Parses one unquoted list entry: a generic keyword or a family name.
    ///
    /// Quoted names are never keywords in CSS; use [`FontFamily::Named`] for them.
    pub fn from_css(name: &str) -> Self {
        use GenericFamily::*;
        let generic = match name.trim().to_ascii_lowercase().as_str() {
            "serif" | "ui-serif" => Serif,
            "sans-serif" => SansSerif,
            "monospace" | "ui-monospace" => Monospace,
            "cursive" => Cursive,
            "fantasy" => Fantasy,
            "system-ui" | "ui-sans-serif" | "ui-rounded" | "-apple-system"
            | "blinkmacsystemfont" => SystemUi,
            "emoji" => Emoji,
            "math" => Math,
            _ => return Self::Named(name.trim().to_owned()),
        };
        Self::Generic(generic)
    }
}

/// What CSS asks for: families, weight, slant and language.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct FontRequest {
    /// Families in order of preference. Serif is the last resort.
    pub families: Vec<FontFamily>,
    /// `font-weight`, 1 to 1000.
    pub weight: u16,
    /// `font-stretch` in tenths of a percent: 1000 is normal, see [`font_width`](crate::font_width).
    pub width: u16,
    /// True for `font-style: italic` or `oblique`.
    pub italic: bool,
    /// BCP 47 content language, such as `de` or `zh-Hant`. It picks between
    /// Han fallback fonts and language-specific glyph forms.
    pub lang: Option<Box<str>>,
    /// What may be made up if a family does not have it.
    pub font_synthesis: FontSynthesis,
    /// Axes of variable fonts, on top of what weight and slant set.
    pub variations: Vec<FontVariation>,
    /// Whether fonts with an axis for it look different in each size.
    pub optical_sizing: bool,
}

impl Hash for FontRequest {
    /// Each piece of text looks for its fonts, so what is rare costs nothing.
    fn hash<H: Hasher>(&self, state: &mut H) {
        self.families.hash(state);
        self.weight.hash(state);
        self.italic.hash(state);
        self.lang.hash(state);
        self.font_synthesis.hash(state);
        if self.width != NORMAL_WIDTH {
            self.width.hash(state);
        }
        if !self.variations.is_empty() {
            self.variations.hash(state);
        }
    }
}

/// Which styles may be made from other faces of a family (CSS
/// `font-synthesis`). Both by default.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub struct FontSynthesis {
    /// Bold letters, by making others thicker.
    pub weight: bool,
    /// Italic ones, by slanting upright ones.
    pub style: bool,
}

impl FontSynthesis {
    /// `font-synthesis: none`.
    pub const NONE: Self = Self {
        weight: false,
        style: false,
    };
}

impl Default for FontSynthesis {
    fn default() -> Self {
        Self {
            weight: true,
            style: true,
        }
    }
}

impl Default for FontRequest {
    fn default() -> Self {
        Self::new([FontFamily::Generic(GenericFamily::Serif)])
    }
}

impl FontRequest {
    /// A regular-weight, upright request.
    pub fn new(families: impl IntoIterator<Item = FontFamily>) -> Self {
        Self {
            families: families.into_iter().collect(),
            weight: 400,
            width: NORMAL_WIDTH,
            italic: false,
            lang: None,
            font_synthesis: FontSynthesis::default(),
            variations: Vec::new(),
            optical_sizing: true,
        }
    }

    /// Whether axes of fonts are set by hand.
    fn tunes(&self) -> bool {
        !self.variations.is_empty() || !self.optical_sizing
    }

    /// Sets the weight.
    pub fn with_weight(mut self, weight: u16) -> Self {
        self.weight = weight;
        self
    }

    /// Sets the width, as a fraction of the normal one.
    pub fn with_width(mut self, width: f32) -> Self {
        self.width = font_width(width);
        self
    }

    /// Sets italic.
    pub fn with_italic(mut self, italic: bool) -> Self {
        self.italic = italic;
        self
    }
}

/// Font-wide measures scaled to a size, in CSS pixels.
///
/// Offsets count downwards from the baseline, so a strikeout is negative.
#[derive(Clone, Copy, PartialEq, Debug, Default)]
pub struct FontMetrics {
    /// Height above the baseline, positive.
    pub ascent: f32,
    /// Depth below the baseline, positive.
    pub descent: f32,
    /// Extra space between lines.
    pub line_gap: f32,
    /// Height of a lowercase x (the `ex` unit).
    pub x_height: f32,
    /// Height of capitals.
    pub cap_height: f32,
    /// Centre of the underline.
    pub underline_offset: f32,
    /// Thickness of the underline.
    pub underline_thickness: f32,
    /// Centre of the strikeout line.
    pub strikeout_offset: f32,
    /// Thickness of the strikeout line.
    pub strikeout_thickness: f32,
}

/// Cache limits of a [`FontContext`].
#[derive(Clone, Copy, Debug)]
pub struct FontBudget {
    /// Mapped font files. These are clean, file-backed pages that the OS can
    /// drop, so this bounds address space more than physical memory. The font
    /// in use always stays loaded, even if it alone is larger.
    pub mapped_font_bytes: usize,
    /// Faces kept parsed at once. Bounds the heap used by shaping tables. Those
    /// of the system are shared with other contexts.
    pub loaded_fonts: usize,
    /// Rasterised glyphs.
    pub glyph_bytes: usize,
}

impl Default for FontBudget {
    fn default() -> Self {
        Self {
            mapped_font_bytes: 256 << 20,
            loaded_fonts: 64,
            glyph_bytes: 2 << 20,
        }
    }
}

/// Bytes held by a [`FontContext`].
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub struct FontMemory {
    /// Font files currently mapped (file-backed, not heap).
    pub mapped_font_bytes: usize,
    /// Fonts registered from memory (heap).
    pub registered_font_bytes: usize,
    /// Rasterised glyphs (heap).
    pub glyph_cache_bytes: usize,
    /// Font records and fallback tables (heap, estimated). Excludes the
    /// system font index and parsed shaping tables, which the font crates own.
    pub lookup_bytes: usize,
}

/// Finds, loads, shapes with and rasterises fonts.
///
/// Methods take `&self`; the caches use interior mutability. The type is
/// `Send` but not `Sync`, so use one context per thread. To paint on another
/// thread, hand it [`RasterAssets`](crate::RasterAssets).
pub struct FontContext {
    pub(crate) inner: RefCell<Inner>,
    pub(crate) glyphs: RefCell<GlyphCache>,
}

/// Where a face comes from.
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
enum Source {
    /// A face of a system family or one added with `register_font`.
    Family(FamilyId, usize),
    /// Index of a face added with `register_font_face`.
    Web(u32),
}

/// Everything needed to load a face again after eviction.
#[derive(Clone, PartialEq, Eq, Hash)]
struct RecordKey {
    metrics: FaceMetrics,
    source: Source,
    /// Axis settings as tag and `f32` bits.
    axes: Vec<([u8; 4], u32)>,
    embolden: bool,
    skew: i8,
}

pub(crate) struct Record {
    key: RecordKey,
    /// Range of the optical size axis, if the face has one that is not set yet.
    opsz: Option<(f32, f32)>,
    /// Names the face among those of all contexts.
    face: u32,
}

/// What rasterising needs of a font: its parsed file, which is shared, and the
/// synthesised settings.
#[derive(Clone)]
pub(crate) struct SharedFont {
    pub font: Font,
    /// Unique in the process, unlike a [`FontId`].
    pub face: u32,
    pub embolden: bool,
    pub skew: i8,
}

pub(crate) struct Loaded {
    pub face: Arc<Face>,
    /// Shaping plans of the face with their features, oldest first. They are
    /// looked up here first, as that takes no lock.
    pub plans: Vec<Plan>,
    used: u64,
}

/// A resolved request.
pub(crate) struct Stack {
    used: u64,
    bytes: usize,
    request: Arc<FontRequest>,
    pub lang: Option<harfrust::Language>,
    fonts: Vec<FontId>,
    /// Characters that needed a search, with their result.
    chars: HashMap<char, FontId>,
    /// Whether the first font has all of printable ASCII, once known.
    ascii: Option<bool>,
}

pub(crate) struct Inner {
    /// Fonts added with `register_font`.
    collection: Collection,
    /// Whether the system's fonts are there, too.
    system: bool,
    /// The families of the system that were used.
    installed: HashMap<FamilyId, FamilyInfo>,
    /// Faces from `@font-face` rules. Entries stay, their data may go.
    web: Vec<WebFace>,
    /// Lowercase family names and the faces they have.
    web_families: HashMap<String, Vec<u32>>,
    records: Vec<Record>,
    ids: HashMap<RecordKey, FontId>,
    // IDs are permanent. Avoid cloning and hashing all axes for each run.
    last_size: Option<(FontId, u32, FontId)>,
    last_stack: usize,
    loaded: HashMap<FontId, Loaded>,
    loaded_bytes: usize,
    registered_bytes: usize,
    clock: u64,
    budget: FontBudget,
    stacks: Vec<Stack>,
    stack_index: HashMap<Arc<FontRequest>, usize>,
    stack_bytes: usize,
    /// Reused between shaping calls.
    pub buffer: Option<Buffer>,
}

static NEXT_FACE: AtomicU32 = AtomicU32::new(0);

/// Fallback results kept per stack before starting over.
const MAX_CACHED_CHARS: usize = 4096;
/// Maximum number of cached resolved requests.
const MAX_STACKS: usize = 512;
/// Shared request data and resolved faces. Character maps have their own limit.
const STACK_BYTES: usize = 512 << 10;

fn stack_bytes(request: &FontRequest, face_capacity: usize) -> usize {
    let names = request.families.iter().map(|family| match family {
        FontFamily::Named(s) | FontFamily::Local(s, _) => s.len(),
        FontFamily::Generic(_) => 0,
    });
    size_of::<FontRequest>()
        + std::mem::size_of_val(request.families.as_slice())
        + std::mem::size_of_val(request.variations.as_slice())
        + request.lang.as_deref().map_or(0, str::len)
        + names.sum::<usize>()
        + face_capacity * size_of::<FontId>()
}

/// Fonts with wide symbol coverage, tried when script fallback finds nothing.
const SYMBOL_FAMILIES: &[&str] = &[
    "Apple Symbols",
    "Zapf Dingbats",
    "Lucida Grande",
    "Menlo",
    "STIX Two Math",
    "Arial Unicode MS",
    "Segoe UI Symbol",
    "DejaVu Sans",
    "Noto Sans Symbols",
    "Noto Sans Symbols 2",
    "Noto Sans Symbols2",
    "Noto Sans Math",
];

impl Default for FontContext {
    fn default() -> Self {
        Self::new()
    }
}

impl FontContext {
    /// A context with the fonts of the system and default cache limits.
    pub fn new() -> Self {
        Self::with_budget(FontBudget::default())
    }

    /// A context with the fonts of the system.
    pub fn with_budget(budget: FontBudget) -> Self {
        Self::build(budget, true)
    }

    /// A context that only knows fonts passed to [`register_font`](Self::register_font).
    pub fn without_system_fonts(budget: FontBudget) -> Self {
        Self::build(budget, false)
    }

    fn build(budget: FontBudget, system_fonts: bool) -> Self {
        Self {
            inner: RefCell::new(Inner {
                collection: installed::empty(),
                system: system_fonts,
                installed: HashMap::new(),
                web: Vec::new(),
                web_families: HashMap::new(),
                records: Vec::new(),
                ids: HashMap::new(),
                last_size: None,
                last_stack: 0,
                loaded: HashMap::new(),
                loaded_bytes: 0,
                registered_bytes: 0,
                clock: 0,
                budget,
                stacks: Vec::new(),
                stack_index: HashMap::new(),
                stack_bytes: 0,
                buffer: None,
            }),
            glyphs: RefCell::new(GlyphCache::new(budget.glyph_bytes)),
        }
    }

    /// Adds a font file (`ttf`, `otf`, `ttc`, `woff` or `woff2`), optionally
    /// under another family name. Returns the number of faces found; malformed
    /// data gives zero.
    ///
    /// Weight and style come from the font itself. Use
    /// [`register_font_face`](Self::register_font_face) for `@font-face` rules.
    pub fn register_font(&self, data: Vec<u8>, family: Option<&str>) -> usize {
        let Ok(data) = unpack_font(data) else {
            return 0;
        };
        let inner = &mut *self.inner.borrow_mut();
        let len = data.len();
        let added = inner.collection.register_fonts(
            Blob::from(data),
            Some(FontInfoOverride {
                family_name: family,
                ..Default::default()
            }),
        );
        let faces = added.iter().map(|(_, fonts)| fonts.len()).sum();
        if faces > 0 {
            inner.registered_bytes += len;
            // Registering puts new faces in front, which shifts the indices
            // that records use. Resolve them to their new places.
            for (family, fonts) in &added {
                for record in inner.records.iter_mut() {
                    if let Source::Family(f, index) = &mut record.key.source {
                        if f == family {
                            *index += fonts.len();
                        }
                    }
                }
            }
            inner.ids = inner
                .records
                .iter()
                .enumerate()
                .map(|(i, r)| (r.key.clone(), FontId(i as u32)))
                .collect();
            inner.clear_stacks();
        }
        faces
    }

    /// Adds the font of an `@font-face` rule: `ttf`, `otf`, `woff` or `woff2`
    /// data, or the first face of a `ttc`.
    ///
    /// Once a family name has a face, it hides a system family of that name.
    /// Register faces in the order of their rules: where several match and
    /// have a character, the last one is used.
    pub fn register_font_face(&self, data: Vec<u8>, face: FontFace) -> Result<(), FontError> {
        let data = Arc::new(unpack_font(data)?);
        let font = read_font(&data)?;
        let axis = |tag: &[u8; 4]| {
            let axis = font.axes().get_by_tag(skrifa::Tag::new(tag))?;
            let (min, max) = (axis.min_value(), axis.max_value());
            (min <= max).then_some((min, max))
        };
        let slant = match (axis(b"ital"), axis(b"slnt")) {
            (Some((_, max)), _) if max >= 1.0 => Some((*b"ital", 1.0)),
            (_, Some((min, max))) => Some((*b"slnt", (-14f32).clamp(min, max))),
            _ => None,
        };
        let web = WebFace {
            weight_axis: axis(b"wght"),
            width_axis: axis(b"wdth"),
            size_axis: axis(b"opsz"),
            slant,
            data: Some(data.clone()),
            face,
        };
        let inner = &mut *self.inner.borrow_mut();
        inner.registered_bytes += data.len();
        let name = web.face.family.trim().to_lowercase();
        let index = inner.web.len() as u32;
        inner.web_families.entry(name).or_default().push(index);
        inner.web.push(web);
        inner.clear_stacks();
        Ok(())
    }

    /// Takes away one face from [`register_font_face`](Self::register_font_face): of those with
    /// these descriptors the one in place `nth`. As with
    /// [`clear_font_faces`](Self::clear_font_faces), what was drawn with it before paints no
    /// text there.
    pub fn remove_font_face(&self, face: &FontFace, nth: usize) -> bool {
        let inner = &mut *self.inner.borrow_mut();
        let name = face.family.trim().to_lowercase();
        let Some(family) = inner.web_families.get_mut(&name) else { return false };
        let is_it = |i: &&u32| inner.web.get(**i as usize).is_some_and(|w| w.face == *face);
        let Some(index) = family.iter().filter(is_it).nth(nth).copied() else { return false };
        family.retain(|i| *i != index);
        if family.is_empty() {
            inner.web_families.remove(&name);
        }
        if let Some(web) = inner.web.get_mut(index as usize) {
            if let Some(data) = web.data.take() {
                inner.registered_bytes -= data.len();
            }
            web.face.unicode_range = Vec::new();
        }
        let records = &inner.records;
        inner.loaded.retain(|id, _| records.get(id.0 as usize).is_some_and(|r| r.key.source != Source::Web(index)));
        inner.clear_stacks();
        self.glyphs.borrow_mut().clear();
        true
    }

    /// Forgets all faces from [`register_font_face`](Self::register_font_face)
    /// and frees their data, for when a page is left. Display lists that still
    /// use them paint no text there.
    pub fn clear_font_faces(&self) {
        let inner = &mut *self.inner.borrow_mut();
        for face in &mut inner.web {
            if let Some(data) = face.data.take() {
                inner.registered_bytes -= data.len();
            }
            face.face.unicode_range = Vec::new();
        }
        inner.web_families = HashMap::new();
        let records = &inner.records;
        inner.loaded.retain(|id, _| {
            let record = records.get(id.0 as usize);
            record.is_some_and(|r| matches!(r.key.source, Source::Family(..)))
        });
        inner.clear_stacks();
        self.glyphs.borrow_mut().clear();
    }

    /// The font that sets the line metrics for a request: the first available
    /// one in its list.
    pub fn primary_font(&self, request: &FontRequest, size_px: f32) -> Option<FontId> {
        let inner = &mut *self.inner.borrow_mut();
        inner.with_stack(request, |inner, stack| {
            inner.primary(stack).map(|id| inner.sized(id, size_px))
        })
    }

    /// Metrics of [`primary_font`](Self::primary_font), for the line strut
    /// and for `ex` units.
    pub fn primary_metrics(&self, request: &FontRequest, size_px: f32) -> FontMetrics {
        self.primary_font(request, size_px)
            .map(|id| self.metrics(id, size_px))
            .unwrap_or_default()
    }

    /// Metrics of a font at a size.
    pub fn metrics(&self, font: FontId, size_px: f32) -> FontMetrics {
        let inner = &mut *self.inner.borrow_mut();
        inner.metrics(font, clean_size(size_px)).unwrap_or_default()
    }

    /// How far lines of a font reach above and below the baseline, in whole
    /// pixels, without the gap between lines.
    pub fn line_extent(&self, font: FontId, size_px: f32) -> (f32, f32) {
        let inner = &mut *self.inner.borrow_mut();
        inner.line_extent(font, clean_size(size_px))
    }

    /// Family name of a font, for diagnostics.
    pub fn family_name(&self, font: FontId) -> Option<String> {
        let inner = &mut *self.inner.borrow_mut();
        match inner.records.get(font.0 as usize)?.key.source {
            Source::Family(family, _) => Some(inner.family(family)?.name().to_owned()),
            Source::Web(i) => Some(inner.web.get(i as usize)?.face.family.clone()),
        }
    }

    /// Bytes held, by category.
    pub fn memory_usage(&self) -> FontMemory {
        let inner = self.inner.borrow();
        let chars: usize = inner
            .stacks
            .iter()
            .map(|s| s.chars.capacity() * (size_of::<(char, FontId)>() + 1))
            .sum();
        FontMemory {
            mapped_font_bytes: inner.loaded_bytes,
            registered_font_bytes: inner.registered_bytes,
            glyph_cache_bytes: self.glyphs.borrow().bytes(),
            lookup_bytes: chars
                + inner.records.capacity() * size_of::<Record>()
                + inner.ids.capacity() * size_of::<(RecordKey, FontId)>()
                + inner.stacks.capacity() * size_of::<Stack>()
                + inner.stack_index.capacity() * size_of::<(Arc<FontRequest>, usize)>()
                + inner.stack_bytes,
        }
    }

    /// Drops everything that can be rebuilt: glyphs, mapped fonts and
    /// fallback results. Font ids stay valid.
    ///
    /// Returns the bytes released: the glyph cache (heap) plus the font files
    /// that were mapped (file-backed pages the OS can drop). Fonts of the
    /// system that no other context uses are closed, too.
    pub fn purge(&self) -> usize {
        let glyphs = self.glyphs.borrow_mut().clear();
        let inner = &mut *self.inner.borrow_mut();
        let mapped = std::mem::take(&mut inner.loaded_bytes);
        inner.loaded = HashMap::new();
        inner.clear_stacks();
        inner.buffer = None;
        opened::release();
        glyphs + mapped
    }

    /// Drops rasterised glyphs only, down to `keep` bytes (0 for all).
    /// Returns the bytes freed. Cheaper than [`purge`](Self::purge): fonts
    /// stay loaded, so the next paint only rasterises again.
    pub fn trim_glyphs(&self, keep: usize) -> usize {
        self.glyphs.borrow_mut().trim_to(keep)
    }

    /// The number of the face behind an id.
    pub(crate) fn face_number(&self, id: FontId) -> Option<u32> {
        let inner = self.inner.borrow();
        inner.records.get(id.0 as usize).map(|r| r.face)
    }

    /// A font for use on any thread. Loads it if necessary; the copy shares
    /// the data and stays valid when this context evicts the font.
    pub(crate) fn share(&self, id: FontId) -> Option<SharedFont> {
        let inner = &mut *self.inner.borrow_mut();
        let font = inner.load(id)?.face.font.clone();
        let record = inner.records.get(id.0 as usize)?;
        Some(SharedFont {
            font,
            face: record.face,
            embolden: record.key.embolden,
            skew: record.key.skew,
        })
    }
}

/// Limits a font size to what the fixed-point font code handles.
pub(crate) fn clean_size(size: f32) -> f32 {
    if size.is_finite() {
        size.clamp(0.0, 10_000.0)
    } else {
        0.0
    }
}

pub(crate) fn scaled_metrics(font: &Font, size: f32) -> FontMetrics {
    let m = font.metrics().scaled_f32(size);
    let s = font.style_metrics().scaled_f32(size);
    let line = m.h_line();
    let (ascent, descent, gap) = line.map_or((size * 0.8, size * 0.2, 0.0), |l| {
        (l.ascender, -l.descender, l.line_gap)
    });
    // Zero or missing values fall back to common proportions.
    let or = |v: Option<f32>, factor: f32| v.filter(|v| *v > 0.0).unwrap_or(size * factor);
    let x_height = or(m.x_height(), 0.5);
    let underline = s.underline().filter(|u| u.thickness > 0.0);
    let strike = s.strike_through().filter(|u| u.thickness > 0.0);
    let thickness = underline.map_or(size / 14.0, |u| u.thickness);
    FontMetrics {
        ascent: ascent.max(0.0),
        descent: descent.max(0.0),
        line_gap: gap.max(0.0),
        x_height,
        cap_height: or(m.cap_height(), 0.7),
        underline_offset: underline.map_or(size * 0.1, |u| -u.position),
        underline_thickness: thickness,
        strikeout_offset: strike.map_or(-x_height * 0.5, |u| -(u.position - u.thickness / 2.0)),
        strikeout_thickness: strike.map_or(thickness, |u| u.thickness),
    }
}

/// A font file, on the heap or mapped.
pub(crate) type FontBytes = Arc<dyn AsRef<[u8]> + Send + Sync>;

impl Inner {
    /// The family with a name. Added fonts hide those of the system.
    fn family_id(&mut self, name: &str) -> Option<FamilyId> {
        let own = self.collection.family_id(name);
        own.or_else(|| self.system.then(|| opened::by_name(name)).flatten())
    }

    fn family(&mut self, id: FamilyId) -> Option<FamilyInfo> {
        if let Some(known) = self.installed.get(&id) {
            return Some(known.clone());
        }
        if let Some(own) = self.collection.family(id) {
            return Some(own);
        }
        let info = self.system.then(|| opened::family(id)).flatten()?;
        self.installed.insert(id, info.clone());
        Some(info)
    }

    fn clear_stacks(&mut self) {
        self.stacks = Vec::new();
        self.stack_index = HashMap::new();
        self.stack_bytes = 0;
    }

    /// Keep a temporary stack alive only for the operation using it.
    pub fn with_stack<R>(
        &mut self,
        request: &FontRequest,
        use_stack: impl FnOnce(&mut Self, usize) -> R,
    ) -> R {
        self.clock = self.clock.saturating_add(1);
        // An eviction can swap another stack into this position. Always
        // compare the entire request, even on consecutive calls.
        let recent = self
            .stacks
            .get(self.last_stack)
            .filter(|s| s.request.as_ref() == request)
            .map(|_| self.last_stack);
        if let Some(i) = recent.or_else(|| self.stack_index.get(request).copied()) {
            self.last_stack = i;
            self.stacks[i].used = self.clock;
            return use_stack(self, i);
        }
        let mut fonts = Vec::new();
        for family in &request.families {
            match family {
                FontFamily::Named(name) if self.push_web(name, request, &mut fonts) => {}
                FontFamily::Local(name, metrics) => {
                    let id = self.family_id(name);
                    fonts.extend(id.and_then(|f| self.local_face(f, request, *metrics)));
                }
                FontFamily::Named(name) => {
                    let id = self.family_id(name);
                    fonts.extend(id.and_then(|f| self.face(f, request)));
                }
                FontFamily::Generic(g) => self.push_generic(*g, request, &mut fonts),
            }
        }
        if fonts.is_empty() {
            self.push_generic(GenericFamily::Serif, request, &mut fonts);
        }
        if fonts.is_empty() {
            // No known serif font: take any family, so that text is visible.
            let own = self.collection.family_ids().next();
            let any = own.or_else(|| self.system.then(opened::any).flatten());
            fonts.extend(any.and_then(|f| self.face(f, request)));
        }
        let mut seen = Vec::with_capacity(fonts.len());
        fonts.retain(|f| {
            !seen.contains(f) && {
                seen.push(*f);
                true
            }
        });
        let bytes = stack_bytes(request, fonts.capacity());
        // Two entries larger than half the budget cannot coexist. Let the
        // incumbent survive alternating requests instead of missing on both.
        let temporary = bytes > STACK_BYTES
            || (bytes > STACK_BYTES / 2 && self.stacks.iter().any(|s| s.bytes > STACK_BYTES / 2));
        if !temporary {
            while self.stacks.len() >= MAX_STACKS || bytes > STACK_BYTES - self.stack_bytes {
                let Some((i, _)) = self.stacks.iter().enumerate().min_by_key(|(_, s)| s.used)
                else {
                    break;
                };
                let old = self.stacks.swap_remove(i);
                self.stack_bytes -= old.bytes;
                self.stack_index.remove(&old.request);
                if let Some(moved) = self.stacks.get(i) {
                    self.stack_index.insert(moved.request.clone(), i);
                }
            }
        }
        let request = Arc::new(request.clone());
        self.stacks.push(Stack {
            used: self.clock,
            bytes,
            lang: request.lang.as_deref().and_then(harfrust::Language::new),
            request: request.clone(),
            fonts,
            chars: HashMap::new(),
            ascii: None,
        });
        let i = self.stacks.len() - 1;
        if temporary {
            let result = use_stack(self, i);
            self.stacks.pop();
            result
        } else {
            self.stack_bytes += bytes;
            self.last_stack = i;
            self.stack_index.insert(request, i);
            use_stack(self, i)
        }
    }

    fn push_generic(&mut self, g: GenericFamily, request: &FontRequest, out: &mut Vec<FontId>) {
        use fontique::GenericFamily as F;
        let generic = match g {
            GenericFamily::Serif => F::Serif,
            GenericFamily::SansSerif => F::SansSerif,
            GenericFamily::Monospace => F::Monospace,
            GenericFamily::Cursive => F::Cursive,
            GenericFamily::Fantasy => F::Fantasy,
            GenericFamily::SystemUi => F::SystemUi,
            GenericFamily::Emoji => F::Emoji,
            GenericFamily::Math => F::Math,
        };
        let mut families = match self.system {
            true => opened::generic(generic),
            false => Vec::new(),
        };
        if cfg!(target_os = "macos") && g == GenericFamily::Monospace {
            // What browsers and editors use there, not the thin system default.
            families.splice(..0, self.family_id("Menlo"));
        }
        for f in families {
            out.extend(self.face(f, request));
        }
    }

    /// Adds the matching web fonts of a family. Returns false if it has none.
    fn push_web(&mut self, family: &str, request: &FontRequest, out: &mut Vec<FontId>) -> bool {
        if self.web_families.is_empty() {
            return false;
        }
        let Some(faces) = self.web_families.get(&family.trim().to_lowercase()) else {
            return false;
        };
        let faces: Vec<(u32, &WebFace)> = faces
            .iter()
            .filter_map(|i| Some((*i, self.web.get(*i as usize)?)))
            .collect();
        let weight = request.weight.clamp(1, 1000);
        for i in matching(&faces, request.width, weight, request.italic) {
            let web = &self.web[i as usize];
            let (low, high) = web.face.weight;
            let mut axes = Vec::new();
            if let Some((min, max)) = web.weight_axis {
                let v = weight.max(low).min(high.max(low));
                axes.push((*b"wght", f32::from(v).clamp(min, max).to_bits()));
            }
            if let Some((min, max)) = web.width_axis {
                let (low, high) = web.face.width;
                let v = request.width.max(low).min(high.max(low));
                axes.push((*b"wdth", (f32::from(v) / 10.0).clamp(min, max).to_bits()));
            }
            let slanted = web.face.style != FontFaceStyle::Normal;
            let mut skew = 0;
            // A face declared as italic is taken to be drawn that way, unless
            // an axis controls it.
            match web.slant {
                Some((tag, v)) if request.italic || slanted => axes.push((tag, v.to_bits())),
                None if request.italic && !slanted => skew = 14,
                _ => {}
            }
            let mut size_axis = web.size_axis;
            if request.tunes() {
                let own = web.data.clone().and_then(|data| Font::new(data as FontBytes, 0));
                let own = own.iter().flat_map(|f| f.axes().iter()).map(|a| Axis {
                    tag: a.tag().to_be_bytes(),
                    min: a.min_value(),
                    max: a.max_value(),
                    default: a.default_value(),
                });
                let open = tune(&mut axes, request, own, self.records.len());
                size_axis = size_axis.filter(|_| open);
            }
            let key = RecordKey {
                metrics: web.face.metrics,
                source: Source::Web(i),
                axes,
                embolden: request.font_synthesis.weight && weight >= 600 && high < 600,
                skew: if request.font_synthesis.style { skew } else { 0 },
            };
            out.push(self.intern(key, size_axis, None));
        }
        true
    }

    /// Best face of a family. Does not load the font.
    fn face(&mut self, family: FamilyId, request: &FontRequest) -> Option<FontId> {
        self.local_face(family, request, FaceMetrics::default())
    }

    fn local_face(
        &mut self,
        family: FamilyId,
        request: &FontRequest,
        metrics: FaceMetrics,
    ) -> Option<FontId> {
        let attributes = Attributes::new(
            FontWidth::from_ratio(f32::from(request.width) / 1000.0),
            if request.italic {
                FontStyle::Italic
            } else {
                FontStyle::Normal
            },
            FontWeight::new(f32::from(request.weight.clamp(1, 1000))),
        );
        let info = self.family(family)?;
        let index =
            info.match_index(attributes.width, attributes.style, attributes.weight, true)?;
        let index = upright(info.fonts(), index);
        let face = info.fonts().get(index)?;
        let synthesis = face.synthesis(attributes.width, attributes.style, attributes.weight);
        let opsz = face
            .axes()
            .iter()
            .find(|a| a.tag.into_bytes() == *b"opsz")
            .map(|a| (a.min, a.max));
        // Pages can ask for any width; what the font does not have is not another instance.
        let within = |tag: [u8; 4], v: f32| match face.axes().iter().find(|a| a.tag.into_bytes() == tag) {
            Some(a) if tag == *b"wdth" => v.max(a.min).min(a.max),
            _ => v,
        };
        let mut axes = synthesis
            .variation_settings()
            .map(|(tag, v)| (tag.to_bytes(), within(tag.to_bytes(), v).to_bits()))
            .collect();
        let mut opsz = opsz;
        if request.tunes() {
            let own = face.axes().iter().map(|a| Axis {
                tag: a.tag.into_bytes(),
                min: a.min,
                max: a.max,
                default: a.default,
            });
            let open = tune(&mut axes, request, own, self.records.len());
            opsz = opsz.filter(|_| open);
        }
        let may = request.font_synthesis;
        let skew = synthesis.skew().filter(|_| may.style);
        Some(self.intern(
            RecordKey {
                metrics,
                source: Source::Family(family, index),
                axes,
                embolden: may.weight && synthesis.embolden(),
                skew: skew.unwrap_or(0.0) as i8,
            },
            opsz,
            Some(face),
        ))
    }

    fn intern(
        &mut self,
        mut key: RecordKey,
        opsz: Option<(f32, f32)>,
        info: Option<&FontInfo>,
    ) -> FontId {
        if let Some(id) = self.ids.get(&key) {
            return *id;
        }
        // Varying CSS metrics must not mint unlimited IDs for one local font.
        if self.records.len() >= 4096
            && key.metrics != FaceMetrics::default()
            && matches!(key.source, Source::Family(..))
        {
            key.metrics = FaceMetrics::default();
            if let Some(id) = self.ids.get(&key) {
                return *id;
            }
        }
        let id = FontId(self.records.len() as u32);
        let new = || NEXT_FACE.fetch_add(1, Ordering::Relaxed);
        let (bold, skew) = (key.embolden, key.skew);
        let face = info.and_then(|i| opened::number(i, &key.axes, bold, skew, new));
        self.records.push(Record {
            key: key.clone(),
            opsz,
            face: face.unwrap_or_else(new),
        });
        self.ids.insert(key, id);
        id
    }

    /// The variant of a font for a size (CSS `font-optical-sizing: auto`).
    /// Fonts without an optical size axis are returned as they are.
    pub fn sized(&mut self, id: FontId, size: f32) -> FontId {
        let Some(record) = self.records.get(id.0 as usize) else {
            return id;
        };
        let Some((min, max)) = record.opsz else {
            return id;
        };
        // Whole pixels keep the number of instances small.
        let opsz = clean_size(size).round().max(min).min(max);
        let bits = opsz.to_bits();
        if let Some((base, size, sized)) = self.last_size {
            if base == id && size == bits {
                return sized;
            }
        }
        let mut key = record.key.clone();
        key.axes.push((*b"opsz", bits));
        let sized = self.optical_face(key);
        self.last_size = Some((id, bits, sized));
        sized
    }

    fn optical_face(&mut self, key: RecordKey) -> FontId {
        if let Some(id) = self.ids.get(&key) {
            return *id;
        }
        let family = match key.source {
            Source::Family(family, index) => self.family(family).map(|f| (f, index)),
            Source::Web(_) => None,
        };
        let info = family.as_ref().and_then(|(f, i)| f.fonts().get(*i));
        self.intern(key, None, info)
    }

    /// The file of a font, the index of the face in it, and the bytes to count.
    pub fn data(&mut self, id: FontId) -> Option<(FontBytes, u32, usize)> {
        Some(match self.records.get(id.0 as usize)?.key.source {
            Source::Family(family, index) => {
                let family = self.family(family)?;
                let info = family.fonts().get(index)?;
                let blob = info.load(None)?;
                let bytes = blob.as_ref().len();
                (Arc::new(blob), info.index(), bytes)
            }
            // Counted when it was registered.
            Source::Web(i) => (self.web.get(i as usize)?.data.clone()?, 0, 0),
        })
    }

    /// The face behind an id, opened.
    fn face_of(&mut self, id: FontId) -> Option<Arc<Face>> {
        if let Source::Family(family, index) = self.records.get(id.0 as usize)?.key.source {
            let family = self.family(family)?;
            let axes = &self.records.get(id.0 as usize)?.key.axes;
            if let Some(face) = opened::open(family.fonts().get(index)?, axes) {
                return Some(face);
            }
        }
        let (data, index, bytes) = self.data(id)?;
        let axes = &self.records.get(id.0 as usize)?.key.axes;
        Some(Face::new(Font::new(data, index)?, axes, bytes))
    }

    pub fn load(&mut self, id: FontId) -> Option<&mut Loaded> {
        self.clock += 1;
        let clock = self.clock;
        if !self.loaded.contains_key(&id) {
            let face = self.face_of(id)?;
            self.make_room(face.bytes);
            self.loaded_bytes += face.bytes;
            self.loaded.insert(
                id,
                Loaded {
                    face,
                    plans: Vec::new(),
                    used: clock,
                },
            );
        }
        let loaded = self.loaded.get_mut(&id)?;
        loaded.used = clock;
        Some(loaded)
    }

    pub(crate) fn adjustments(&self, id: FontId) -> FaceMetrics {
        self.records
            .get(id.0 as usize)
            .map(|r| r.key.metrics)
            .unwrap_or_default()
    }

    fn metrics(&mut self, id: FontId, size: f32) -> Option<FontMetrics> {
        let adjust = self.adjustments(id);
        let size = adjust.size(size);
        let mut m = scaled_metrics(&self.load(id)?.face.font, size);
        (m.ascent, m.descent, m.line_gap) = adjust.line(size, m.ascent, m.descent, m.line_gap);
        Some(m)
    }

    /// See [`FontContext::line_extent`].
    pub fn line_extent(&mut self, id: FontId, size: f32) -> (f32, f32) {
        let Some(m) = self.metrics(id, size) else {
            return (0.0, 0.0);
        };
        let (mut ascent, descent) = (m.ascent.round(), m.descent.round());
        if cfg!(target_os = "macos") {
            // Browsers on macOS give these three old families more room, and
            // pages are designed around the resulting line heights.
            let old = |name: &str| matches!(name, "Times" | "Helvetica" | "Courier");
            let old = match self.records.get(id.0 as usize).map(|r| r.key.source) {
                Some(Source::Family(f, _)) => self.family(f).is_some_and(|f| old(f.name())),
                Some(Source::Web(i)) => self.web.get(i as usize).is_some_and(|w| old(&w.face.family)),
                None => false,
            };
            if old && !self.adjustments(id).overrides_ascent_or_descent() {
                ascent += ((ascent + descent) * 0.15 + 0.5).floor();
            }
        }
        (ascent, descent)
    }

    /// Whether a font has a form of a character for vertical lines.
    pub fn has_vertical_form(&mut self, id: FontId, c: char) -> bool {
        let Some(face) = self.load(id).map(|l| l.face.clone()) else {
            return false;
        };
        if let Some(known) = face.known().vertical.get(&c) {
            return *known;
        }
        let mut buffer = Buffer::new();
        buffer.set_direction(harfrust::Direction::TopToBottom);
        buffer.push(c.into(), 0);
        buffer.guess_segment_properties();
        let options = harfrust::ShapeOptions::new();
        let font = harfrust::ShaperFont::new(&face.font);
        let done = harfrust::shape(&font, &mut buffer, options).is_ok();
        let usual = face.font.charmap().map_unicode(c).map(|g| g.to_u32());
        let glyph = buffer.glyph_infos().first().map(|g| g.glyph_id);
        let own = done && glyph.is_some() && glyph != usual;
        face.known().vertical.insert(c, own);
        own
    }

    /// Evicts the least recently used fonts until `incoming` bytes fit.
    fn make_room(&mut self, incoming: usize) {
        while !self.loaded.is_empty()
            && (self.loaded_bytes + incoming > self.budget.mapped_font_bytes
                || self.loaded.len() >= self.budget.loaded_fonts.max(1))
        {
            let Some(oldest) = self.loaded.iter().min_by_key(|(_, l)| l.used).map(|e| *e.0) else {
                return;
            };
            if let Some(l) = self.loaded.remove(&oldest) {
                self.loaded_bytes -= l.face.bytes;
            }
        }
    }

    /// Whether the unicode range of a font includes a character.
    fn allows(&self, id: FontId, c: char) -> bool {
        match self.records.get(id.0 as usize).map(|r| r.key.source) {
            Some(Source::Web(i)) => self.web.get(i as usize).is_some_and(|w| w.allows(c)),
            _ => true,
        }
    }

    fn covers(&mut self, id: FontId, c: char) -> bool {
        self.allows(id, c)
            && self
                .load(id)
                .is_some_and(|l| l.face.font.charmap().map_unicode(c).is_some())
    }

    /// First font of a stack that can be loaded. Its unicode range has to
    /// include the space, unless no font has that.
    pub fn primary(&mut self, stack: usize) -> Option<FontId> {
        let mut other = None;
        for i in 0..self.stacks[stack].fonts.len() {
            let id = self.stacks[stack].fonts[i];
            if self.load(id).is_some() {
                if self.allows(id, ' ') {
                    return Some(id);
                }
                other.get_or_insert(id);
            }
        }
        other
    }

    pub fn stack_lang(&self, stack: usize) -> Option<harfrust::Language> {
        self.stacks[stack].lang.clone()
    }

    /// The primary font, if it covers printable ASCII.
    pub fn ascii_font(&mut self, stack: usize) -> Option<FontId> {
        let id = self.primary(stack)?;
        if self.stacks[stack].ascii.is_none() {
            // A font before the primary one may be meant for some letters.
            let before = self.stacks[stack].fonts.iter().take_while(|f| **f != id);
            let ok = !before
                .copied()
                .any(|f| (' '..='~').any(|c| self.allows(f, c)))
                && (' '..='~').all(|c| self.covers(id, c));
            self.stacks[stack].ascii = Some(ok);
        }
        self.stacks[stack].ascii.unwrap_or(false).then_some(id)
    }

    /// The font for one grapheme cluster.
    pub fn font_for_cluster(&mut self, stack: usize, cluster: &str) -> Option<FontId> {
        let mut chars = cluster.chars().filter(|c| !is_ignorable(*c));
        let base = chars.next().unwrap_or(' ');
        let has_marks = chars.next().is_some();
        let emoji = cluster.contains('\u{FE0F}')
            || (is_emoji_by_default(base) && !cluster.contains('\u{FE0E}'));
        if !has_marks && !cluster.contains('\u{FE0F}') && !cluster.contains('\u{FE0E}') {
            if let Some(id) = self.stacks[stack].chars.get(&base) {
                return Some(*id);
            }
            let id = self.search(stack, cluster, base, emoji)?;
            let cache = &mut self.stacks[stack].chars;
            if cache.len() >= MAX_CACHED_CHARS {
                cache.clear();
            }
            cache.insert(base, id);
            return Some(id);
        }
        self.search(stack, cluster, base, emoji)
    }

    fn search(&mut self, stack: usize, cluster: &str, base: char, emoji: bool) -> Option<FontId> {
        let request = self.stacks[stack].request.clone();
        let mut candidates = Vec::new();
        if emoji {
            self.push_generic(GenericFamily::Emoji, &request, &mut candidates);
        }
        candidates.extend_from_slice(&self.stacks[stack].fonts);

        // A font with the whole cluster wins over one with only its base, so
        // that marks attach; among equals, list order decides.
        let mut base_only = None;
        if let Some(id) = self.pick(&candidates, cluster, base, &mut base_only) {
            return Some(id);
        }
        let mut fallback = Vec::new();
        self.push_script_fallbacks(&request, cluster, &mut fallback);
        self.push_generic(GenericFamily::Emoji, &request, &mut fallback);
        for name in SYMBOL_FAMILIES {
            if let Some(f) = self.family_id(name) {
                fallback.extend(self.face(f, &request));
            }
        }
        self.pick(&fallback, cluster, base, &mut base_only)
            .or(base_only)
            .or_else(|| self.primary(stack))
    }

    fn pick(
        &mut self,
        fonts: &[FontId],
        cluster: &str,
        base: char,
        base_only: &mut Option<FontId>,
    ) -> Option<FontId> {
        for &id in fonts {
            if !self.covers(id, base) {
                continue;
            }
            let all = cluster
                .chars()
                .all(|c| is_ignorable(c) || self.covers(id, c));
            if all {
                return Some(id);
            }
            base_only.get_or_insert(id);
        }
        None
    }

    fn push_script_fallbacks(
        &mut self,
        request: &FontRequest,
        cluster: &str,
        out: &mut Vec<FontId>,
    ) {
        use harfrust::Script;
        let lang = request
            .lang
            .as_deref()
            .and_then(|l| Language::parse(l).ok());
        let script = cluster
            .chars()
            .map(|c| harfrust::unicode::script(c as u32))
            .find(|s| ![Script::COMMON, Script::INHERITED, Script::UNKNOWN].contains(s));
        // Shared punctuation such as "、" is found in Han fonts.
        let han = *b"Hani";
        let script = script.map_or(han, |s| s.tag().to_be_bytes());
        for tag in [script, han] {
            let script = fontique::Script::from_bytes(tag);
            if script.sample().is_none() {
                continue;
            }
            let key = FallbackKey::new(script, lang.as_ref());
            let families: Vec<FamilyId> = match self.system {
                true => opened::fallbacks(key),
                false => self.collection.fallback_families(key).collect(),
            };
            for f in families {
                out.extend(self.face(f, request));
            }
            if tag == han {
                break;
            }
        }
    }
}

/// Characters that never need a glyph of their own.
pub(crate) fn is_ignorable(c: char) -> bool {
    c.is_control()
        || matches!(c, '\u{AD}' | '\u{34F}' | '\u{61C}' | '\u{180B}'..='\u{180F}'
            | '\u{200B}'..='\u{200F}' | '\u{202A}'..='\u{202E}' | '\u{2060}'..='\u{206F}'
            | '\u{FE00}'..='\u{FE0F}' | '\u{FEFF}' | '\u{E0000}'..='\u{E0FFF}')
}

/// Characters shown as emoji unless text style is asked for (Unicode's
/// `Emoji_Presentation`, simplified to whole blocks above U+1F300).
fn is_emoji_by_default(c: char) -> bool {
    if c < '\u{231A}' {
        return false;
    }
    matches!(c as u32,
        0x231A..=0x231B | 0x23E9..=0x23EC | 0x23F0 | 0x23F3 | 0x25FD..=0x25FE
        | 0x2614..=0x2615 | 0x2648..=0x2653 | 0x267F | 0x2693 | 0x26A1 | 0x26AA..=0x26AB
        | 0x26BD..=0x26BE | 0x26C4..=0x26C5 | 0x26CE | 0x26D4 | 0x26EA | 0x26F2..=0x26F3
        | 0x26F5 | 0x26FA | 0x26FD | 0x2705 | 0x270A..=0x270B | 0x2728 | 0x274C | 0x274E
        | 0x2753..=0x2755 | 0x2757 | 0x2795..=0x2797 | 0x27B0 | 0x27BF | 0x2B1B..=0x2B1C
        | 0x2B50 | 0x2B55 | 0x1F004 | 0x1F0CF | 0x1F18E | 0x1F191..=0x1F19A
        | 0x1F1E6..=0x1F202 | 0x1F21A | 0x1F22F | 0x1F232..=0x1F23A | 0x1F250..=0x1F251
        | 0x1F300..=0x1F64F | 0x1F680..=0x1F6FF | 0x1F7E0..=0x1F7EB | 0x1F900..=0x1F9FF
        | 0x1FA70..=0x1FAFF)
}

/// Two faces of Helvetica Neue, Medium Italic and Thin Italic, do not say where it is
/// asked for that they are slanted. One that has a double by what it says of itself is
/// not taken if only its name tells that it is.
fn upright(fonts: &[FontInfo], index: usize) -> usize {
    let same = |a: &FontInfo, b: &FontInfo| {
        (a.width(), a.style(), a.weight()) == (b.width(), b.style(), b.weight())
    };
    let slanted = |face: &FontInfo| {
        let Some(data) = face.load(None) else {
            return false;
        };
        let Ok(font) = skrifa::FontRef::from_index(data.as_ref(), face.index()) else {
            return false;
        };
        let mut names = skrifa::MetadataProvider::localized_strings(&font, skrifa::string::StringId::SUBFAMILY_NAME);
        names.any(|name| name.chars().collect::<String>().ends_with("Italic"))
    };
    let Some(face) = fonts.get(index).filter(|f| f.style() == FontStyle::Normal) else {
        return index;
    };
    let mut others = (0..fonts.len()).filter(|i| *i != index && same(&fonts[*i], face)).peekable();
    if others.peek().is_none() || !slanted(face) {
        return index;
    }
    others.find(|i| !slanted(&fonts[*i])).unwrap_or(index)
}

/// Reads unpacked font data, and refuses what cannot be drawn with.
fn read_font(data: &Arc<Vec<u8>>) -> Result<Font, FontError> {
    let blob: Arc<dyn AsRef<[u8]> + Send + Sync> = data.clone();
    let font = Font::new(blob, 0).ok_or(FontError::Unsupported)?;
    // Fewer than 16 are invalid, and `usvg` panics below 12.
    // `units_per_em` puts a default in the place of 0.
    let stated = skrifa::raw::FontRef::from_index(data, 0).ok().and_then(|f| f.head().ok()).map(|h| h.units_per_em());
    if font.num_glyphs() == 0 || font.units_per_em() < 16 || stated.is_some_and(|u| u < 16) {
        return Err(FontError::Unsupported);
    }
    Ok(font)
}

/// Whether [`FontContext::register_font_face`] takes this, which has gone through
/// [`unpack_font`].
pub fn is_font(data: &Arc<Vec<u8>>) -> bool {
    read_font(data).is_ok()
}

#[test]
fn stack_keys_share_the_request_and_long_names_limit_the_cache() {
    let context = FontContext::without_system_fonts(FontBudget::default());
    let inner = &mut *context.inner.borrow_mut();
    let mut request = FontRequest::new([FontFamily::Named("x".repeat(STACK_BYTES / 2))]);
    let first = inner.with_stack(&request, |_, i| i);
    let (key, _) = inner.stack_index.get_key_value(&request).unwrap();
    assert!(Arc::ptr_eq(key, &inner.stacks[first].request));
    let saved = Arc::clone(key);
    assert_eq!(inner.with_stack(&request, |_, i| i), first);
    request.weight += 1;
    inner.with_stack(&request, |inner, i| {
        assert_eq!(*inner.stacks[i].request, request)
    });
    request.families = vec![FontFamily::Named("x".repeat(STACK_BYTES))];
    inner.with_stack(&request, |inner, i| {
        assert_eq!(*inner.stacks[i].request, request)
    });
    assert_eq!(inner.stacks.len(), 1);
    assert!(Arc::ptr_eq(&saved, &inner.stacks[first].request));
    assert!(inner.stack_bytes <= STACK_BYTES);
    inner.clear_stacks();
    assert_eq!(inner.stack_bytes, 0);
}

#[test]
fn stack_eviction_preserves_recent_requests_and_indices() {
    let context = FontContext::without_system_fonts(FontBudget::default());
    let inner = &mut *context.inner.borrow_mut();
    let request = |name: &str| FontRequest::new([FontFamily::Named(name.repeat(STACK_BYTES / 3))]);
    let (a, b, c) = (request("a"), request("b"), request("c"));
    for r in [&b, &a, &a, &c] {
        inner.with_stack(r, |_, _| ());
    }
    assert_eq!(inner.stacks.len(), 2);
    assert!(!inner.stack_index.contains_key(&b));
    for r in [&a, &c] {
        assert_eq!(inner.stacks[inner.stack_index[r]].request.as_ref(), r);
    }
    assert!(inner.stack_bytes <= STACK_BYTES);
}

#[test]
fn repeated_font_keys_skip_the_maps() {
    let context = FontContext::without_system_fonts(FontBudget::default());
    let inner = &mut *context.inner.borrow_mut();
    let request = FontRequest::default();
    let first = inner.with_stack(&request, |_, i| i);
    let index = std::mem::take(&mut inner.stack_index);
    assert_eq!(inner.with_stack(&request, |_, i| i), first);
    inner.stack_index = index;
    let key = RecordKey {
        metrics: FaceMetrics::default(),
        source: Source::Web(0),
        axes: vec![],
        embolden: false,
        skew: 0,
    };
    let base = inner.intern(key, Some((8.0, 72.0)), None);
    let small = inner.sized(base, 12.0);
    let ids = std::mem::take(&mut inner.ids);
    assert_eq!(inner.sized(base, 12.1), small);
    inner.ids = ids;
    assert_ne!(inner.sized(base, 13.0), small);
    assert_eq!(inner.records.len(), 3);
}
