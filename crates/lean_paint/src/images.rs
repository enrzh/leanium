//! Image storage and decoding.
//!
//! The store keeps the encoded file and decodes when an image is painted, at
//! a size that suits the destination. Decoded pixels are a cache with a byte
//! budget: evicted ones are decoded again when needed.
//!
//! Reduced sizes avoid a full-size copy where the format allows it: JPEG skips
//! the high frequencies of its blocks, and PNG is averaged row by row.

use crate::canvas2d::CanvasCell;
use crate::glyphs::QuickState;
use crate::progressive;
use crate::fonts::FontContext;
use crate::svg_text::SvgFonts;
use crate::svg::{self, InlineSvg, IntrinsicSize, Request};
use image::metadata::Orientation;
use image::{DynamicImage, ImageDecoder, ImageReader, Limits};
use lean_sys::PageVec;
use lean_mem::BudgetedCache;
use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::fmt;
use std::io::Cursor;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard};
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

const MAX_SIDE: u32 = 32_767;
/// Bound on what one decode may allocate.
const MAX_DECODE_BYTES: u64 = 512 << 20;

/// Premultiplied RGBA pixels.
pub(crate) struct Pixels {
    pub width: u32,
    pub height: u32,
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
    /// Whether an image is an SVG document.
    fn is_vector(&self, id: ImageId) -> bool;
    /// The limit for decoded pixels.
    fn budget(&self) -> usize;
    /// Pixels at least `min` large, or at natural size if that is smaller.
    /// They may be a reduced version of the image, whose size depends only on
    /// the arguments. Not for SVG documents.
    fn pixels(&self, id: ImageId, min: (f32, f32)) -> Option<Arc<Pixels>>;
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
}

/// A number for a picture that no other has had.
pub(crate) fn serial() -> u64 {
    static NEXT: AtomicU64 = AtomicU64::new(0);
    NEXT.fetch_add(1, Ordering::Relaxed)
}

/// An image without its decoded pixels.
#[derive(Clone)]
pub(crate) struct Entry {
    source: Source,
    /// Names the image among those of all stores.
    serial: u64,
    /// Size after applying the EXIF orientation.
    pub width: u32,
    pub height: u32,
    /// Set for SVG documents.
    pub vector: Option<IntrinsicSize>,
    /// For the text in an SVG document.
    fonts: Option<Arc<SvgFonts>>,
}

impl Entry {
    pub fn serial(&self) -> u64 {
        self.serial
    }

    fn new(source: Source, width: u32, height: u32) -> Self {
        Self {
            source,
            serial: serial(),
            width,
            height,
            vector: None,
            fonts: None,
        }
    }
}

/// What is decoded from one encoded image: the pixels of a bitmap, or the
/// drawings of an SVG document (oldest first). One cache entry per image.
#[derive(Default)]
struct Decoded {
    pixels: Option<Arc<Pixels>>,
    drawings: Vec<(Request, Arc<Pixels>)>,
}

impl Decoded {
    fn bytes(&self) -> usize {
        let drawings: usize = self.drawings.iter().map(|d| d.1.data.len()).sum();
        self.pixels.as_ref().map_or(0, |p| p.data.len()) + drawings
    }
}

/// Which decoded form of an image is wanted.
#[derive(Clone, Copy)]
enum Form {
    /// Divided by this factor.
    Reduced(u32),
    Drawing(Request),
}

impl Form {
    fn make(&self, file: &[u8], entry: &Entry) -> Option<Pixels> {
        match self {
            Form::Reduced(factor) => decode(file, *factor),
            Form::Drawing(request) => svg::rasterize(file, request, entry.fonts.as_deref()),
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
}

impl Decodes {
    fn new(budget: usize) -> Self {
        Self {
            budget,
            cache: BudgetedCache::new(budget),
            oversize: None,
            failed: HashSet::new(),
        }
    }

    /// The decoded data of an image; marks it as used.
    fn get(&self, serial: u64) -> Option<&Decoded> {
        match &self.oversize {
            Some((i, d)) if *i == serial => Some(d),
            _ => self.cache.get(&serial),
        }
    }

    fn find(&self, entry: &Entry, form: &Form) -> Option<Arc<Pixels>> {
        let decoded = self.get(entry.serial)?;
        match form {
            // Keeping to one size, even if there is a finer one, makes the
            // result independent of what was painted before.
            Form::Reduced(f) => decoded.pixels.as_ref().filter(|p| {
                p.width == entry.width.div_ceil(*f) && p.height == entry.height.div_ceil(*f)
            }),
            Form::Drawing(r) => decoded.drawings.iter().find(|d| d.0 == *r).map(|d| &d.1),
        }
        .cloned()
    }

    /// Before decoding: another size of a bitmap goes first, so that both are
    /// never held at once.
    fn prepare(&mut self, serial: u64, form: &Form) {
        if let Form::Reduced(_) = form {
            self.take(serial);
        }
    }

    /// Keeps a new decode. `None` marks the image as damaged.
    fn finish(&mut self, serial: u64, form: &Form, pixels: Option<Pixels>) -> Option<Arc<Pixels>> {
        let Some(pixels) = pixels.map(Arc::new) else {
            self.failed.insert(serial);
            return None;
        };
        let mut decoded = Decoded::default();
        match form {
            Form::Reduced(_) => decoded.pixels = Some(pixels.clone()),
            Form::Drawing(request) => {
                decoded = self.take(serial).unwrap_or_default();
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
        let cost = decoded.bytes();
        if let Err(decoded) = self.cache.insert(serial, decoded, cost) {
            self.oversize = Some((serial, decoded));
        }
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
        let mut freed = self.cache.trim_to(keep);
        if keep == 0 {
            freed += self.oversize.take().map_or(0, |(_, d)| d.bytes());
        }
        freed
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
            }),
            nested: DecodedImages::new(decoded_budget),
        }
    }

    /// Adds a PNG, JPEG, GIF (first frame), WebP or SVG file. Only the header
    /// is read; damage further on shows up as an image that paints nothing.
    ///
    /// SVG documents are drawn at the size they are painted at, so they stay
    /// sharp at any scale. Text in them needs [`load_svg_fonts`](Self::load_svg_fonts).
    pub fn add(&self, encoded: impl Into<Arc<[u8]>>) -> Result<ImageId, ImageError> {
        let encoded = encoded.into();
        if svg::looks_like_svg(&encoded) {
            return self.add_svg(encoded);
        }
        let mut decoder = open(&encoded)?;
        let (mut width, mut height) = decoder.dimensions();
        if swaps_axes(decoder.orientation().unwrap_or(Orientation::NoTransforms)) {
            (width, height) = (height, width);
        }
        drop(decoder);
        check_size(width, height)?;
        let inner = &mut *self.inner.borrow_mut();
        Ok(inner.insert(Entry::new(Source::File(encoded), width, height)))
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
        let pixels = Pixels {
            width,
            height,
            data: rgba.as_slice().into(),
        };
        let inner = &mut *self.inner.borrow_mut();
        Ok(inner.insert(Entry::new(Source::Raw(Arc::new(pixels)), width, height)))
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

    /// An image for use on any thread. It stays valid after
    /// [`remove`](Self::remove).
    pub(crate) fn share(&self, id: ImageId) -> Option<Entry> {
        let inner = self.inner.borrow();
        let entry = inner.entries.get(&id)?;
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
        let freed = self.inner.borrow_mut().decodes.trim(keep);
        freed + self.nested.trim(keep.saturating_sub(self.inner.borrow().decodes.bytes()))
    }

    /// Bytes held, by category.
    pub fn memory_usage(&self) -> ImageMemory {
        let inner = self.inner.borrow();
        ImageMemory {
            decoded_bytes: inner.decodes.bytes() + self.nested.bytes(),
            ..inner.memory
        }
    }

    /// `None` if the image is not there or damaged.
    fn form(&self, id: ImageId, form: impl FnOnce(&Entry) -> Form) -> Option<Arc<Pixels>> {
        let inner = &mut *self.inner.borrow_mut();
        let entry = inner.entries.get(&id)?;
        let file = match &entry.source {
            Source::File(f) => f,
            Source::Raw(p) => return Some(p.clone()),
            Source::Canvas(c) => return c.pixels().map(|p| p.0),
        };
        let form = form(entry);
        let decodes = &mut inner.decodes;
        if let Some(p) = decodes.find(entry, &form) {
            return Some(p);
        }
        if decodes.failed.contains(&entry.serial) {
            return None;
        }
        decodes.prepare(entry.serial, &form);
        decodes.finish(entry.serial, &form, form.make(file, entry))
    }
}

/// The reduced size to decode for a wanted size.
fn reduced(entry: &Entry, min: (f32, f32)) -> Form {
    Form::Reduced(reduction(entry.width, entry.height, min.0, min.1))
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
    fn pixels(&self, id: ImageId, min: (f32, f32)) -> Option<Arc<Pixels>> {
        self.form(id, |e| reduced(e, min))
    }
    fn drawing(&self, id: ImageId, request: Request) -> Option<Arc<Pixels>> {
        self.form(id, |_| Form::Drawing(request))
    }
    fn shared(&self) -> (&DecodedImages, Option<&RefCell<Vec<Undecoded>>>) {
        (&self.nested, None)
    }
}

impl Inner {
    fn insert(&mut self, entry: Entry) -> ImageId {
        match &entry.source {
            Source::File(f) => self.memory.encoded_bytes += f.len(),
            Source::Raw(p) => self.memory.raw_bytes += p.data.len(),
            Source::Canvas(_) => {}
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
    factor: u32,
}

impl PartialEq for Undecoded {
    fn eq(&self, other: &Self) -> bool {
        self.entry.serial == other.entry.serial && self.factor == other.factor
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

    pub(crate) fn pixels(&self, entry: &Entry, min: (f32, f32)) -> Option<Arc<Pixels>> {
        self.form(entry, reduced(entry, min))
    }

    pub(crate) fn drawing(&self, entry: &Entry, request: Request) -> Option<Arc<Pixels>> {
        self.form(entry, Form::Drawing(request))
    }

    /// An image that has to be decoded for a wanted size, if that takes long.
    pub(crate) fn slow(&self, entry: &Entry, min: (f32, f32)) -> Option<Undecoded> {
        if u64::from(entry.width) * u64::from(entry.height) <= SLOW || !matches!(entry.source, Source::File(_)) {
            return None;
        }
        let factor = reduction(entry.width, entry.height, min.0, min.1);
        let state = self.lock();
        let known = state.decodes.failed.contains(&entry.serial)
            || state.decodes.find(entry, &Form::Reduced(factor)).is_some();
        (!known).then(|| Undecoded { entry: entry.clone(), factor })
    }

    /// Decodes an image. Returns when it is there, or known to be damaged.
    pub fn decode(&self, image: &Undecoded) {
        self.form(&image.entry, Form::Reduced(image.factor));
    }

    fn form(&self, entry: &Entry, form: Form) -> Option<Arc<Pixels>> {
        let file = match &entry.source {
            Source::File(f) => f,
            Source::Raw(p) => return Some(p.clone()),
            Source::Canvas(c) => return c.pixels().map(|p| p.0),
        };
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
                break;
            }
            state = self
                .0
                .decoded
                .wait(state)
                .unwrap_or_else(|e| e.into_inner());
        }
        state.decodes.prepare(serial, &form);
        drop(state);
        let _busy = Busy(self, serial);
        let pixels = form.make(file, entry);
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

fn check_size(width: u32, height: u32) -> Result<(), ImageError> {
    if width == 0 || height == 0 || width > MAX_SIDE || height > MAX_SIDE {
        return Err(ImageError::BadSize);
    }
    Ok(())
}

/// Largest power of two to divide the size by, up to 16, that still gives
/// at least the wanted size.
fn reduction(width: u32, height: u32, min_width: f32, min_height: f32) -> u32 {
    let mut factor = 1;
    while factor < 16 {
        let next = (factor * 2) as f32;
        if width as f32 / next < min_width.max(1.0) || height as f32 / next < min_height.max(1.0) {
            break;
        }
        factor *= 2;
    }
    factor
}

fn open(data: &[u8]) -> Result<impl ImageDecoder + '_, ImageError> {
    let mut reader = ImageReader::new(Cursor::new(data))
        .with_guessed_format()
        .map_err(|e| ImageError::Unsupported(e.to_string()))?;
    let mut limits = Limits::default();
    limits.max_image_width = Some(MAX_SIDE);
    limits.max_image_height = Some(MAX_SIDE);
    limits.max_alloc = Some(MAX_DECODE_BYTES);
    reader.limits(limits);
    reader
        .into_decoder()
        .map_err(|e| ImageError::Unsupported(e.to_string()))
}

fn swaps_axes(o: Orientation) -> bool {
    matches!(
        o,
        Orientation::Rotate90
            | Orientation::Rotate270
            | Orientation::Rotate90FlipH
            | Orientation::Rotate270FlipH
    )
}

/// Decodes to premultiplied RGBA at full size.
pub(crate) fn decode_rgba(data: &[u8]) -> Option<(u32, u32, Vec<u8>)> {
    let p = decode(data, 1)?;
    Some((p.width, p.height, p.data.to_vec()))
}

/// The same, if the picture has at most `most` pixels.
pub(crate) fn decode_within(data: &[u8], most: u64) -> Option<Pixels> {
    let (w, h) = open(data).ok()?.dimensions();
    let fits = check_size(w, h).is_ok() && u64::from(w) * u64::from(h) <= most;
    fits.then(|| decode(data, 1)).flatten()
}

fn decode(data: &[u8], factor: u32) -> Option<Pixels> {
    let mut decoder = open(data).ok()?;
    let orientation = decoder.orientation().unwrap_or(Orientation::NoTransforms);
    // The special paths give up on anything unusual, including damage.
    let reduced = match factor {
        1 => None,
        _ if data.starts_with(&[0xFF, 0xD8]) => reduce_jpeg(data, factor),
        _ if data.starts_with(b"\x89PNG") => reduce_png(data, factor),
        _ => None,
    };
    let pixels = match reduced {
        Some(p) => p,
        None => {
            if decoder.total_bytes() > MAX_DECODE_BYTES {
                return None;
            }
            convert(DynamicImage::from_decoder(decoder).ok()?, factor)
        }
    };
    if orientation == Orientation::NoTransforms {
        return Some(pixels);
    }
    let raw = image::RgbaImage::from_raw(pixels.width, pixels.height, pixels.data.to_vec())?;
    let mut turned = DynamicImage::ImageRgba8(raw);
    turned.apply_orientation(orientation);
    Some(Pixels {
        width: turned.width(),
        height: turned.height(),
        data: turned.into_rgba8().as_raw().as_slice().into(),
    })
}

fn convert(image: DynamicImage, factor: u32) -> Pixels {
    let (width, height) = (image.width(), image.height());
    // Reducing from the decoder's own layout avoids a full-size RGBA copy.
    match image {
        DynamicImage::ImageRgba8(i) if factor == 1 => {
            let mut data = PageVec::from(i.as_raw().as_slice());
            drop(i);
            premultiply(&mut data);
            Pixels {
                width,
                height,
                data,
            }
        }
        DynamicImage::ImageRgba8(i) => reduce(i.as_raw(), 4, width, height, factor),
        DynamicImage::ImageRgb8(i) => reduce(i.as_raw(), 3, width, height, factor),
        DynamicImage::ImageLuma8(i) => reduce(i.as_raw(), 1, width, height, factor),
        other => reduce(other.into_rgba8().as_raw(), 4, width, height, factor),
    }
}

/// Decodes a JPEG at an eighth, a quarter or half of its size by using only
/// the low frequencies of each block.
fn reduce_jpeg(data: &[u8], factor: u32) -> Option<Pixels> {
    let scale = factor.min(8);
    if let Some(p) = progressive::decode(data, scale as usize, MAX_DECODE_BYTES as usize) {
        return Some(reduce(&p.data, p.channels, p.width, p.height, factor / scale));
    }
    use jpeg_decoder::PixelFormat;
    let mut decoder = jpeg_decoder::Decoder::new(data);
    decoder.set_max_decoding_buffer_size(MAX_DECODE_BYTES as usize);
    decoder.read_info().ok()?;
    let info = decoder.info()?;
    let channels = match info.pixel_format {
        PixelFormat::L8 => 1,
        PixelFormat::RGB24 => 3,
        // The usual decoder knows the inverted colours of CMYK files.
        PixelFormat::L16 | PixelFormat::CMYK32 => return None,
    };
    let scale = scale as u16;
    let (w, h) = (info.width.div_ceil(scale), info.height.div_ceil(scale));
    if decoder.scale(w, h).ok()? != (w, h) {
        return None;
    }
    let pixels = decoder.decode().ok()?;
    if pixels.len() != usize::from(w) * usize::from(h) * channels {
        return None;
    }
    let rest = factor / u32::from(scale);
    Some(reduce(&pixels, channels, w.into(), h.into(), rest))
}

/// Decodes a PNG row by row, keeping only the reduced rows.
fn reduce_png(data: &[u8], factor: u32) -> Option<Pixels> {
    use png::{BitDepth, ColorType, Transformations};
    let limits = png::Limits {
        bytes: MAX_DECODE_BYTES as usize,
    };
    let mut decoder = png::Decoder::new_with_limits(Cursor::new(data), limits);
    decoder.set_transformations(Transformations::EXPAND | Transformations::STRIP_16);
    let mut reader = decoder.read_info().ok()?;
    let info = reader.info();
    if info.interlaced || info.is_animated() {
        return None;
    }
    let (width, height) = (info.width, info.height);
    let channels = match reader.output_color_type() {
        (ColorType::Grayscale, BitDepth::Eight) => 1,
        (ColorType::GrayscaleAlpha, BitDepth::Eight) => 2,
        (ColorType::Rgb, BitDepth::Eight) => 3,
        (ColorType::Rgba, BitDepth::Eight) => 4,
        _ => return None,
    };
    let mut reducer = Reducer::new(width, height, channels, factor);
    while let Some(row) = reader.next_row().ok()? {
        reducer.push(row.data());
    }
    Some(reducer.finish())
}

/// Averages `factor` x `factor` blocks into premultiplied RGBA. `channels` is
/// 1 (grey), 2 (grey and alpha), 3 (RGB) or 4 (RGBA).
fn reduce(src: &[u8], channels: usize, width: u32, height: u32, factor: u32) -> Pixels {
    let mut reducer = Reducer::new(width, height, channels, factor);
    for row in src.chunks_exact(width as usize * channels) {
        reducer.push(row);
    }
    reducer.finish()
}

struct Reducer {
    channels: usize,
    factor: usize,
    width: u32,
    height: u32,
    /// Sums per output pixel: colour times alpha, alpha, count.
    sums: Vec<[u32; 5]>,
    /// Rows in `sums`.
    rows: usize,
    line: Vec<u8>,
    data: PageVec<u8>,
}

impl Reducer {
    fn new(width: u32, height: u32, channels: usize, factor: u32) -> Self {
        let (width, height) = (width.div_ceil(factor), height.div_ceil(factor));
        Self {
            channels,
            factor: factor as usize,
            width,
            height,
            sums: vec![[0; 5]; width as usize],
            rows: 0,
            line: Vec::with_capacity(width as usize * 4),
            data: PageVec::with_capacity(width as usize * height as usize * 4),
        }
    }

    fn push(&mut self, row: &[u8]) {
        let blocks = row.chunks(self.channels * self.factor);
        for (s, block) in self.sums.iter_mut().zip(blocks) {
            for px in block.chunks_exact(self.channels) {
                let (r, g, b, a) = match *px {
                    [l] => (l, l, l, 255),
                    [l, a] => (l, l, l, a),
                    [r, g, b] => (r, g, b, 255),
                    [r, g, b, a] => (r, g, b, a),
                    _ => (0, 0, 0, 0),
                };
                let a = u32::from(a);
                s[0] += u32::from(r) * a;
                s[1] += u32::from(g) * a;
                s[2] += u32::from(b) * a;
                s[3] += a;
                s[4] += 1;
            }
        }
        self.rows += 1;
        if self.rows == self.factor {
            self.flush();
        }
    }

    fn flush(&mut self) {
        for s in &mut self.sums {
            let n = s[4].max(1);
            let alpha = (s[3] + n / 2) / n;
            let channel = |c: u32| ((c + n * 255 / 2) / (n * 255)).min(alpha) as u8;
            self.line.extend([channel(s[0]), channel(s[1]), channel(s[2]), alpha as u8]);
            *s = [0; 5];
        }
        self.data.extend_from_slice(&self.line);
        self.line.clear();
        self.rows = 0;
    }

    fn finish(mut self) -> Pixels {
        if self.rows > 0 {
            self.flush();
        }
        let size = self.width as usize * self.height as usize * 4;
        self.data.resize(size, 0);
        Pixels {
            width: self.width,
            height: self.height,
            data: self.data,
        }
    }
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

    #[test]
    fn reduction_never_goes_below_the_wanted_size() {
        assert_eq!(reduction(1000, 1000, 500.0, 500.0), 2);
        assert_eq!(reduction(1000, 1000, 501.0, 501.0), 1);
        assert_eq!(reduction(1000, 100, 100.0, 100.0), 1);
        assert_eq!(reduction(100_000, 100_000, 1.0, 1.0), 16);
        assert_eq!(reduction(10, 10, f32::NAN, f32::NAN), 8);
    }

    #[test]
    fn reduce_averages_premultiplied() {
        // Opaque red and transparent green average to half-transparent red.
        let p = reduce(&[255, 0, 0, 255, 0, 255, 0, 0], 4, 2, 1, 2);
        assert_eq!((p.width, p.height), (1, 1));
        assert_eq!(*p.data, [128, 0, 0, 128]);
        // An odd width keeps its last column.
        let p = reduce(&[10, 20, 30], 1, 3, 1, 2);
        assert_eq!(*p.data, [15, 15, 15, 255, 30, 30, 30, 255]);
    }
}
