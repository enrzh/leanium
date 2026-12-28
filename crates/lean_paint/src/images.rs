//! Image storage and decoding.
//!
//! The store keeps the encoded file and decodes when an image is painted, at
//! a size that suits the destination. Decoded pixels are a cache with a byte
//! budget: evicted ones are decoded again when needed.
//!
//! [`crate::decode`] makes the reduced sizes without a full-size copy where the
//! format allows it.

use crate::anim::{self, Animation, Index as FrameIndex, PixelRect};
use crate::canvas2d::CanvasCell;
use crate::glyphs::QuickState;
use crate::decode;
use crate::fonts::FontContext;
use crate::shrink::{Need, Scale};
use crate::svg_text::SvgFonts;
use crate::sheet;
use crate::svg::{self, InlineSvg, IntrinsicSize, Request};
use lean_decode::papers::Paper;
use lean_sys::PageVec;
use lean_mem::BudgetedCache;
use std::cell::{Cell, RefCell};
use std::collections::{HashMap, HashSet};
use std::fmt;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::time::{Duration, Instant};
use tiny_skia::PixmapRef;

/// Identifies an image in an [`ImageStore`]. Ids are never reused.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub struct ImageId(pub(crate) u32);

/// Why an image was rejected.
#[derive(Clone, PartialEq, Eq, Debug)]
pub enum ImageError {
    /// The data is in no supported format, or its header is damaged.
    Unsupported(String),
    /// Width or height is zero or above the limit.
    BadSize,
}

impl fmt::Display for ImageError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Unsupported(why) => write!(f, "unsupported image: {why}"),
            Self::BadSize => f.write_str("image has an invalid size"),
        }
    }
}

impl std::error::Error for ImageError {}

/// How often an animation plays.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum LoopCount {
    /// For ever.
    Infinite,
    /// This many plays in all, at least one. A GIF that says "repeat n times"
    /// plays `n + 1` times; one without that extension plays once.
    Times(u32),
}

/// What an animated image is.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct AnimationInfo {
    /// Frames that are used (at most 8192).
    pub frames: u32,
    /// How often it plays.
    pub loops: LoopCount,
    /// One play, with delays of 10 ms or less counted as 100 ms.
    pub loop_duration: Duration,
}

/// The answer of [`ImageStore::animate`].
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct AnimationStep {
    /// Where the picture is different from before, in its natural pixels;
    /// `None` if nothing changed.
    pub changed: Option<PixelRect>,
    /// When to call again, on the clock that was passed in. `None` if the
    /// picture does not change by itself any more (not visible, a still, or
    /// the last play is over).
    pub next_due: Option<Duration>,
    /// The last frame of the last play is shown.
    pub finished: bool,
}

/// Bytes held by an [`ImageStore`].
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub struct ImageMemory {
    /// Encoded files. The buffers are shared with whoever passed them in.
    pub encoded_bytes: usize,
    /// Decoded pixels that count towards the budget.
    pub decoded_bytes: usize,
    /// Pixels added with [`ImageStore::add_rgba`], which cannot be evicted.
    pub raw_bytes: usize,
}

pub(crate) const MAX_SIDE: u32 = 32_767;
/// Bound on what one decode may allocate.
pub(crate) const MAX_DECODE_BYTES: u64 = 512 << 20;

/// Premultiplied RGBA pixels.
pub(crate) struct Pixels {
    pub width: u32,
    pub height: u32,
    /// If these are only some columns of a picture: how many are missing on the
    /// left, and how many there are in all.
    pub cut: Option<(u32, u32)>,
    /// Freed images leave no unused memory behind in this process.
    pub data: PageVec<u8>,
}

impl Pixels {
    pub fn view(&self) -> Option<PixmapRef<'_>> {
        PixmapRef::from_bytes(&self.data, self.width, self.height)
    }
}

/// The images of a display list, as the painter sees them. The store of the
/// page thread and the snapshot of a raster thread both provide it.
pub(crate) trait Images {
    /// Natural size in pixels.
    fn natural(&self, id: ImageId) -> Option<(u32, u32)>;
    /// Whether an image is an SVG document, or a page of a PDF file.
    fn is_vector(&self, id: ImageId) -> bool;
    /// The limit for decoded pixels.
    fn budget(&self) -> usize;
    /// Pixels at least as large as needed, or at natural size if that is
    /// smaller. Columns that are not needed can be missing.
    /// They may be a reduced version of the image, whose size depends only on
    /// the arguments. Not for SVG documents.
    fn pixels(&self, id: ImageId, need: Need) -> Option<Arc<Pixels>>;
    /// A drawing of an SVG document.
    fn drawing(&self, id: ImageId, request: Request) -> Option<Arc<Pixels>>;
    /// The cache for the images of a nested list, and where to note those
    /// that are left out for now.
    fn shared(&self) -> (&DecodedImages, Option<&RefCell<Vec<Undecoded>>>);
}

/// What an image is made from. Cheap to clone and usable from any thread.
#[derive(Clone)]
pub(crate) enum Source {
    /// A file. The buffer is shared with whoever passed it in.
    File(Arc<[u8]>),
    /// Added as pixels.
    Raw(Arc<Pixels>),
    /// What a canvas has drawn at the time.
    Canvas(Arc<CanvasCell>),
    /// A page of a PDF file, see [`crate::sheet`].
    Sheet(Arc<Paper>, u32),
}

/// A number for a picture that no other has had.
pub(crate) fn serial() -> u64 {
    static NEXT: AtomicU64 = AtomicU64::new(0);
    NEXT.fetch_add(1, Ordering::Relaxed)
}

/// An image without its decoded pixels.
#[derive(Clone)]
pub(crate) struct Entry {
    pub(crate) source: Source,
    /// Names the image among those of all stores.
    serial: u64,
    /// Size after applying the EXIF orientation.
    pub width: u32,
    pub height: u32,
    /// Set for SVG documents and pages of PDF files.
    pub vector: Option<IntrinsicSize>,
    /// For the text in an SVG document.
    fonts: Option<Arc<SvgFonts>>,
    /// The frames of an animated GIF, PNG or WebP.
    animation: Option<Arc<FrameIndex>>,
    /// See [`ImageStore::add_of`].
    site: Option<Arc<str>>,
}

impl Entry {
    pub fn serial(&self) -> u64 {
        self.serial
    }

    pub fn new(source: Source, width: u32, height: u32) -> Self {
        Self {
            source,
            serial: serial(),
            width,
            height,
            vector: None,
            fonts: None,
            animation: None,
            site: None,
        }
    }
}

/// What is decoded from one encoded image: the pixels of a bitmap, or the
/// drawings of an SVG document (oldest first). One cache entry per image.
#[derive(Default)]
struct Decoded {
    pixels: Vec<(Scale, Arc<Pixels>)>,
    drawings: Vec<(Request, Arc<Pixels>)>,
    /// When it was used last, from [`Decodes::now`].
    used: Cell<u64>,
}

/// Sizes of a bitmap that are kept, if a page shows it at several.
const MAX_SIZES: usize = 4;
/// Bytes of them, unless there is only one.
const MAX_SIZES_BYTES: usize = 1 << 20;
/// Bytes of decoded images that stay for any time within the budget. Above
/// that only those stay that were used in the last [`RECENT`] milliseconds.
/// So a page that is scrolled keeps those around the viewport, and one that
/// needs many at once does not decode them over and over.
const SETTLED: usize = 4 << 20;
const RECENT: u64 = 400;

impl Decoded {
    fn bytes(&self) -> usize {
        let drawings = self.drawings.iter().map(|d| &d.1);
        self.pixels.iter().map(|p| &p.1).chain(drawings).map(|p| p.data.len()).sum()
    }
}

/// Which decoded form of an image is wanted.
#[derive(Clone, Copy, PartialEq)]
enum Form {
    /// All of a bitmap at some size.
    Reduced(Scale),
    Drawing(Request),
}

impl Form {
    fn make(&self, entry: &Entry) -> Option<Pixels> {
        match (self, &entry.source) {
            (Form::Reduced(scale), Source::File(file)) => decode::decode_of(file, *scale, entry.site.as_deref()),
            (Form::Drawing(request), Source::File(file)) => svg::rasterize(file, request, entry.fonts.as_deref()),
            (Form::Drawing(request), Source::Sheet(paper, page)) => sheet::draw(paper, *page, request),
            _ => None,
        }
    }
}

type DecodedCache = BudgetedCache<u64, Decoded>;

/// Decoded images within a byte budget, by [`Entry::serial`].
struct Decodes {
    budget: usize,
    /// Evicted least recently used first.
    cache: DecodedCache,
    /// The newest decode if it alone exceeds the budget: the image being
    /// painted always stays, even if it is larger. Dropped at the next decode.
    oversize: Option<(u64, Decoded)>,
    /// Images with a damaged body; do not try again.
    failed: HashSet<u64>,
    start: Instant,
}

impl Decodes {
    fn new(budget: usize) -> Self {
        Self {
            budget,
            cache: BudgetedCache::new(budget),
            oversize: None,
            failed: HashSet::new(),
            start: Instant::now(),
        }
    }

    /// Milliseconds since it was made.
    fn now(&self) -> u64 {
        self.start.elapsed().as_millis() as u64
    }

    /// The decoded data of an image; marks it as used.
    fn get(&self, serial: u64) -> Option<&Decoded> {
        let decoded = match &self.oversize {
            Some((i, d)) if *i == serial => d,
            _ => self.cache.get(&serial)?,
        };
        decoded.used.set(self.now());
        Some(decoded)
    }

    /// Drops what was not used since `since`, except for [`SETTLED`] bytes.
    fn settle(&mut self, since: u64) {
        if self.cache.bytes() <= SETTLED {
            return;
        }
        let times = self.cache.iter().map(|(serial, d)| (d.used.get(), *serial));
        let mut old: Vec<(u64, u64)> = times.filter(|t| t.0 < since).collect();
        old.sort_unstable();
        for (_, serial) in old {
            if self.cache.bytes() <= SETTLED {
                break;
            }
            self.cache.remove(&serial);
        }
    }

    fn find(&self, entry: &Entry, form: &Form) -> Option<Arc<Pixels>> {
        let decoded = self.get(entry.serial)?;
        match form {
            // Keeping to one size, even if there is a finer one, makes the
            // result independent of what was painted before.
            Form::Reduced(s) => decoded.pixels.iter().find(|p| p.0.has(s)).map(|p| &p.1),
            Form::Drawing(r) => decoded.drawings.iter().find(|d| d.0 == *r).map(|d| &d.1),
        }
        .cloned()
    }

    /// What to make of an image if a form of it is not there. A picture that
    /// has been cut in another place moves: then all of it, once.
    fn missing(&self, entry: &Entry, form: Form) -> Form {
        match form {
            Form::Reduced(s) => {
                let moves = self.get(entry.serial).is_some_and(|d| d.pixels.iter().any(|p| p.0.whole() == s.whole()));
                Form::Reduced(if moves { s.whole() } else { s })
            }
            Form::Drawing(_) => form,
        }
    }

    /// The newest pixels of a bitmap, at whatever size.
    fn any(&self, entry: &Entry) -> Option<Arc<Pixels>> {
        self.get(entry.serial)?.pixels.last().map(|p| p.1.clone())
    }

    /// Keeps a new decode. `None` marks the image as damaged.
    fn finish(&mut self, serial: u64, form: &Form, pixels: Option<Pixels>) -> Option<Arc<Pixels>> {
        let Some(pixels) = pixels.map(Arc::new) else {
            self.failed.insert(serial);
            return None;
        };
        let mut decoded = self.take(serial).unwrap_or_default();
        match form {
            Form::Reduced(scale) => {
                decoded.pixels.retain(|p| !scale.has(&p.0));
                decoded.pixels.push((*scale, pixels.clone()));
                let most = MAX_SIZES_BYTES.min(self.budget.saturating_sub(DecodedCache::OVERHEAD));
                while decoded.pixels.len() > MAX_SIZES || decoded.pixels.len() > 1 && decoded.bytes() > most {
                    decoded.pixels.remove(0);
                }
            }
            Form::Drawing(request) => {
                decoded.drawings.push((*request, pixels.clone()));
                // Too much for the budget: older drawings of the same document go.
                while decoded.bytes() + DecodedCache::OVERHEAD > self.budget
                    && decoded.drawings.len() > 1
                {
                    decoded.drawings.remove(0);
                }
            }
        }
        self.oversize = None;
        let now = self.now();
        decoded.used.set(now);
        let cost = decoded.bytes();
        if let Err(decoded) = self.cache.insert(serial, decoded, cost) {
            self.oversize = Some((serial, decoded));
        }
        self.settle(now.saturating_sub(RECENT));
        Some(pixels)
    }

    /// Removes the decoded data of an image.
    fn take(&mut self, serial: u64) -> Option<Decoded> {
        if self.oversize.as_ref().is_some_and(|o| o.0 == serial) {
            return self.oversize.take().map(|o| o.1);
        }
        self.cache.remove(&serial)
    }

    fn trim(&mut self, keep: usize) -> usize {
        // The newest decode may sit outside the ordinary cache.
        let large = self.oversize.as_ref().map_or(0, |(_, d)| d.bytes());
        if large > keep {
            self.oversize = None;
            large + self.cache.trim_to(keep)
        } else {
            self.cache.trim_to(keep - large)
        }
    }

    /// Pixel bytes held: what the cache charges, minus its bookkeeping.
    fn bytes(&self) -> usize {
        self.cache.bytes() - self.cache.len() * DecodedCache::OVERHEAD
            + self.oversize.as_ref().map_or(0, |o| o.1.bytes())
    }
}

struct Inner {
    entries: HashMap<ImageId, Entry, QuickState>,
    next: u32,
    /// `decoded_bytes` is not kept here; see [`Decodes::bytes`].
    memory: ImageMemory,
    decodes: Decodes,
    inline: Inline,
    /// Animations that are being shown, by image.
    playing: HashMap<ImageId, Animation, QuickState>,
    /// When each animation began, on the clock of the caller.
    began: HashMap<ImageId, Duration, QuickState>,
}

/// Inline SVG fragments that are in the store.
#[derive(Default)]
struct Inline {
    /// By the hash of the finished document: the image and when it was asked
    /// for last.
    known: HashMap<u64, (ImageId, u64)>,
    clock: u64,
    bytes: usize,
}

/// Holds images and decodes them on demand.
///
/// Methods take `&self`; the cache uses interior mutability. To paint on
/// another thread, hand it [`RasterAssets`](crate::RasterAssets).
pub struct ImageStore {
    inner: RefCell<Inner>,
    /// For nested lists, whose images are in other stores.
    nested: DecodedImages,
}

impl Default for ImageStore {
    fn default() -> Self {
        Self::new(32 << 20)
    }
}

impl ImageStore {
    /// Creates a store that keeps up to `decoded_budget` bytes of decoded
    /// pixels. The image being painted always stays, even if it is larger.
    pub fn new(decoded_budget: usize) -> Self {
        Self {
            inner: RefCell::new(Inner {
                entries: HashMap::default(),
                next: 0,
                memory: ImageMemory::default(),
                decodes: Decodes::new(decoded_budget),
                inline: Inline::default(),
                playing: HashMap::default(),
                began: HashMap::default(),
            }),
            nested: DecodedImages::new(decoded_budget),
        }
    }

    /// Adds a PNG, JPEG, GIF (first frame), WebP, AVIF (still, where the
    /// system reads it) or SVG file. Only the header
    /// is read; damage further on leaves out the rows after it, or all of them.
    ///
    /// Colours with an ICC profile, or as a PNG describes them, become sRGB.
    /// CMYK profiles are ignored. The Exif orientation is applied.
    ///
    /// SVG documents are drawn at the size they are painted at, so they stay
    /// sharp at any scale. Text in them needs [`load_svg_fonts`](Self::load_svg_fonts).
    pub fn add(&self, encoded: impl Into<Arc<[u8]>>) -> Result<ImageId, ImageError> {
        self.add_of(encoded, None)
    }

    /// The same for a file of a known site: `site` names it together with the
    /// site of the page that shows it. Pictures that the system decodes, in
    /// processes of their own, only share one with others that have the same
    /// name here, and with none if they have no name.
    pub fn add_of(&self, encoded: impl Into<Arc<[u8]>>, site: Option<&str>) -> Result<ImageId, ImageError> {
        let encoded = encoded.into();
        if svg::looks_like_svg(&encoded) {
            return self.add_svg(encoded);
        }
        let (width, height) = decode::size(&encoded)?;
        // Not with a turned picture: the frames would not fit.
        let animation = FrameIndex::open(&encoded)
            .filter(|i| (i.width, i.height) == (width, height))
            .map(Arc::new);
        let inner = &mut *self.inner.borrow_mut();
        Ok(inner.insert(Entry { animation, site: site.map(Arc::from), ..Entry::new(Source::File(encoded), width, height) }))
    }

    fn add_svg(&self, encoded: Arc<[u8]>) -> Result<ImageId, ImageError> {
        let intrinsic = svg::intrinsic_size(&encoded)
            .ok_or_else(|| ImageError::Unsupported("damaged SVG document".into()))?;
        let (w, h) = svg::natural_size(&encoded, &intrinsic);
        let side = |v: f32| v.round().max(1.0) as u32;
        check_size(side(w), side(h))?;
        let inner = &mut *self.inner.borrow_mut();
        Ok(inner.insert(Entry {
            vector: Some(intrinsic),
            ..Entry::new(Source::File(encoded), side(w), side(h))
        }))
    }

    /// Finds the fonts for the text of an SVG document; without them it is not
    /// drawn. Costs nothing but a look at the file if it has no text. Call it
    /// after adding the image, and again when web fonts have arrived. Returns
    /// whether the picture has changed.
    ///
    /// `<text>`, `<tspan>` and `<textPath>` work with all lists of positions,
    /// `text-anchor`, `dominant-baseline`, spacing and decorations. Slanted or
    /// bold styles that a family lacks are not imitated.
    pub fn load_svg_fonts(&self, id: ImageId, fonts: &FontContext) -> bool {
        let inner = &mut *self.inner.borrow_mut();
        let Some(entry) = inner.entries.get_mut(&id) else {
            return false;
        };
        let Source::File(file) = &entry.source else {
            return false;
        };
        if entry.vector.is_none() {
            return false;
        }
        let found = SvgFonts::find(file, fonts).map(Arc::new);
        if found == entry.fonts {
            return false;
        }
        inner.decodes.take(entry.serial);
        inner.decodes.failed.remove(&entry.serial);
        entry.fonts = found;
        entry.serial = serial();
        true
    }

    /// Adds an inline `<svg>` element, given as its serialised subtree, or
    /// finds it if the same one was added before.
    ///
    /// The text has to be well-formed XML; the SVG and XLink namespaces are
    /// declared if they are not. `currentColor` and `<use>` references inside
    /// the fragment work. See [`InlineSvg`] for what the page decides.
    ///
    /// Equal fragments share one image, so layout can call this each time.
    /// Fragments that have not been asked for the longest are forgotten when
    /// all of them take more than a quarter of the image budget.
    pub fn add_svg_with(&self, source: &str, style: &InlineSvg) -> Result<ImageId, ImageError> {
        let text = svg::inline_document(source, style)
            .ok_or_else(|| ImageError::Unsupported("damaged SVG element".into()))?;
        let mut hasher = std::hash::DefaultHasher::new();
        std::hash::Hash::hash(text.as_bytes(), &mut hasher);
        let hash = std::hash::Hasher::finish(&hasher);
        let limit = {
            let inner = &mut *self.inner.borrow_mut();
            inner.inline.clock += 1;
            let clock = inner.inline.clock;
            if let Some((id, used)) = inner.inline.known.get_mut(&hash) {
                let same =
                    |e: &Entry| matches!(&e.source, Source::File(f) if **f == *text.as_bytes());
                if inner.entries.get(id).is_some_and(same) {
                    *used = clock;
                    return Ok(*id);
                }
            }
            inner.decodes.budget / 4
        };
        let bytes = text.len();
        let id = self.add_svg(text.into_bytes().into())?;
        let gone: Vec<ImageId> = {
            let inline = &mut self.inner.borrow_mut().inline;
            inline.bytes += bytes;
            let clock = inline.clock;
            let mut gone = Vec::new();
            // Two fragments with one hash: the older one stays in the store.
            inline.known.insert(hash, (id, clock));
            if inline.bytes > limit {
                let mut old: Vec<(u64, ImageId)> =
                    inline.known.values().map(|v| (v.1, v.0)).collect();
                old.sort_unstable_by_key(|o| o.0);
                old.pop();
                old.truncate(old.len().div_ceil(2));
                gone.extend(old.into_iter().map(|o| o.1));
            }
            gone
        };
        for id in gone {
            self.remove(id);
        }
        Ok(id)
    }

    /// Adds straight-alpha RGBA pixels, four bytes each, row by row.
    pub fn add_rgba(
        &self,
        width: u32,
        height: u32,
        mut rgba: Vec<u8>,
    ) -> Result<ImageId, ImageError> {
        check_size(width, height)?;
        if rgba.len() as u64 != u64::from(width) * u64::from(height) * 4 {
            return Err(ImageError::BadSize);
        }
        premultiply(&mut rgba);
        Ok(self.add_pixels(width, height, &rgba))
    }

    /// The same for pixels that are premultiplied, as those of a [`Pixmap`](crate::Pixmap).
    /// No channel gets above alpha, whoever has made them.
    pub fn add_premultiplied(&self, width: u32, height: u32, mut rgba: Vec<u8>) -> Result<ImageId, ImageError> {
        check_size(width, height)?;
        if rgba.len() as u64 != u64::from(width) * u64::from(height) * 4 {
            return Err(ImageError::BadSize);
        }
        for px in rgba.as_chunks_mut::<4>().0 {
            let a = px[3];
            px[..3].iter_mut().for_each(|c| *c = (*c).min(a));
        }
        Ok(self.add_pixels(width, height, &rgba))
    }

    fn add_pixels(&self, width: u32, height: u32, rgba: &[u8]) -> ImageId {
        let pixels = Pixels { cut: None, width, height, data: rgba.into() };
        let inner = &mut *self.inner.borrow_mut();
        inner.insert(Entry::new(Source::Raw(Arc::new(pixels)), width, height))
    }

    pub(crate) fn insert(&self, entry: Entry) -> ImageId {
        self.inner.borrow_mut().insert(entry)
    }

    /// Natural size in pixels, with the EXIF orientation applied.
    pub fn size(&self, id: ImageId) -> Option<(u32, u32)> {
        let inner = self.inner.borrow();
        inner.entries.get(&id).map(|e| match &e.source {
            Source::Canvas(c) => c.size(),
            _ => (e.width, e.height),
        })
    }

    /// Adds the pixels of a canvas, which may change.
    pub(crate) fn add_canvas(&self, cell: Arc<CanvasCell>) -> ImageId {
        self.inner.borrow_mut().insert(Entry::new(Source::Canvas(cell), 0, 0))
    }

    /// The canvas behind an image, if it is one.
    pub(crate) fn canvas(&self, id: ImageId) -> Option<Arc<CanvasCell>> {
        match &self.inner.borrow().entries.get(&id)?.source {
            Source::Canvas(c) => Some(c.clone()),
            _ => None,
        }
    }

    /// The size an image declares, for layout (CSS Images 3 section 4.1). An
    /// SVG document may have only some of the parts, for example a ratio but
    /// no width; [`size`](Self::size) then fills in the size of its `viewBox`.
    pub fn intrinsic_size(&self, id: ImageId) -> Option<IntrinsicSize> {
        let inner = self.inner.borrow();
        let e = inner.entries.get(&id)?;
        let (w, h) = match &e.source {
            Source::Canvas(c) => c.size(),
            _ => (e.width, e.height),
        };
        let (w, h) = (w as f32, h as f32);
        Some(e.vector.unwrap_or(IntrinsicSize {
            width: Some(w),
            height: Some(h),
            ratio: Some(w / h),
        }))
    }

    /// Whether an image is an animation (GIF, APNG or WebP with at least two
    /// frames), and how long it plays. See [`crate::anim`](crate) for how a
    /// page drives it.
    pub fn animation_info(&self, id: ImageId) -> Option<AnimationInfo> {
        let inner = self.inner.borrow();
        let index = inner.entries.get(&id)?.animation.as_ref()?;
        Some(AnimationInfo {
            frames: index.frames.len() as u32,
            loops: index.plays.map_or(LoopCount::Infinite, LoopCount::Times),
            loop_duration: Duration::from_millis(index.duration()),
        })
    }

    /// Shows the frame of an animated image that is due at `now`.
    ///
    /// `now` is any monotonic clock of the caller; the first call for an
    /// image defines its start. `visible` is the smallest size, in device
    /// pixels, that the image is painted at, or `None` if it is not painted
    /// (scrolled out, hidden tab, `display: none`): then nothing is decoded,
    /// its canvas is freed, and the picture shows its first frame if it is
    /// painted anyway. A call with a size decodes at most the frames needed to
    /// get from the frame shown to the one that is due, and fewer if the
    /// picture covers itself (see the module docs). Images that are not
    /// animations ignore the call.
    ///
    /// The result says which part of the picture changed, and when to call
    /// again. Display lists keep naming the same [`ImageId`]; paint the part
    /// of the page where the image is shown again (with the usual tiles for
    /// pictures, since the pixels are new) and take new
    /// [`RasterAssets`](crate::RasterAssets).
    pub fn animate(&self, id: ImageId, now: Duration, visible: Option<(f32, f32)>) -> AnimationStep {
        let none = AnimationStep { changed: None, next_due: None, finished: false };
        let inner = &mut *self.inner.borrow_mut();
        let Some(entry) = inner.entries.get_mut(&id) else { return none };
        let (Some(index), Source::File(file)) = (entry.animation.clone(), entry.source.clone()) else {
            return none;
        };
        let began = *inner.began.entry(id).or_insert(now);
        let Some(min) = visible else {
            if inner.playing.remove(&id).is_some() {
                inner.decodes.take(entry.serial);
                entry.serial = serial();
            }
            return none;
        };
        let scale = anim::scale_for((index.width, index.height), min);
        if inner.playing.get(&id).is_some_and(|p| p.scale().den > scale.den) {
            inner.playing.remove(&id);
        }
        let playing = inner.playing.entry(id).or_insert_with(|| Animation::new(file, index.clone(), scale));
        let t = now.saturating_sub(began).as_millis().min(u128::from(u64::MAX >> 1)) as u64;
        let (frame, next, finished) = index.at(t);
        let shown = playing.show(frame);
        if shown.changed.is_some() {
            inner.decodes.take(entry.serial);
            entry.serial = serial();
        }
        let next_due = if shown.partial {
            Some(now + Duration::from_millis(1))
        } else {
            next.map(|ms| began + Duration::from_millis(ms))
        };
        AnimationStep { changed: shown.changed, next_due, finished: finished && !shown.partial }
    }

    /// An image for use on any thread. It stays valid after
    /// [`remove`](Self::remove).
    pub(crate) fn share(&self, id: ImageId) -> Option<Entry> {
        let inner = self.inner.borrow();
        let entry = inner.entries.get(&id)?;
        if let Some(playing) = inner.playing.get(&id) {
            return Some(Entry { source: Source::Raw(playing.canvas().clone()), ..entry.clone() });
        }
        let Source::Canvas(cell) = &entry.source else {
            return Some(entry.clone());
        };
        // The threads get what is drawn now.
        let (pixels, serial) = cell.pixels()?;
        Some(Entry {
            serial,
            ..Entry::new(Source::Raw(pixels.clone()), pixels.width, pixels.height)
        })
    }

    /// Forgets an image. Display lists that still use it paint nothing there.
    pub fn remove(&self, id: ImageId) {
        let inner = &mut *self.inner.borrow_mut();
        let Some(entry) = inner.entries.remove(&id) else {
            return;
        };
        inner.playing.remove(&id);
        inner.began.remove(&id);
        match &entry.source {
            Source::File(e) => {
                inner.memory.encoded_bytes -= e.len();
                inner.decodes.take(entry.serial);
                inner.decodes.failed.remove(&entry.serial);
                if entry.vector.is_some() {
                    let inline = &mut inner.inline;
                    let before = inline.known.len();
                    inline.known.retain(|_, v| v.0 != id);
                    if inline.known.len() < before {
                        inline.bytes -= e.len();
                    }
                }
            }
            Source::Raw(p) => inner.memory.raw_bytes -= p.data.len(),
            Source::Sheet(..) => drop(inner.decodes.take(entry.serial)),
            Source::Canvas(_) => {}
        }
    }

    /// Drops all decoded pixels; they come back on the next paint. Returns
    /// the bytes freed, including the cache's own bookkeeping.
    pub fn purge_decoded(&self) -> usize {
        self.trim_decoded(0)
    }

    /// Drops least recently used decoded pixels until at most `keep` bytes
    /// remain (0 for all). Returns the bytes freed.
    pub fn trim_decoded(&self, keep: usize) -> usize {
        let (freed, remaining) = {
            let inner = &mut *self.inner.borrow_mut();
            let mut freed = inner.decodes.trim(keep);
            // Animations are rebuilt by the next call of `animate`.
            let mut animations = inner.animation_bytes();
            if animations > keep.saturating_sub(inner.decodes.bytes()) {
                freed += inner.drop_animations();
                animations = 0;
            }
            let remaining = keep
                .saturating_sub(inner.decodes.bytes())
                .saturating_sub(animations);
            (freed, remaining)
        };
        freed + self.nested.trim(remaining)
    }

    /// Bytes held, by category.
    pub fn memory_usage(&self) -> ImageMemory {
        let inner = self.inner.borrow();
        ImageMemory {
            decoded_bytes: inner.decodes.bytes() + self.nested.bytes() + inner.animation_bytes(),
            ..inner.memory
        }
    }

    /// `None` if the image is not there or damaged.
    fn form(&self, id: ImageId, form: impl FnOnce(&Entry) -> Form) -> Option<Arc<Pixels>> {
        let inner = &mut *self.inner.borrow_mut();
        let entry = inner.entries.get(&id)?;
        if let Some(playing) = inner.playing.get(&id) {
            return Some(playing.canvas().clone());
        }
        match &entry.source {
            Source::File(_) | Source::Sheet(..) => {}
            Source::Raw(p) => return Some(p.clone()),
            Source::Canvas(c) => return c.pixels().map(|p| p.0),
        }
        let form = form(entry);
        let decodes = &mut inner.decodes;
        if let Some(p) = decodes.find(entry, &form) {
            return Some(p);
        }
        if decodes.failed.contains(&entry.serial) {
            return None;
        }
        let form = decodes.missing(entry, form);
        decodes.finish(entry.serial, &form, form.make(entry))
    }
}

/// The reduced size to decode for a wanted size.
fn reduced(entry: &Entry, need: Need) -> Form {
    Form::Reduced(need.scale((entry.width, entry.height)))
}

impl Images for ImageStore {
    fn natural(&self, id: ImageId) -> Option<(u32, u32)> {
        self.size(id)
    }
    fn is_vector(&self, id: ImageId) -> bool {
        let inner = self.inner.borrow();
        inner.entries.get(&id).is_some_and(|e| e.vector.is_some())
    }
    fn budget(&self) -> usize {
        self.inner.borrow().decodes.budget
    }
    fn pixels(&self, id: ImageId, need: Need) -> Option<Arc<Pixels>> {
        self.form(id, |e| reduced(e, need))
    }
    fn drawing(&self, id: ImageId, request: Request) -> Option<Arc<Pixels>> {
        self.form(id, |_| Form::Drawing(request))
    }
    fn shared(&self) -> (&DecodedImages, Option<&RefCell<Vec<Undecoded>>>) {
        (&self.nested, None)
    }
}

impl Inner {
    /// Bytes of the canvases of animations that are shown.
    fn animation_bytes(&self) -> usize {
        self.playing.values().map(|p| p.bytes()).sum()
    }

    /// Stops all animations and frees their memory; the pictures show their
    /// first frames again until `animate` is called.
    fn drop_animations(&mut self) -> usize {
        let bytes = self.animation_bytes();
        for id in std::mem::take(&mut self.playing).into_keys() {
            if let Some(entry) = self.entries.get_mut(&id) {
                self.decodes.take(entry.serial);
                entry.serial = serial();
            }
        }
        bytes
    }

    fn insert(&mut self, entry: Entry) -> ImageId {
        match &entry.source {
            Source::File(f) => self.memory.encoded_bytes += f.len(),
            Source::Raw(p) => self.memory.raw_bytes += p.data.len(),
            // Its file is counted by whoever shows it.
            Source::Canvas(_) | Source::Sheet(..) => {}
        }
        let id = ImageId(self.next);
        self.next += 1;
        self.entries.insert(id, entry);
        id
    }
}

/// Decoded images of raster threads, within a byte budget of their own.
///
/// Clones share one cache. It is locked to look an image up, once per image
/// drawn, but not while an image is decoded or painted. Threads that need the
/// same image at the same time decode it once.
#[derive(Clone)]
pub struct DecodedImages(Arc<Shared>);

struct Shared {
    state: Mutex<SharedState>,
    /// Signalled after each decode.
    decoded: Condvar,
    budget: usize,
}

struct SharedState {
    decodes: Decodes,
    /// Images that some thread decodes now.
    busy: HashSet<u64>,
}

/// An image larger than this, in pixels, takes longer to decode than there is
/// time for in a frame.
const SLOW: u64 = 1_000_000;

/// An image that is not decoded yet; see
/// [`Rasterizer::render_draft`](crate::Rasterizer::render_draft).
#[derive(Clone)]
pub struct Undecoded {
    entry: Entry,
    form: Form,
}

impl Undecoded {
    /// Whether it is a page of a PDF file, which another process draws. That can
    /// take seconds.
    pub fn is_sheet(&self) -> bool {
        matches!(self.entry.source, Source::Sheet(..))
    }
}

impl PartialEq for Undecoded {
    fn eq(&self, other: &Self) -> bool {
        self.entry.serial == other.entry.serial && self.form == other.form
    }
}

/// Failures remembered before starting over; the images may be long gone.
const MAX_FAILED: usize = 4096;

impl DecodedImages {
    /// An empty cache that keeps up to `budget` bytes of pixels. An image that
    /// is larger stays until the next one is decoded.
    pub fn new(budget: usize) -> Self {
        Self(Arc::new(Shared {
            state: Mutex::new(SharedState {
                decodes: Decodes::new(budget),
                busy: HashSet::new(),
            }),
            decoded: Condvar::new(),
            budget,
        }))
    }

    fn lock(&self) -> MutexGuard<'_, SharedState> {
        self.0.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Bytes of decoded pixels.
    pub fn bytes(&self) -> usize {
        self.lock().decodes.bytes()
    }

    /// Drops least recently used pixels until at most `keep` bytes remain.
    /// Returns the bytes freed.
    pub fn trim(&self, keep: usize) -> usize {
        self.lock().decodes.trim(keep)
    }

    pub(crate) fn budget(&self) -> usize {
        self.0.budget
    }

    pub(crate) fn pixels(&self, entry: &Entry, need: Need) -> Option<Arc<Pixels>> {
        self.form(entry, reduced(entry, need))
    }

    pub(crate) fn drawing(&self, entry: &Entry, request: Request) -> Option<Arc<Pixels>> {
        self.form(entry, Form::Drawing(request))
    }

    /// An image that has to be decoded for a wanted size, if that takes long.
    pub(crate) fn slow(&self, entry: &Entry, need: Need) -> Option<Undecoded> {
        if u64::from(entry.width) * u64::from(entry.height) <= SLOW || !matches!(entry.source, Source::File(_)) {
            return None;
        }
        let scale = need.scale((entry.width, entry.height));
        let state = self.lock();
        let known = state.decodes.failed.contains(&entry.serial)
            || state.decodes.find(entry, &Form::Reduced(scale)).is_some();
        if known {
            return None;
        }
        let form = state.decodes.missing(entry, Form::Reduced(scale));
        Some(Undecoded { entry: entry.clone(), form })
    }

    /// The same for a drawing: a page of a PDF file, which another process has to
    /// draw.
    pub(crate) fn slow_drawing(&self, entry: &Entry, request: Request) -> Option<Undecoded> {
        let form = Form::Drawing(request);
        let slow = matches!(entry.source, Source::Sheet(..)) && self.lock().decodes.find(entry, &form).is_none();
        slow.then(|| Undecoded { entry: entry.clone(), form })
    }

    /// The pixels of an image that are there, at some other size than wanted.
    pub(crate) fn stand_in(&self, entry: &Entry) -> Option<Arc<Pixels>> {
        self.lock().decodes.any(entry)
    }

    /// Decodes an image. Returns when it is there, or known to be damaged.
    pub fn decode(&self, image: &Undecoded) {
        self.form(&image.entry, image.form);
    }

    fn form(&self, entry: &Entry, mut form: Form) -> Option<Arc<Pixels>> {
        match &entry.source {
            Source::File(_) | Source::Sheet(..) => {}
            Source::Raw(p) => return Some(p.clone()),
            Source::Canvas(c) => return c.pixels().map(|p| p.0),
        }
        let serial = entry.serial;
        let mut state = self.lock();
        loop {
            if let Some(p) = state.decodes.find(entry, &form) {
                return Some(p);
            }
            if state.decodes.failed.contains(&serial) {
                return None;
            }
            if state.busy.insert(serial) {
                form = state.decodes.missing(entry, form);
                break;
            }
            state = self
                .0
                .decoded
                .wait(state)
                .unwrap_or_else(|e| e.into_inner());
        }
        drop(state);
        let _busy = Busy(self, serial);
        let pixels = form.make(entry);
        let mut state = self.lock();
        if state.decodes.failed.len() >= MAX_FAILED {
            state.decodes.failed.clear();
        }
        state.decodes.finish(serial, &form, pixels)
    }
}

/// Ends a decode, even one that panics.
struct Busy<'a>(&'a DecodedImages, u64);

impl Drop for Busy<'_> {
    fn drop(&mut self) {
        self.0.lock().busy.remove(&self.1);
        self.0 .0.decoded.notify_all();
    }
}

pub(crate) fn check_size(width: u32, height: u32) -> Result<(), ImageError> {
    if width == 0 || height == 0 || width > MAX_SIDE || height > MAX_SIDE {
        return Err(ImageError::BadSize);
    }
    Ok(())
}

/// Decodes to premultiplied RGBA at full size.
pub(crate) fn decode_rgba(data: &[u8]) -> Option<(u32, u32, Vec<u8>)> {
    let p = decode::decode(data, Scale::FULL)?;
    Some((p.width, p.height, p.data.to_vec()))
}

pub(crate) fn premultiply(rgba: &mut [u8]) {
    for px in rgba.as_chunks_mut::<4>().0 {
        let a = u32::from(px[3]);
        if a < 255 {
            for c in &mut px[..3] {
                *c = crate::geometry::div255(u32::from(*c) * a);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pixels(kb: u32) -> Option<Pixels> {
        let data = vec![9; kb as usize * 1024].as_slice().into();
        Some(Pixels { cut: None, width: 256, height: kb, data })
    }

    #[test]
    fn animations_and_nested_images_share_the_trim_target() {
        let mut data = Vec::new();
        {
            let mut encoder =
                gif::Encoder::new(&mut data, 32, 32, &[0, 0, 0, 255, 255, 255]).unwrap();
            for color in [0u8, 1] {
                let frame = gif::Frame {
                    width: 32,
                    height: 32,
                    delay: 10,
                    buffer: vec![color; 1024].into(),
                    ..Default::default()
                };
                encoder.write_frame(&frame).unwrap();
            }
        }
        let store = ImageStore::default();
        let id = store.add(data).unwrap();
        store.animate(id, Duration::ZERO, Some((32.0, 32.0)));
        let keep = store.inner.borrow().animation_bytes();
        assert!(keep >= 4096);
        let form = Form::Reduced(Scale::FULL);
        store.nested.lock().decodes.finish(1, &form, pixels(1));
        assert_eq!(store.memory_usage().decoded_bytes, keep + 1024);
        store.trim_decoded(keep);
        assert_eq!(store.memory_usage().decoded_bytes, keep);
        assert_eq!(store.nested.bytes(), 0);
    }

    #[test]
    fn partial_trim_counts_the_last_large_decode() {
        let mut d = Decodes::new(8 << 10);
        let form = Form::Reduced(Scale::FULL);
        d.finish(1, &form, pixels(4));
        d.finish(2, &form, pixels(16));
        assert_eq!(d.bytes(), 20 << 10);
        d.trim(17 << 10);
        assert_eq!(d.bytes(), 16 << 10);
        assert_eq!(d.trim(4 << 10), 16 << 10);
        assert_eq!(d.bytes(), 0);
        assert!(d.finish(2, &form, pixels(2)).is_some());
    }

    #[test]
    fn unused_pictures_go_before_the_budget_is_full() {
        let mut d = Decodes::new(32 << 20);
        let form = Form::Reduced(Scale::FULL);
        for i in 0..20 {
            d.finish(i, &form, pixels(512));
        }
        assert_eq!(d.bytes(), 10 << 20);
        d.settle(0);
        assert_eq!(d.bytes(), 10 << 20);
        // As if all but these were painted long ago.
        for i in 0..12 {
            d.get(i).expect("is there").used.set(5000);
        }
        for i in 12..20 {
            assert!(d.cache.contains(&i));
        }
        d.settle(5000);
        assert!((0..12).all(|i| d.cache.contains(&i)));
        assert_eq!(d.bytes(), 6 << 20);
        // Some always stay.
        d.settle(u64::MAX);
        assert!(d.bytes() > SETTLED - (1 << 20) && d.bytes() <= SETTLED);
    }

    #[test]
    fn a_picture_is_kept_at_some_sizes() {
        let mut d = Decodes::new(32 << 20);
        for num in 1..=9 {
            d.finish(1, &Form::Reduced(Scale::new(num, 16)), pixels(64));
        }
        assert_eq!(d.bytes(), MAX_SIZES * (64 << 10));
        // Large ones replace each other.
        d.finish(1, &Form::Reduced(Scale::FULL), pixels(2048));
        assert_eq!(d.bytes(), 2 << 20);
    }
}
