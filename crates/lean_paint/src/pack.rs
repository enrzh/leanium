//! How a [`DisplayList`](crate::DisplayList) stores its commands.
//!
//! One byte stream holds all commands in paint order: a byte with the kind
//! and some flags, then only what the command needs. Boxes on a 1/16 pixel
//! grid take 10 bytes instead of 16, and glyphs mostly 3 or 4 instead of 12.
//! Nothing is rounded: whatever does not fit a short form exactly is stored in
//! full. What repeats a lot (fonts, colours, border styles, corner radii)
//! sits in small tables and is referred to by index.
//!
//! A decoded [`Command`] refers to text runs, borders and rounded boxes by
//! their place in the stream, and to everything else by table index.

use crate::display_list::{BorderSide, Command, Decoration, PositionedGlyph, TextRun};
use crate::effects::BlendMode;
use crate::fonts::FontId;
use crate::geometry::{Color, CornerRadii, Point, Rect};
use lean_mem::PageVec;

/// What text runs have in common.
#[derive(Clone, Copy, PartialEq, Debug)]
pub(crate) struct TextStyle {
    pub font: FontId,
    pub size: f32,
    pub color: Color,
    pub stroke: f32,
    pub decoration: Option<Decoration>,
}

/// What borders have in common.
#[derive(Clone, Copy, PartialEq, Debug)]
pub(crate) struct BorderStyle {
    pub radii: CornerRadii,
    pub sides: [BorderSide; 4],
}

impl TextStyle {
    /// What to pass as the size to [`RunHead::reach`], so that lines and
    /// outlines that stick out are inside.
    #[inline]
    pub fn reach(&self) -> f32 {
        if self.stroke == 0.0 && self.decoration.is_none() {
            return self.size;
        }
        self.far()
    }

    #[cold]
    fn far(&self) -> f32 {
        // Corners of outlines reach out by the miter limit of 4 at most.
        let mut far = 2.0 * self.size + 2.0 * self.stroke;
        if let Some(d) = &self.decoration {
            let clean = |v: Option<f32>| v.filter(|v| v.is_finite()).unwrap_or(0.0);
            // A wave has the largest swing.
            let line = clean(d.offset).abs() + 5.0 * clean(d.thickness).abs() + 4.0;
            far = far.max(line);
        }
        far / 2.0
    }

    /// Whether all bits are the same.
    #[inline]
    fn same(&self, other: &Self) -> bool {
        let differ = (self.font.0 ^ other.font.0)
            | (self.size.to_bits() ^ other.size.to_bits())
            | (color_bits(self.color) ^ color_bits(other.color))
            | (self.stroke.to_bits() ^ other.stroke.to_bits())
            | u32::from(self.decoration.is_some() ^ other.decoration.is_some());
        differ == 0 && (self.decoration.is_none() || self.decoration == other.decoration)
    }
}

/// Where in the table the last text style with some hash is. Text styles come
/// with every run, and a page switches between several of them.
#[derive(Clone, Default, Debug)]
pub(crate) struct KnownStyles([u32; 16]);

impl KnownStyles {
    /// [`intern`] for text styles.
    #[inline]
    pub fn intern(&mut self, table: &mut PageVec<TextStyle>, style: &TextStyle) -> u32 {
        let mix = style.font.0
            ^ style.size.to_bits().rotate_left(11)
            ^ color_bits(style.color).rotate_left(5)
            ^ u32::from(style.decoration.is_some());
        let slot = &mut self.0[(mix.wrapping_mul(0x9E37_79B1) >> 28) as usize];
        if table.get(*slot as usize).is_some_and(|s| s.same(style)) {
            return *slot;
        }
        // Styles that take turns can share a slot, and must not be added each
        // time.
        let from = table.len().saturating_sub(RECENT);
        let known = table[from..].iter().rposition(|s| s.same(style));
        *slot = known.map_or(table.len(), |i| from + i) as u32;
        if known.is_none() {
            table.push(*style);
        }
        *slot
    }
}

impl BorderStyle {
    /// Whether all bits are the same.
    #[inline]
    fn same(&self, other: &Self) -> bool {
        let mut differ = 0u32;
        for (a, b) in self.sides.iter().zip(&other.sides) {
            differ |= a.width.to_bits() ^ b.width.to_bits();
            differ |= color_bits(a.color) ^ color_bits(b.color);
            differ |= u32::from(a.style as u8 ^ b.style as u8);
        }
        differ == 0 && self.radii == other.radii
    }
}

/// [`intern`] for border styles.
#[inline]
pub(crate) fn intern_border(table: &mut PageVec<BorderStyle>, style: &BorderStyle) -> u32 {
    let mut recent = table.iter().enumerate().rev().take(RECENT);
    if let Some((i, _)) = recent.find(|(_, s)| s.same(style)) {
        return i as u32;
    }
    table.push(*style);
    (table.len() - 1) as u32
}

/// How far back the search for the same entry goes.
const RECENT: usize = 8;

/// Appends `item` unless it is among the last few, and returns its index.
pub(crate) fn intern<T: Copy + PartialEq>(table: &mut PageVec<T>, item: &T) -> u32 {
    if table.last() == Some(item) {
        return (table.len() - 1) as u32;
    }
    let from = table.len().saturating_sub(RECENT);
    if let Some(i) = table[from..].iter().rposition(|t| t == item) {
        return (from + i) as u32;
    }
    table.push(*item);
    (table.len() - 1) as u32
}

// The kinds, in the low five bits of the first byte.
const FILL: u8 = 0;
const ROUND: u8 = 1;
const BORDER: u8 = 2;
const TEXT: u8 = 3;
const CLIP: u8 = 4;
const ROUND_CLIP: u8 = 5;
const POP_CLIP: u8 = 6;
const OPACITY: u8 = 7;
const POP_LAYER: u8 = 8;
const POP_TRANSFORM: u8 = 9;
const BLEND: u8 = 10;
// These have a table index and nothing else.
const IMAGE: u8 = 11;
const LINEAR: u8 = 12;
const SHADOW: u8 = 13;
const TRANSFORM: u8 = 14;
const INSET: u8 = 15;
const GRADIENT: u8 = 16;
const TILED: u8 = 17;
const MASK: u8 = 18;
const FILTER: u8 = 19;
const BACKDROP: u8 = 20;
const PATH_CLIP: u8 = 21;
const LIST: u8 = 22;
const KIND: u8 = 0x1f;
/// The box is in the short form.
const SHORT: u8 = 0x20;
/// The table index takes four bytes instead of two.
const WIDE: u8 = 0x40;

// Flags of a text run, in its second byte.
/// Advances in 1/2048 pixels.
const FINE: u8 = 1;
/// Advances in 1/128 pixels.
const COARSE: u8 = 2;
/// Glyph ids take one byte.
const NARROW: u8 = 4;
/// Glyphs have a vertical offset.
const RAISED: u8 = 8;
/// The bounds of the offsets are stored.
const BOUNDS: u8 = 16;
/// The number of glyphs takes four bytes instead of one.
const LONG: u8 = 32;

/// Bytes of a run before its glyphs in the usual form.
const HEAD: usize = 17;

const FINE_STEPS: f32 = 2048.0;
const COARSE_STEPS: f32 = 128.0;
/// Steps per pixel in the short form of a box.
const BOX_STEPS: f32 = 16.0;

/// `v` in steps if that is exact and fits.
#[inline]
fn steps(v: f32) -> Option<u16> {
    let s = v * BOX_STEPS;
    let i = s as u16;
    (f32::from(i) == s).then_some(i)
}

/// Reads fields one after the other. Past the end everything is zero; that
/// does not happen, as only this module writes streams.
#[derive(Clone, Copy)]
struct Reader<'a> {
    bytes: &'a [u8],
    at: usize,
}

impl Reader<'_> {
    #[inline]
    fn take<const N: usize>(&mut self) -> [u8; N] {
        let from = self.bytes.get(self.at..).unwrap_or_default();
        self.at += N;
        from.first_chunk::<N>().copied().unwrap_or([0; N])
    }
    #[inline]
    fn u8(&mut self) -> u8 {
        self.take::<1>()[0]
    }
    #[inline]
    fn u16(&mut self) -> u16 {
        u16::from_le_bytes(self.take())
    }
    #[inline]
    fn u32(&mut self) -> u32 {
        u32::from_le_bytes(self.take())
    }
    #[inline]
    fn f32(&mut self) -> f32 {
        f32::from_le_bytes(self.take())
    }
    #[inline]
    fn color(&mut self) -> Color {
        let [r, g, b, a] = self.take();
        Color { r, g, b, a }
    }
    #[inline]
    fn index(&mut self, op: u8) -> u32 {
        match op & WIDE {
            0 => u32::from(self.u16()),
            _ => self.u32(),
        }
    }
    #[inline]
    fn rect(&mut self, op: u8) -> Rect {
        let part = |v: u16| f32::from(v) / BOX_STEPS;
        if op & SHORT == 0 {
            let b: [u8; 16] = self.take();
            let v = |i: usize| f32::from_le_bytes([b[i], b[i + 1], b[i + 2], b[i + 3]]);
            return Rect::new(v(0), v(4), v(8), v(12));
        }
        let b: [u8; 10] = self.take();
        let v = |i: usize| part(u16::from_le_bytes([b[i], b[i + 1]]));
        let y = f32::from_le_bytes([b[2], b[3], b[4], b[5]]);
        Rect::new(v(0), y, v(6), v(8))
    }
}

/// The byte stream.
#[derive(Clone, Default, Debug)]
pub(crate) struct Stream {
    bytes: PageVec<u8>,
    /// Where the first command starts.
    start: u32,
    /// Finished chunks, in order.
    chunks: PageVec<Chunk>,
    open: OpenChunk,
    /// The glyphs of the run that is being added.
    scratch: Scratch,
}

/// Glyphs by field, and packed on the assumption that they are simple.
#[derive(Clone, Default, Debug)]
struct Scratch {
    // As bytes, so that they can be copied to the stream as they are.
    x: Vec<[u8; 4]>,
    y: Vec<[u8; 4]>,
    id: Vec<[u8; 2]>,
    /// `x` packed in the finest steps.
    fine: Vec<[u8; 2]>,
    /// The low bytes of `id`.
    narrow: Vec<u8>,
}

/// What the glyphs of a run have in common.
#[derive(Clone, Copy, Default)]
struct Seen {
    count: usize,
    /// An offset is no multiple of the finest step.
    inexact: bool,
    /// Not zero if an offset is too far from the one before.
    far: u32,
    /// All bits of the ids.
    ids: u16,
    /// Not zero if there are vertical offsets.
    raised: u32,
}

impl Scratch {
    #[inline]
    fn fill(&mut self, glyphs: impl IntoIterator<Item = PositionedGlyph>) -> Seen {
        let glyphs = glyphs.into_iter();
        let (count, most) = glyphs.size_hint();
        if most != Some(count) {
            let glyphs: Vec<_> = glyphs.collect();
            return self.fill_exactly(glyphs.len(), glyphs.into_iter());
        }
        self.fill_exactly(count, glyphs)
    }

    #[inline]
    fn fill_exactly(
        &mut self,
        count: usize,
        glyphs: impl Iterator<Item = PositionedGlyph>,
    ) -> Seen {
        if self.x.len() < count {
            self.grow(count);
        }
        let mut seen = Seen::default();
        let mut before = 0i32;
        let to = self.x.iter_mut().zip(&mut self.y).zip(&mut self.id);
        let to = to.zip(&mut self.fine).zip(&mut self.narrow);
        // In this order no glyph is taken without a place for it.
        for ((((((x, y), id), fine), narrow), g), i) in to.zip(glyphs).zip(1..) {
            (*x, *y, *id) = (g.x.to_le_bytes(), g.y.to_le_bytes(), g.id.to_le_bytes());
            *narrow = g.id as u8;
            let v = g.x * FINE_STEPS;
            let now = v as i32;
            let d = now.wrapping_sub(before) as u32;
            before = now;
            *fine = (d as u16).to_le_bytes();
            seen.inexact |= now as f32 != v;
            seen.far |= d >> 16;
            seen.ids |= g.id;
            // Minus zero is zero, too.
            seen.raised |= g.y.to_bits() << 1;
            seen.count = i;
        }
        seen
    }

    #[cold]
    fn grow(&mut self, count: usize) {
        let count = count.next_multiple_of(64);
        self.x.resize(count, [0; 4]);
        self.y.resize(count, [0; 4]);
        self.id.resize(count, [0; 2]);
        self.fine.resize(count, [0; 2]);
        self.narrow.resize(count, 0);
    }

    fn memory(&self) -> usize {
        self.x.capacity() * 4
            + self.y.capacity() * 4
            + self.id.capacity() * 2
            + self.fine.capacity() * 2
            + self.narrow.capacity()
    }
}

/// Appends the first `n` items of `from`. Few of them are copied with their
/// neighbours, as a copy of a fixed length is faster.
#[inline]
fn append(bytes: &mut PageVec<u8>, from: &[u8], n: usize) {
    const FEW: usize = 32;
    match from.first_chunk::<FEW>() {
        Some(few) if n <= FEW => {
            let end = bytes.len() + n;
            bytes.extend_from_slice(few);
            bytes.truncate(end);
        }
        _ => bytes.extend_from_slice(from.get(..n).unwrap_or(from)),
    }
}

/// Packs offsets as the difference to the one before, in steps. Returns false
/// if that is not exact.
fn pack_offsets(x: &[[u8; 4]], scale: f32, to: &mut [[u8; 2]]) -> bool {
    let mut wrong = 0u32;
    let mut before = 0i32;
    for (x, to) in x.iter().zip(to) {
        let v = f32::from_le_bytes(*x) * scale;
        let now = v as i32;
        let d = now.wrapping_sub(before) as u32;
        wrong |= u32::from(now as f32 != v) | d >> 16;
        before = now;
        *to = (d as u16).to_le_bytes();
    }
    wrong == 0
}

/// Some commands in a row that can be skipped together: they leave clips as
/// they were and change neither transforms nor groups.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Chunk {
    pub start: u32,
    pub end: u32,
    /// How many of them draw something.
    pub draws: u16,
    /// Whether images or nested lists are among them.
    pub images: bool,
    /// Left and top edge, and minus right and bottom edge, of what they can
    /// touch. Without draws it is inside out.
    edges: [f32; 4],
}

impl Chunk {
    /// The area the commands can touch.
    pub fn area(&self) -> Rect {
        let [l, t, r, b] = self.edges;
        Rect::from_edges(l, t, -r, -b)
    }
}

/// The chunk that commands are added to.
#[derive(Clone, Debug)]
struct OpenChunk {
    start: u32,
    count: u16,
    draws: u16,
    images: bool,
    /// Clips that were pushed in it and are open.
    clips: u16,
    /// As in [`Chunk`].
    edges: [f32; 4],
    /// Zero, or no numbers if an edge was none or infinite.
    odd: [f32; 4],
}

impl Default for OpenChunk {
    fn default() -> Self {
        Self::at(0)
    }
}

impl OpenChunk {
    fn at(start: u32) -> Self {
        let far = f32::INFINITY;
        Self {
            start,
            count: 0,
            draws: 0,
            images: false,
            clips: 0,
            edges: [far; 4],
            odd: [0.0; 4],
        }
    }
}

/// A chunk ends as soon as it can after this many commands.
const CHUNK: u16 = 24;
/// If it cannot end for so long, a new one starts.
const LONG_CHUNK: u16 = 96;

/// A text run that is about to be added.
pub(crate) struct NewRun {
    pub style: u32,
    pub origin: Point,
    pub width: f32,
}

impl Stream {
    pub fn is_empty(&self) -> bool {
        self.start as usize >= self.bytes.len()
    }

    pub fn memory(&self) -> usize {
        self.bytes.bytes() + self.chunks.bytes() + self.scratch.memory()
    }

    pub fn shrink_to_fit(&mut self) {
        self.bytes.shrink_to_fit();
        self.chunks.shrink_to_fit();
        self.scratch = Scratch::default();
    }

    /// Call it after adding a drawing command that touches `r`.
    #[inline]
    pub fn drew(&mut self, r: &Rect, image: bool) {
        let o = &mut self.open;
        o.count += 1;
        // Empty ones are not painted. The negation is there for NaN.
        if !(r.width <= 0.0 || r.height <= 0.0) {
            let new = [r.x, r.y, -(r.x + r.width), -(r.y + r.height)];
            for ((e, odd), new) in o.edges.iter_mut().zip(&mut o.odd).zip(new) {
                *e = least(*e, new);
                *odd += new * 0.0;
            }
            o.draws += 1;
        }
        o.images |= image;
        if o.count >= CHUNK {
            self.full();
        }
    }

    #[cold]
    fn full(&mut self) {
        if self.open.clips == 0 {
            self.close(self.bytes.len() as u32);
        } else if self.open.count >= LONG_CHUNK {
            self.open = OpenChunk::at(self.bytes.len() as u32);
        }
    }

    /// Ends the open chunk before `end`.
    fn close(&mut self, end: u32) {
        let o = std::mem::replace(&mut self.open, OpenChunk::at(end));
        // Reading a few commands is as fast as looking at a chunk.
        if o.clips == 0 && o.count >= 6 && !o.odd.iter().sum::<f32>().is_nan() {
            self.chunks.push(Chunk {
                start: o.start,
                end,
                draws: o.draws,
                images: o.images,
                edges: o.edges,
            });
        }
    }

    /// Call it after adding a clip that started at `place`.
    fn clipped(&mut self, place: u32) {
        if self.open.clips == 0 && self.open.count >= CHUNK / 2 {
            self.close(place);
        }
        self.open.clips += 1;
        self.open.count += 1;
        if self.open.count >= CHUNK {
            self.full();
        }
    }

    /// Call it after adding a command at `place` that no chunk may have.
    fn apart(&mut self, place: u32) {
        self.close(place);
        self.open.start = self.bytes.len() as u32;
    }

    pub fn len(&self) -> u32 {
        self.bytes.len() as u32
    }

    /// Writes the lowest `n` bytes of a number. That is much faster than an
    /// array put together from bytes, which the processor has to wait for.
    #[inline]
    fn put(&mut self, number: u128, n: usize) {
        let end = self.bytes.len() + n;
        self.bytes.extend_from_slice(&number.to_le_bytes());
        self.bytes.truncate(end);
    }

    /// Writes the kind, a box, and then the lowest `more` (up to 5) bytes of
    /// `tail`.
    #[inline]
    fn boxed(&mut self, op: u8, r: &Rect, tail: u32, more: usize) {
        if let (Some(x), Some(w), Some(h)) = (steps(r.x), steps(r.width), steps(r.height)) {
            let number = u128::from(op | SHORT)
                | u128::from(x) << 8
                | u128::from(r.y.to_bits()) << 24
                | u128::from(w) << 56
                | u128::from(h) << 72
                | u128::from(tail) << 88;
            return self.put(number, 11 + more);
        }
        self.bytes.push(op);
        let numbers = [r.x, r.y, r.width, r.height].map(f32::to_le_bytes);
        self.bytes.extend_from_slice(numbers.as_flattened());
        self.put(tail.into(), more);
    }

    pub fn fill(&mut self, rect: &Rect, c: Color) {
        self.boxed(FILL, rect, color_bits(c), 4);
        self.drew(rect, false);
    }

    pub fn round(&mut self, rect: &Rect, radii: u32, c: Color) {
        self.boxed(ROUND | wide(radii), rect, radii, index_size(radii));
        self.put(color_bits(c).into(), 4);
        self.drew(rect, false);
    }

    pub fn border(&mut self, rect: &Rect, style: u32) {
        self.boxed(BORDER | wide(style), rect, style, index_size(style));
        self.drew(rect, false);
    }

    pub fn clip(&mut self, rect: &Rect) {
        let place = self.len();
        self.boxed(CLIP, rect, 0, 0);
        self.clipped(place);
    }

    pub fn round_clip(&mut self, rect: &Rect, radii: u32) {
        let place = self.len();
        self.boxed(ROUND_CLIP | wide(radii), rect, radii, index_size(radii));
        self.clipped(place);
    }

    pub fn pop_clip(&mut self) {
        let place = self.len();
        self.bytes.push(POP_CLIP);
        match self.open.clips.checked_sub(1) {
            None => self.apart(place),
            Some(clips) => {
                self.open.clips = clips;
                self.open.count += 1;
                if self.open.count >= CHUNK {
                    self.full();
                }
            }
        }
    }

    /// Adds a command that has at most a number. Drawing commands need a call
    /// of [`drew`](Self::drew) after it.
    pub fn plain(&mut self, command: Command) {
        let place = self.len();
        let (op, index) = match command {
            Command::PopLayer | Command::PopTransform => {
                self.bytes.push(match command {
                    Command::PopLayer => POP_LAYER,
                    _ => POP_TRANSFORM,
                });
                return self.apart(place);
            }
            Command::PopClip => return self.pop_clip(),
            Command::PushClipPath(i) => {
                let [a, b, c, d] = i.to_le_bytes();
                self.bytes.extend_from_slice(&[PATH_CLIP, a, b, c, d]);
                return self.clipped(place);
            }
            Command::PushOpacity(o) => (OPACITY, o.to_bits()),
            Command::PushBlend(mode) => (BLEND, blend_number(mode)),
            Command::Image(i) => (IMAGE, i),
            Command::LinearGradient(i) => (LINEAR, i),
            Command::BoxShadow(i) => (SHADOW, i),
            Command::PushTransform(i) => (TRANSFORM, i),
            Command::InsetShadow(i) => (INSET, i),
            Command::Gradient(i) => (GRADIENT, i),
            Command::TiledImage(i) => (TILED, i),
            Command::PushMask(i) => (MASK, i),
            Command::PushFilter(i) => (FILTER, i),
            Command::Backdrop(i) => (BACKDROP, i),
            Command::List(i) => (LIST, i),
            // Those with a function of their own.
            Command::FillRect(..)
            | Command::FillRoundedRect(..)
            | Command::Border(_)
            | Command::TextRun(_)
            | Command::PushClipRect(_)
            | Command::PushClipRoundedRect(_) => return,
        };
        let [a, b, c, d] = index.to_le_bytes();
        self.bytes.extend_from_slice(&[op, a, b, c, d]);
        let state = matches!(op, OPACITY | BLEND | TRANSFORM | MASK | FILTER | BACKDROP);
        if state {
            self.apart(place);
        }
    }

    /// Makes the image drawn at `place` a nested list. Both draw to the same
    /// area and are as long, so the chunks stay right.
    pub fn image_to_list(&mut self, place: u32, list: u32) {
        let place = place as usize;
        if let Some([op, index @ ..]) = self.bytes.get_mut(place..place + 5) {
            debug_assert!(*op & KIND == IMAGE);
            *op = LIST;
            index.copy_from_slice(&list.to_le_bytes());
        }
    }

    /// Adds a run in the given font size, or a larger one if more than the
    /// glyphs is drawn.
    // By itself the loop over the glyphs has all registers.
    #[inline(never)]
    pub fn text(
        &mut self,
        run: &NewRun,
        size: f32,
        glyphs: impl IntoIterator<Item = PositionedGlyph>,
    ) {
        let seen = self.scratch.fill(glyphs);
        let narrow = if seen.ids < 256 { NARROW } else { 0 };
        let (n, glyphs) = (seen.count, &self.scratch);
        // The offsets never fall if they are exact, so the last one is the
        // largest.
        let (first, last) = match (seen.inexact, n) {
            (true, _) => extent(glyphs.x.get(..n).unwrap_or_default()),
            (_, 0) => (0.0, 0.0),
            _ => (
                0.0,
                f32::from_le_bytes(glyphs.x.get(n - 1).copied().unwrap_or_default()),
            ),
        };
        // The width covers the glyphs in most runs, and then it will do as
        // their bounds.
        let simple = (seen.far == 0 || seen.inexact)
            && seen.raised == 0
            && 0.0 <= first
            && last <= run.width;
        if !simple || n > 0xff || run.style > 0xffff {
            let head = self.put_text(run, seen);
            return self.drew(&head.reach(size), false);
        }
        let bits = |v: f32| u128::from(v.to_bits());
        let head = u128::from(TEXT)
            | u128::from(narrow | if seen.inexact { 0 } else { FINE }) << 8
            | u128::from(run.style) << 16
            | (n as u128) << 32
            | bits(run.origin.x) << 40
            | bits(run.origin.y) << 72;
        self.bytes.reserve(HEAD + n * 6 + 32);
        self.bytes.extend_from_slice(&head.to_le_bytes());
        self.bytes.truncate(self.bytes.len() - 3);
        self.bytes.extend_from_slice(&run.width.to_le_bytes());
        if seen.inexact {
            append(&mut self.bytes, glyphs.x.as_flattened(), n * 4);
        } else {
            append(&mut self.bytes, glyphs.fine.as_flattened(), n * 2);
        }
        if narrow != 0 {
            append(&mut self.bytes, &glyphs.narrow, n);
        } else {
            append(&mut self.bytes, glyphs.id.as_flattened(), n * 2);
        }
        let head = RunHead {
            style: run.style,
            origin: run.origin,
            width: run.width,
            min: Point::default(),
            max: Point::new(run.width, 0.0),
        };
        self.drew(&head.reach(size), false);
    }

    /// Writes a run in the general form.
    fn put_text(&mut self, run: &NewRun, seen: Seen) -> RunHead {
        let n = seen.count;
        let glyphs = &mut self.scratch;
        let (xs, ys) = (&glyphs.x[..n], &glyphs.y[..n]);
        let (codes, fine) = (&glyphs.id[..n], &mut glyphs.fine[..n]);
        let raised = seen.raised != 0;
        let (mut min, mut max) = (Point::default(), Point::default());
        (min.x, max.x) = extent(xs);
        if raised {
            (min.y, max.y) = extent(ys);
        }
        let mut flags = if seen.inexact {
            // Then it is none of the coarser ones either.
            0
        } else if seen.far == 0 {
            FINE
        } else if pack_offsets(xs, COARSE_STEPS, fine) {
            COARSE
        } else {
            0
        };
        if seen.ids < 256 {
            flags |= NARROW;
        }
        if raised {
            flags |= RAISED;
        }
        let simple = min == Point::default() && max.y == 0.0 && max.x <= run.width;
        if !simple {
            flags |= BOUNDS;
        } else {
            max.x = run.width;
        }
        let count = n as u32;
        if count > 0xff {
            flags |= LONG;
        }
        let op = TEXT | wide(run.style);
        let [x, y, w] = [run.origin.x, run.origin.y, run.width].map(f32::to_le_bytes);
        self.bytes.extend_from_slice(&[op, flags]);
        let style = run.style.to_le_bytes();
        self.bytes
            .extend_from_slice(&style[..index_size(run.style)]);
        match u8::try_from(count) {
            Ok(n) => self.bytes.push(n),
            Err(_) => self.bytes.extend_from_slice(&count.to_le_bytes()),
        }
        self.bytes.extend_from_slice([x, y, w].as_flattened());
        if !simple {
            let bounds = [min.x, min.y, max.x, max.y].map(f32::to_le_bytes);
            self.bytes.extend_from_slice(bounds.as_flattened());
        }
        let head = RunHead {
            style: run.style,
            origin: run.origin,
            width: run.width,
            min,
            max,
        };
        // All offsets, then all ids, then the vertical offsets if there are any.
        self.bytes.reserve(n * glyph_size(flags));
        if flags & (FINE | COARSE) != 0 {
            self.bytes.extend_from_slice(fine.as_flattened());
        } else {
            self.bytes.extend_from_slice(xs.as_flattened());
        }
        if flags & NARROW != 0 {
            self.bytes.extend_from_slice(&glyphs.narrow[..n]);
        } else {
            self.bytes.extend_from_slice(codes.as_flattened());
        }
        if raised {
            self.bytes.extend_from_slice(ys.as_flattened());
        }
        head
    }

    /// The chunks from the first one that starts at `place` or later on.
    pub fn chunks_from(&self, place: u32) -> &[Chunk] {
        let first = match self.start.max(place) {
            0 => 0,
            place => self.chunks.partition_point(|c| c.start < place),
        };
        self.chunks.get(first..).unwrap_or_default()
    }

    /// All commands with their places.
    pub fn commands(&self) -> Commands<'_> {
        self.commands_at(self.start)
    }

    /// The commands from a place on that [`Commands::place`] returned.
    pub fn commands_at(&self, place: u32) -> Commands<'_> {
        Commands {
            reader: Reader {
                bytes: &self.bytes,
                at: place as usize,
            },
        }
    }

    /// Drops the first `count` commands.
    pub fn skip(&mut self, count: usize) {
        let mut all = self.commands();
        for _ in 0..count {
            if all.next().is_none() {
                break;
            }
        }
        self.start = all.place();
    }

    /// Reads the box of the command at `place` and what follows it.
    #[inline]
    fn boxed_at(&self, place: u32) -> (Rect, Reader<'_>, u8) {
        let mut r = Reader {
            bytes: &self.bytes,
            at: place as usize,
        };
        let op = r.u8();
        let rect = r.rect(op);
        (rect, r, op)
    }

    /// The box at `place`.
    #[inline]
    pub fn rect(&self, place: u32) -> Rect {
        self.boxed_at(place).0
    }

    /// The box at `place` and the index of its border style or radii.
    #[inline]
    pub fn rect_and_index(&self, place: u32) -> (Rect, usize) {
        let (rect, mut r, op) = self.boxed_at(place);
        (rect, r.index(op) as usize)
    }

    /// The text run at `place` without its style, and its glyphs.
    #[inline]
    pub fn run(&self, place: u32) -> (RunHead, Glyphs<'_>) {
        let mut r = Reader {
            bytes: &self.bytes,
            at: place as usize,
        };
        let op = r.u8();
        run_head(&mut r, op)
    }

    /// The encoded glyphs of the run at `place`. Two runs with the same head
    /// have the same glyphs if these bytes are the same.
    pub fn glyph_bytes(&self, place: u32) -> (u8, &[u8]) {
        let (_, g) = self.run(place);
        (
            g.flags,
            self.bytes.get(g.start..g.end()).unwrap_or_default(),
        )
    }
}

/// The smallest and the largest number, and zero. Undefined ones do not count.
fn extent(numbers: &[[u8; 4]]) -> (f32, f32) {
    // Four at a time; the maximum is minus the minimum of the negatives.
    let (mut min, mut max) = ([0.0f32; 4], [0.0f32; 4]);
    let (blocks, rest) = numbers.as_chunks::<4>();
    let mut tail = [[0; 4]; 4];
    for (to, from) in tail.iter_mut().zip(rest) {
        *to = *from;
    }
    for block in blocks.iter().chain([&tail]) {
        for ((min, max), v) in min.iter_mut().zip(&mut max).zip(block) {
            let v = f32::from_le_bytes(*v);
            (*min, *max) = (least(*min, v), least(*max, -v));
        }
    }
    let all = |v: [f32; 4]| v.into_iter().fold(0.0, least);
    // Zero has no sign here.
    (all(min) + 0.0, 0.0 - all(max))
}

/// `a.min(b)`, but faster, and `a` if `b` is no number.
#[inline]
fn least(a: f32, b: f32) -> f32 {
    if b < a {
        b
    } else {
        a
    }
}

/// Bytes of a table index.
#[inline]
fn index_size(index: u32) -> usize {
    if index > 0xffff {
        4
    } else {
        2
    }
}

#[inline]
fn color_bits(c: Color) -> u32 {
    u32::from_le_bytes([c.r, c.g, c.b, c.a])
}

#[inline]
fn wide(index: u32) -> u8 {
    if index > 0xffff {
        WIDE
    } else {
        0
    }
}

#[inline]
fn offset_size(flags: u8) -> usize {
    if flags & (FINE | COARSE) != 0 {
        2
    } else {
        4
    }
}

#[inline]
fn id_size(flags: u8) -> usize {
    if flags & NARROW != 0 {
        1
    } else {
        2
    }
}

#[inline]
fn glyph_size(flags: u8) -> usize {
    let up = if flags & RAISED != 0 { 4 } else { 0 };
    offset_size(flags) + id_size(flags) + up
}

/// The part of a text run before its glyphs.
#[derive(Clone, Copy)]
pub(crate) struct RunHead {
    pub style: u32,
    pub origin: Point,
    pub width: f32,
    pub min: Point,
    pub max: Point,
}

impl RunHead {
    /// The area a run can touch in this font size.
    #[inline]
    pub fn reach(&self, size: f32) -> Rect {
        // Glyph ink rarely leaves two ems around its origin.
        let pad = size * 2.0;
        Rect::from_edges(
            self.origin.x + self.min.x - pad,
            self.origin.y + self.min.y - pad,
            self.origin.x + self.max.x.max(self.width) + pad,
            self.origin.y + self.max.y + pad,
        )
    }
}

#[inline]
fn run_head<'a>(r: &mut Reader<'a>, op: u8) -> (RunHead, Glyphs<'a>) {
    let flags = r.u8();
    let style = r.index(op);
    let count = match flags & LONG {
        0 => u32::from(r.u8()),
        _ => r.u32(),
    };
    let origin = Point::new(r.f32(), r.f32());
    let width = r.f32();
    let (mut min, mut max) = (Point::default(), Point::new(width, 0.0));
    if flags & BOUNDS != 0 {
        min = Point::new(r.f32(), r.f32());
        max = Point::new(r.f32(), r.f32());
    }
    let head = RunHead {
        style,
        origin,
        width,
        min,
        max,
    };
    let glyphs = Glyphs {
        bytes: r.bytes,
        start: r.at,
        count: count as usize,
        next: 0,
        flags,
        pen: 0,
    };
    (head, glyphs)
}

/// The glyphs of a run.
#[derive(Clone)]
pub(crate) struct Glyphs<'a> {
    bytes: &'a [u8],
    start: usize,
    count: usize,
    next: usize,
    flags: u8,
    pen: u32,
}

impl Glyphs<'_> {
    fn end(&self) -> usize {
        self.start + self.count * glyph_size(self.flags)
    }

    #[inline]
    fn read<const N: usize>(&self, table: usize) -> [u8; N] {
        let from = self.bytes.get(table + self.next * N..).unwrap_or_default();
        from.first_chunk().copied().unwrap_or([0; N])
    }
}

impl Iterator for Glyphs<'_> {
    type Item = PositionedGlyph;

    #[inline]
    fn next(&mut self) -> Option<PositionedGlyph> {
        if self.next >= self.count {
            return None;
        }
        let flags = self.flags;
        let x = if flags & (FINE | COARSE) != 0 {
            self.pen = self
                .pen
                .wrapping_add(u16::from_le_bytes(self.read(self.start)).into());
            let steps = match flags & FINE {
                0 => COARSE_STEPS,
                _ => FINE_STEPS,
            };
            self.pen as f32 / steps
        } else {
            f32::from_le_bytes(self.read(self.start))
        };
        let ids = self.start + self.count * offset_size(flags);
        let id = match flags & NARROW {
            0 => u16::from_le_bytes(self.read(ids)),
            _ => u16::from(self.read::<1>(ids)[0]),
        };
        let y = match flags & RAISED {
            0 => 0.0,
            _ => f32::from_le_bytes(self.read(ids + self.count * id_size(flags))),
        };
        self.next += 1;
        Some(PositionedGlyph { x, y, id })
    }

    fn size_hint(&self) -> (usize, Option<usize>) {
        let left = self.count - self.next;
        (left, Some(left))
    }
}

/// Decodes one command after the other.
#[derive(Clone)]
pub(crate) struct Commands<'a> {
    reader: Reader<'a>,
}

impl Commands<'_> {
    /// Where the next command starts.
    #[inline]
    pub fn place(&self) -> u32 {
        self.reader.at as u32
    }
}

impl Iterator for Commands<'_> {
    type Item = Command;

    #[inline]
    fn next(&mut self) -> Option<Command> {
        let r = &mut self.reader;
        if r.at >= r.bytes.len() {
            return None;
        }
        let place = r.at as u32;
        let op = r.u8();
        let index = 2 + (usize::from(op & WIDE) >> 5);
        let rect = if op & SHORT != 0 { 10 } else { 16 };
        Some(match op & KIND {
            TEXT => {
                let (_, g) = run_head(r, op);
                r.at = g.end();
                Command::TextRun(place)
            }
            FILL => {
                let rect = r.rect(op);
                Command::FillRect(rect, r.color())
            }
            ROUND => {
                r.at += rect + index;
                Command::FillRoundedRect(place, r.color())
            }
            BORDER => {
                r.at += rect + index;
                Command::Border(place)
            }
            CLIP => Command::PushClipRect(r.rect(op)),
            ROUND_CLIP => {
                r.at += rect + index;
                Command::PushClipRoundedRect(place)
            }
            POP_CLIP => Command::PopClip,
            POP_LAYER => Command::PopLayer,
            POP_TRANSFORM => Command::PopTransform,
            OPACITY => Command::PushOpacity(r.f32()),
            BLEND => Command::PushBlend(blend_mode(r.u32())),
            IMAGE => Command::Image(r.u32()),
            LINEAR => Command::LinearGradient(r.u32()),
            SHADOW => Command::BoxShadow(r.u32()),
            TRANSFORM => Command::PushTransform(r.u32()),
            INSET => Command::InsetShadow(r.u32()),
            GRADIENT => Command::Gradient(r.u32()),
            TILED => Command::TiledImage(r.u32()),
            MASK => Command::PushMask(r.u32()),
            FILTER => Command::PushFilter(r.u32()),
            PATH_CLIP => Command::PushClipPath(r.u32()),
            LIST => Command::List(r.u32()),
            _ => Command::Backdrop(r.u32()),
        })
    }
}

const BLEND_MODES: [BlendMode; 18] = [
    BlendMode::Normal,
    BlendMode::Multiply,
    BlendMode::Screen,
    BlendMode::Overlay,
    BlendMode::Darken,
    BlendMode::Lighten,
    BlendMode::ColorDodge,
    BlendMode::ColorBurn,
    BlendMode::HardLight,
    BlendMode::SoftLight,
    BlendMode::Difference,
    BlendMode::Exclusion,
    BlendMode::Hue,
    BlendMode::Saturation,
    BlendMode::Color,
    BlendMode::Luminosity,
    BlendMode::PlusDarker,
    BlendMode::PlusLighter,
];

fn blend_number(mode: BlendMode) -> u32 {
    let i = BLEND_MODES.iter().position(|m| *m == mode);
    i.unwrap_or(0) as u32
}

fn blend_mode(number: u32) -> BlendMode {
    let mode = BLEND_MODES.get(number as usize);
    mode.copied().unwrap_or_default()
}

impl TextRun {
    /// Puts a run together. `glyph_start` is where `place` was.
    #[inline]
    pub(crate) fn join(h: &RunHead, style: &TextStyle, place: u32, glyph_len: u32) -> Self {
        Self {
            font: style.font,
            size: style.size,
            color: style.color,
            origin: h.origin,
            width: h.width,
            glyph_start: place,
            glyph_len,
            min: h.min,
            max: h.max,
            decoration: h.style,
            stroke: style.stroke,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn round_trip(glyphs: &[PositionedGlyph], width: f32) -> usize {
        let mut s = Stream::default();
        s.plain(Command::PopClip);
        let run = NewRun {
            style: 3,
            origin: Point::new(1.5, -7.25),
            width,
        };
        s.text(&run, 10.0, glyphs.iter().copied());
        s.plain(Command::PopLayer);
        let all: Vec<_> = s.commands().collect();
        assert_eq!(
            all,
            [Command::PopClip, Command::TextRun(1), Command::PopLayer]
        );
        let (head, back) = s.run(1);
        assert_eq!(
            (head.style, head.origin, head.width),
            (3, run.origin, width)
        );
        assert_eq!(back.collect::<Vec<_>>(), glyphs);
        let far = glyphs.iter().map(|g| g.x).fold(width.max(0.0), f32::max);
        assert_eq!(head.max.x.max(head.width), far.max(width));
        s.glyph_bytes(1).1.len()
    }

    #[test]
    fn glyphs_come_back_exactly() {
        let glyph = |x: f32, y: f32, id: u16| PositionedGlyph { x, y, id };
        let line = |step: f32, id: u16| -> Vec<_> {
            (0..300).map(|i| glyph(i as f32 * step, 0.0, id)).collect()
        };
        assert_eq!(round_trip(&line(7.0 + 5.0 / 2048.0, 70), 3000.0), 300 * 3);
        assert_eq!(round_trip(&line(7.5, 1070), 3000.0), 300 * 4);
        for n in 0..70 {
            assert_eq!(round_trip(&line(7.5, 70)[..n], 3000.0), n * 3);
            assert_eq!(round_trip(&line(7.5, 1070)[..n], 3000.0), n * 4);
        }
        // Too far apart for the finest steps.
        assert_eq!(round_trip(&line(40.5, 70), 9.0), 300 * 3);
        // No multiple of anything.
        assert_eq!(round_trip(&line(0.1, 70), 9.0), 300 * 5);
        assert_eq!(round_trip(&line(-3.0, 700), 9.0), 300 * 6);
        let raised = [glyph(1.0, 2.0, 3), glyph(0.5, -1.0, 400)];
        assert_eq!(round_trip(&raised, 0.0), 2 * 10);
        assert_eq!(round_trip(&[], 12.0), 0);
        assert_eq!(round_trip(&[glyph(1e9, 0.0, 3)], 12.0), 5);
    }

    #[test]
    fn chunks_leave_the_state_alone() {
        let mut s = Stream::default();
        let mut rng = 7u32;
        let mut depth = 0;
        for i in 0..5000u32 {
            rng = rng.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            let r = Rect::new(
                (rng >> 9 & 511) as f32,
                i as f32,
                3.0,
                (rng >> 20 & 7) as f32,
            );
            match rng >> 26 {
                0..4 => {
                    s.clip(&r);
                    depth += 1;
                }
                4..8 if depth > 0 => {
                    s.pop_clip();
                    depth -= 1;
                }
                8 => s.plain(Command::PushTransform(0)),
                9 => s.plain(Command::PopTransform),
                10 => {
                    s.plain(Command::Image(0));
                    s.drew(&r, true);
                }
                _ => s.fill(&r, Color::BLACK),
            }
        }
        let chunks = s.chunks_from(0);
        assert!(chunks.len() > 50, "{}", chunks.len());
        let mut last = 0;
        for c in chunks {
            assert!(c.start >= last);
            last = c.end;
            let mut all = s.commands_at(c.start);
            let (mut clips, mut draws, mut images) = (0, 0, 0);
            while all.place() < c.end {
                match all.next().unwrap() {
                    Command::PushClipRect(_) => clips += 1,
                    Command::PopClip => clips -= 1,
                    Command::FillRect(r, _) if r.height > 0.0 => {
                        draws += 1;
                        let a = c.area();
                        assert!(a.x <= r.x && a.y <= r.y);
                        assert!(a.right() >= r.right() && a.bottom() >= r.bottom());
                    }
                    Command::FillRect(..) => {}
                    Command::Image(_) => images += 1,
                    other => panic!("{other:?}"),
                }
                assert!(clips >= 0);
            }
            assert_eq!((all.place(), clips), (c.end, 0));
            assert!(draws <= c.draws && c.draws <= draws + images);
            assert_eq!(c.images, images > 0);
        }
    }

    #[test]
    fn boxes_and_indexes_come_back_exactly() {
        let boxes = [
            Rect::new(1.0, 1e6 + 0.5, 4095.9375, 0.0625),
            Rect::new(-1.0, 2.0, 3.0, 4.0),
            Rect::new(0.1, 2.0, 3.0, 4.0),
            Rect::new(1.0, 2.0, 5000.0, 4.0),
            Rect::new(1.0, f32::INFINITY, 1.0, f32::NAN),
        ];
        let red = Color::rgb(255, 1, 2);
        for r in boxes {
            for i in [0u32, 7, 65_535, 65_536, 1 << 20] {
                let mut s = Stream::default();
                s.fill(&r, red);
                s.clip(&r);
                s.round(&r, i, red);
                let round_clip = s.bytes.len() as u32;
                s.round_clip(&r, i);
                let border = s.bytes.len() as u32;
                s.border(&r, i);
                s.plain(Command::PushBlend(BlendMode::PlusLighter));
                let all: Vec<_> = s.commands().collect();
                assert_eq!(all.len(), 6);
                let same = |a: Rect| format!("{a:?}") == format!("{r:?}");
                assert!(matches!(all[0], Command::FillRect(a, c) if same(a) && c == red));
                assert!(matches!(all[1], Command::PushClipRect(a) if same(a)));
                let Command::FillRoundedRect(p, c) = all[2] else {
                    panic!("{:?}", all[2]);
                };
                assert_eq!(c, red);
                for p in [p, round_clip, border] {
                    let (a, n) = s.rect_and_index(p);
                    assert!(same(a) && n == i as usize);
                }
                assert_eq!(all[3], Command::PushClipRoundedRect(round_clip));
                assert_eq!(all[4], Command::Border(border));
                assert_eq!(all[5], Command::PushBlend(BlendMode::PlusLighter));
                s.skip(5);
                assert_eq!(s.commands().count(), 1);
            }
        }
    }
}
