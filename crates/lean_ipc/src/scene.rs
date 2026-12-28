//! What a page looks like, for the window, and its painted parts.
//!
//! The page keeps its display lists and paints; the window knows where parts
//! are, and gets their pictures. A page thus has three kinds of parts, as in
//! `lean_window::scene`: tiles in rows, layers that do not scroll, and parts
//! that move. Parts have a `look`: a number that the page gives, the same for
//! what looks the same.
//!
//! ```text
//! page                                  browser
//!   Change  --------------------------->  View::apply
//!           <--------------------------- Paint, about a number in a `Table`
//!   Head, Piece, Piece ... or Nothing -->  Painting
//! ```
//!
//! The browser says how large each picture is that it asks for, and takes no
//! other. So a page cannot make it use more memory than it has decided to, and
//! what arrives has the right size by construction. The pixels say nothing about
//! anything but themselves; [`Painting`] does not unpack them, and whoever does
//! must expect rubbish.

use std::collections::BTreeMap;

use crate::frame::{Message, Rule};
use crate::wire::{Fault, Reader, Wire, Writer};

/// Side of a tile, as `lean_window::tiles::TILE`.
pub const TILE: u32 = 256;
/// Longest piece of a picture.
pub const MAX_PIECE: usize = 64 << 10;
/// Most bytes of one picture before it is packed: 16 MB, as in
/// `lean_window::moving`, and some for whole pixels at the edges.
pub const MAX_PICTURE: usize = 20 << 20;

/// Largest side of a page, and how far away a part can be. Sums of two still fit
/// into an `i32`.
const MAX_SIDE: u32 = 1 << 29;
/// Longest [`Change`].
const MAX_CHANGE: usize = 2 << 20;
/// Rows that one change can bring, or take away.
const MAX_ROWS: usize = 1 << 14;
/// Columns of a page 262,144 pixels wide.
const MAX_COLUMNS: usize = 1024;
/// Tiles that a view knows of at once: 256 MB of pixels each thousand, so far
/// more than anybody shows. See [`Row::cost`].
const MAX_TILES: usize = 1 << 18;
/// What a row counts on top of its tiles, as it takes memory without any, too.
const ROW: usize = 8;
const MAX_LAYERS: usize = 1024;
const MAX_MOVING: usize = 4096;

const CHANGE: u16 = 64;
const HEAD: u16 = 65;
const PIECE: u16 = 66;
const NOTHING: u16 = 67;
const SAME: u16 = 68;
const PAINT: u16 = 64;

fn check(right: bool, what: &'static str) -> Result<(), Fault> {
    if right { Ok(()) } else { Err(Fault::Value(what)) }
}

/// A rectangle in device pixels.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct PxRect {
    /// Left edge.
    pub x: i32,
    /// Top edge.
    pub y: i32,
    /// Width.
    pub width: u32,
    /// Height.
    pub height: u32,
}

impl Wire for PxRect {
    fn write(&self, to: &mut Writer) {
        to.i32(self.x);
        to.i32(self.y);
        to.u32(self.width);
        to.u32(self.height);
    }

    fn read(from: &mut Reader<'_>) -> Result<Self, Fault> {
        let r = PxRect { x: from.i32()?, y: from.i32()?, width: from.u32()?, height: from.u32()? };
        let near = r.x.unsigned_abs() <= MAX_SIDE && r.y.unsigned_abs() <= MAX_SIDE;
        check(near && r.width <= MAX_SIDE && r.height <= MAX_SIDE, "rectangle")?;
        Ok(r)
    }
}

/// The size of everything, as `lean_window::scene::Geometry`.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Geometry {
    /// Size of the page in device pixels.
    pub content: (u32, u32),
    /// Device pixels per CSS pixel.
    pub scale: f32,
    /// How far the recorded area starts to the left of the page.
    pub shift: i32,
}

impl Geometry {
    /// Size of a tile; 0 outside of the page.
    pub fn tile(&self, column: u32, row: u32) -> (u32, u32) {
        let side = |all: u32, i: u32| all.saturating_sub(i.saturating_mul(TILE)).min(TILE);
        (side(self.content.0, column), side(self.content.1, row))
    }
}

impl Wire for Geometry {
    fn write(&self, to: &mut Writer) {
        to.u32(self.content.0);
        to.u32(self.content.1);
        to.f32(self.scale);
        to.i32(self.shift);
    }

    fn read(from: &mut Reader<'_>) -> Result<Self, Fault> {
        let g = Geometry { content: (from.u32()?, from.u32()?), scale: from.f32()?, shift: from.i32()? };
        let sides = g.content.0 <= TILE * MAX_COLUMNS as u32 && g.content.1 <= MAX_SIDE;
        check(sides && (0.01..=100.0).contains(&g.scale) && g.shift.unsigned_abs() <= MAX_SIDE, "geometry")?;
        Ok(g)
    }
}

/// A row of tiles.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Row {
    /// Its number, from the top.
    pub row: u32,
    /// The look of each tile.
    pub looks: Vec<u64>,
    /// What to show until those are painted, as many or none.
    pub before: Vec<u64>,
    /// Recorded from the current layout.
    pub fresh: bool,
}

impl Row {
    /// What it counts of [`MAX_TILES`].
    fn cost(&self) -> usize {
        self.looks.len() + ROW
    }
}

impl Wire for Row {
    fn write(&self, to: &mut Writer) {
        to.u32(self.row);
        to.list(&self.looks, |to, l| to.u64(*l));
        to.list(&self.before, |to, l| to.u64(*l));
        to.bool(self.fresh);
    }

    fn read(from: &mut Reader<'_>) -> Result<Self, Fault> {
        let row = from.u32()?;
        let looks = from.list(MAX_COLUMNS, "columns", Reader::u64)?;
        let before = from.list(MAX_COLUMNS, "columns", Reader::u64)?;
        check(before.is_empty() || before.len() == looks.len(), "columns")?;
        Ok(Row { row, looks, before, fresh: from.bool()? })
    }
}

/// A part that does not scroll.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Layer {
    /// Where it is in the window.
    pub rect: PxRect,
    /// Its look.
    pub look: u64,
    /// What to show until that is painted.
    pub before: Option<u64>,
}

impl Wire for Layer {
    fn write(&self, to: &mut Writer) {
        self.rect.write(to);
        to.u64(self.look);
        to.option(self.before, |to, l| to.u64(l));
    }

    fn read(from: &mut Reader<'_>) -> Result<Self, Fault> {
        Ok(Layer { rect: PxRect::read(from)?, look: from.u64()?, before: from.option(Reader::u64)? })
    }
}

/// How a part sticks along one axis, as `lean_layout::StickAxis`.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Stick {
    /// Where it begins if it does not stick.
    pub at: f32,
    /// Its size.
    pub size: f32,
    /// The distance it keeps from the start of the window.
    pub start: Option<f32>,
    /// The same for the end.
    pub end: Option<f32>,
    /// What it does not leave.
    pub hold: (f32, f32),
}

impl Wire for Stick {
    fn write(&self, to: &mut Writer) {
        to.f32(self.at);
        to.f32(self.size);
        to.option(self.start, Writer::f32);
        to.option(self.end, Writer::f32);
        to.f32(self.hold.0);
        to.f32(self.hold.1);
    }

    fn read(from: &mut Reader<'_>) -> Result<Self, Fault> {
        Ok(Stick {
            at: from.f32()?,
            size: from.f32()?,
            start: from.option(Reader::f32)?,
            end: from.option(Reader::f32)?,
            hold: (from.f32()?, from.f32()?),
        })
    }
}

/// A part that is moved or faded without being painted again, as
/// `lean_window::scene::MovingLayer`.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Moving {
    /// Its name, the same as long as it exists.
    pub id: u64,
    /// Its look. The window asks for it as sharp as it needs it.
    pub look: u64,
    /// x, y, width and height of all it shows, in CSS px before `matrix`.
    pub area: [f32; 4],
    /// Where it is now.
    pub matrix: [f32; 6],
    /// It sticks to the window, across and down.
    pub stick: Option<[Stick; 2]>,
    /// How much of it is seen, up to 1.
    pub opacity: f32,
    /// What is seen of it at most, like `area`.
    pub clip: Option<[f32; 4]>,
    /// It does not scroll.
    pub fixed: bool,
}

fn floats<const N: usize>(from: &mut Reader<'_>) -> Result<[f32; N], Fault> {
    let mut all = [0.0; N];
    for v in &mut all {
        *v = from.f32()?;
    }
    Ok(all)
}

impl Wire for Moving {
    fn write(&self, to: &mut Writer) {
        to.u64(self.id);
        to.u64(self.look);
        self.area.iter().chain(&self.matrix).for_each(|v| to.f32(*v));
        to.option(self.stick.as_ref(), |to, s| s.iter().for_each(|s| s.write(to)));
        to.f32(self.opacity);
        to.option(self.clip, |to, c| c.iter().for_each(|v| to.f32(*v)));
        to.bool(self.fixed);
    }

    fn read(from: &mut Reader<'_>) -> Result<Self, Fault> {
        let m = Moving {
            id: from.u64()?,
            look: from.u64()?,
            area: floats(from)?,
            matrix: floats(from)?,
            stick: from.option(|from| Ok([Stick::read(from)?, Stick::read(from)?]))?,
            opacity: from.f32()?,
            clip: from.option(floats)?,
            fixed: from.bool()?,
        };
        let sized = |r: &[f32; 4]| r[2] >= 0.0 && r[3] >= 0.0;
        check(sized(&m.area) && m.clip.as_ref().is_none_or(sized) && (0.0..=1.0).contains(&m.opacity), "moving part")?;
        Ok(m)
    }
}

/// What is new about the look of a page. All of it holds at once.
#[derive(Clone, Debug, PartialEq)]
pub struct Change {
    /// One more than that of the change before; the first is 1.
    pub revision: u64,
    /// The layout that it is about.
    pub layout: u64,
    /// The size of everything. If it is another one all rows that are not in
    /// `rows` are gone.
    pub geometry: Geometry,
    /// Rows that are new or others now.
    pub rows: Vec<Row>,
    /// Rows that there are none of any more.
    pub gone: Vec<u32>,
    /// All parts that do not scroll, if there is anything new about them.
    pub layers: Option<Vec<Layer>>,
    /// All parts that move, in the order of painting; the same.
    pub moving: Option<Vec<Moving>>,
}

impl Wire for Change {
    fn write(&self, to: &mut Writer) {
        to.u64(self.revision);
        to.u64(self.layout);
        self.geometry.write(to);
        to.list(&self.rows, |to, r| r.write(to));
        to.list(&self.gone, |to, r| to.u32(*r));
        to.option(self.layers.as_ref(), |to, all| to.list(all, |to, l| l.write(to)));
        to.option(self.moving.as_ref(), |to, all| to.list(all, |to, l| l.write(to)));
    }

    fn read(from: &mut Reader<'_>) -> Result<Self, Fault> {
        Ok(Change {
            revision: from.u64()?,
            layout: from.u64()?,
            geometry: Geometry::read(from)?,
            rows: from.list(MAX_ROWS, "rows", Row::read)?,
            gone: from.list(MAX_ROWS, "rows", Reader::u32)?,
            layers: from.option(|from| from.list(MAX_LAYERS, "layers", Layer::read))?,
            moving: from.option(|from| from.list(MAX_MOVING, "moving parts", Moving::read))?,
        })
    }
}

/// How the pixels of a picture are sent: premultiplied RGBA, row by row.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Pixels {
    /// All have this one; no pieces follow.
    Solid([u8; 4]),
    /// As they are.
    Plain,
    /// A plain row followed by an equally sized RGBA backdrop for holes.
    Layered,
    /// Packed with LZ4, into so many bytes. Fewer than plain, or it would not
    /// have been done.
    Lz4(u32),
}

/// The beginning of a picture.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Head {
    /// Must be what was asked for.
    pub size: (u32, u32),
    /// How it is sent.
    pub pixels: Pixels,
}

/// What a page says about its look. `about` is 0 for [`Change`](Self::Change),
/// and else the number from [`Order::Paint`].
#[derive(Clone, Debug, PartialEq)]
pub enum News {
    /// It looks different.
    Change(Change),
    /// A picture begins.
    Head(Head),
    /// The next bytes of it: [`MAX_PIECE`], or what is left.
    Piece(Vec<u8>),
    /// There is no such look any more; this ends the question, too.
    Nothing,
    /// The picture is still the one whose [`look`] came with the question, which this ends.
    Same,
}

/// Names the pixels of a row of tiles, `width` to a line, four bytes each: one number for
/// each tile. Equal numbers mean equal pixels, as long as nobody tries: a page can only
/// have the browser show what it has painted before.
pub fn looks(pixels: &[u8], width: u32) -> Vec<u64> {
    const FACTOR: u64 = 0x517c_c1b7_2722_0a95;
    let mix = |h: u64, v: u64| (h.rotate_left(5) ^ v).wrapping_mul(FACTOR);
    let mut all = vec![mix(1, pixels.len() as u64); width.div_ceil(TILE) as usize];
    for line in pixels.chunks((width as usize * 4).max(4)) {
        for (h, part) in all.iter_mut().zip(line.chunks(TILE as usize * 4)) {
            let (pairs, rest) = part.as_chunks::<8>();
            *h = pairs.iter().fold(*h, |h, v| mix(h, u64::from_le_bytes(*v)));
            *h = rest.iter().fold(*h, |h, v| mix(h, u64::from(*v)));
        }
    }
    all
}

/// One number for all of them.
pub fn look(looks: &[u64]) -> u64 {
    looks.iter().fold(looks.len() as u64, |h, v| (h.rotate_left(23) ^ v).wrapping_mul(0x9e37_79b9_7f4a_7c15))
}

impl Message for News {
    fn kind(&self) -> u16 {
        match self {
            News::Change(_) => CHANGE,
            News::Head(_) => HEAD,
            News::Piece(_) => PIECE,
            News::Nothing => NOTHING,
            News::Same => SAME,
        }
    }

    fn write(&self, to: &mut Writer) {
        match self {
            News::Change(c) => c.write(to),
            News::Head(h) => {
                to.u32(h.size.0);
                to.u32(h.size.1);
                let (how, value) = match h.pixels {
                    Pixels::Solid(v) => (0, u32::from_le_bytes(v)),
                    Pixels::Plain => (1, 0),
                    Pixels::Lz4(n) => (2, n),
                    Pixels::Layered => (3, 0),
                };
                to.u8(how);
                to.u32(value);
            }
            News::Piece(bytes) => to.bytes(bytes),
            News::Nothing | News::Same => {}
        }
    }

    fn rule(kind: u16) -> Option<Rule> {
        match kind {
            CHANGE => Some(Rule::urgent(MAX_CHANGE)),
            // In one lane, so that they stay in order.
            HEAD => Some(Rule::bulk(13)),
            PIECE => Some(Rule::bulk(MAX_PIECE + 4)),
            NOTHING | SAME => Some(Rule::bulk(0)),
            _ => None,
        }
    }

    fn read(kind: u16, from: &mut Reader<'_>) -> Result<Self, Fault> {
        match kind {
            CHANGE => Change::read(from).map(News::Change),
            HEAD => {
                let size = (from.u32()?, from.u32()?);
                let pixels = match (from.u8()?, from.u32()?) {
                    (0, v) => Pixels::Solid(v.to_le_bytes()),
                    (1, 0) => Pixels::Plain,
                    (2, n) => Pixels::Lz4(n),
                    (3, 0) => Pixels::Layered,
                    _ => return Err(Fault::Value("pixels")),
                };
                Ok(News::Head(Head { size, pixels }))
            }
            PIECE => from.bytes(MAX_PIECE, "piece").map(|b| News::Piece(b.to_vec())),
            NOTHING => Ok(News::Nothing),
            SAME => Ok(News::Same),
            _ => Err(Fault::Kind(kind)),
        }
    }
}

/// Something to be painted.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Part {
    /// A tile.
    Tile {
        /// Its look.
        look: u64,
        /// Column.
        column: u32,
        /// Row.
        row: u32,
    },
    /// A part that does not scroll.
    Layer {
        /// Its look.
        look: u64,
    },
    /// A part that moves.
    Moving {
        /// Its name.
        id: u64,
        /// Its look.
        look: u64,
        /// Pixels per CSS px.
        scale: f32,
        /// What to paint of it, in these pixels.
        region: PxRect,
    },
}

/// What the browser asks of a page about its look.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Order {
    /// Paint this, and send it as `about`, which the page repeats.
    /// [`Control::Cancel`](crate::Control::Cancel) takes it back.
    Paint {
        /// What.
        part: Part,
        /// It is not seen yet, so there is time to pack it well.
        pack: bool,
    },
}

impl Message for Order {
    fn kind(&self) -> u16 {
        PAINT
    }

    fn write(&self, to: &mut Writer) {
        let Order::Paint { part, pack } = self;
        to.bool(*pack);
        match part {
            Part::Tile { look, column, row } => {
                to.u8(0);
                to.u64(*look);
                to.u32(*column);
                to.u32(*row);
            }
            Part::Layer { look } => {
                to.u8(1);
                to.u64(*look);
            }
            Part::Moving { id, look, scale, region } => {
                to.u8(2);
                to.u64(*id);
                to.u64(*look);
                to.f32(*scale);
                region.write(to);
            }
        }
    }

    fn rule(kind: u16) -> Option<Rule> {
        (kind == PAINT).then_some(Rule::urgent(64))
    }

    fn read(_: u16, from: &mut Reader<'_>) -> Result<Self, Fault> {
        let pack = from.bool()?;
        let part = match from.u8()? {
            0 => Part::Tile { look: from.u64()?, column: from.u32()?, row: from.u32()? },
            1 => Part::Layer { look: from.u64()? },
            2 => Part::Moving { id: from.u64()?, look: from.u64()?, scale: from.f32()?, region: PxRect::read(from)? },
            _ => return Err(Fault::Value("part")),
        };
        Ok(Order::Paint { part, pack })
    }
}

/// How a page looks, as the browser knows it from its changes.
#[derive(Debug, Default)]
pub struct View {
    revision: u64,
    layout: u64,
    geometry: Option<Geometry>,
    rows: BTreeMap<u32, Row>,
    /// The cost of all rows.
    cost: usize,
    layers: Option<Vec<Layer>>,
    moving: Vec<Moving>,
}

impl View {
    /// Takes over a change, all of it or nothing.
    pub fn apply(&mut self, change: Change) -> Result<(), Fault> {
        if Some(change.revision) != self.revision.checked_add(1) {
            return Err(Fault::Order("revision"));
        }
        let g = change.geometry;
        // Rows of another size mean nothing any more.
        let same = self.geometry == Some(g);
        let columns = g.content.0.div_ceil(TILE) as usize;
        let rows = g.content.1.div_ceil(TILE);
        let fits = |r: &Row| r.row < rows && r.looks.len() <= columns;
        check(change.rows.iter().all(fits), "row outside of the page")?;
        // More than there will be, as some may replace others.
        let new: usize = change.rows.iter().map(Row::cost).sum();
        let old = if same { self.cost } else { 0 };
        if old.saturating_add(new) > MAX_TILES {
            return Err(Fault::Long("tiles"));
        }
        if !same {
            self.rows.clear();
            self.cost = 0;
        }
        for row in &change.gone {
            self.cost -= self.rows.remove(row).map_or(0, |r| r.cost());
        }
        for row in change.rows {
            self.cost += row.cost();
            self.cost -= self.rows.insert(row.row, row).map_or(0, |r| r.cost());
        }
        self.layers = change.layers.or(self.layers.take());
        self.moving = change.moving.unwrap_or_else(|| std::mem::take(&mut self.moving));
        (self.revision, self.layout, self.geometry) = (change.revision, change.layout, Some(g));
        Ok(())
    }

    /// Number of the last change.
    pub fn revision(&self) -> u64 {
        self.revision
    }

    /// The layout it shows.
    pub fn layout(&self) -> u64 {
        self.layout
    }

    /// The size of everything; `None` before the first change.
    pub fn geometry(&self) -> Option<Geometry> {
        self.geometry
    }

    /// A row, if it was recorded.
    pub fn row(&self, row: u32) -> Option<&Row> {
        self.rows.get(&row)
    }

    /// The parts that do not scroll; `None` if they were not recorded yet.
    pub fn layers(&self) -> Option<&[Layer]> {
        self.layers.as_deref()
    }

    /// The parts that move, in the order of painting.
    pub fn moving(&self) -> &[Moving] {
        &self.moving
    }

    /// The size of the picture of a part, by what is known now; `None` if there
    /// is no such part, or its picture would be empty or too large.
    pub fn size(&self, part: &Part) -> Option<(u32, u32)> {
        let (width, height) = match *part {
            Part::Tile { look, column, row } => {
                let known = self.rows.get(&row)?.looks.get(column as usize) == Some(&look);
                self.geometry.filter(|_| known)?.tile(column, row)
            }
            Part::Layer { look } => {
                let r = self.layers.iter().flatten().find(|l| l.look == look)?.rect;
                (r.width, r.height)
            }
            Part::Moving { id, look, region, .. } => {
                self.moving.iter().find(|m| m.id == id && m.look == look)?;
                (region.width, region.height)
            }
        };
        plain((width, height)).map(|_| (width, height))
    }
}

/// Bytes of the pixels of a picture; `None` if it is empty or too large.
fn plain(size: (u32, u32)) -> Option<usize> {
    let bytes = u64::from(size.0).checked_mul(size.1.into())?.checked_mul(4)?;
    usize::try_from(bytes).ok().filter(|b| (1..=MAX_PICTURE).contains(b))
}

/// A picture that is all there.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Picture {
    /// Width and height.
    pub size: (u32, u32),
    /// How the bytes are to be read.
    pub pixels: Pixels,
    /// Exactly as many as `pixels` says. Packed ones may be broken.
    pub bytes: Vec<u8>,
}

/// A picture that was asked for, while it arrives. Keep it in a
/// [`Table`](crate::Table), whose numbers are the `about` of the order.
#[derive(Debug)]
pub struct Painting {
    size: (u32, u32),
    head: Option<(Pixels, usize)>,
    bytes: Vec<u8>,
    over: bool,
}

impl Painting {
    /// Expects a picture of this size, from [`View::size`].
    pub fn new(size: (u32, u32)) -> Painting {
        Painting { size, head: None, bytes: Vec::new(), over: false }
    }

    /// Its beginning has arrived. Returns the picture if that is all of it.
    pub fn head(&mut self, head: &Head) -> Result<Option<Picture>, Fault> {
        if self.head.is_some() || self.over {
            return Err(Fault::Order("a second beginning"));
        }
        check(head.size == self.size, "size of a picture")?;
        let plain = plain(head.size).ok_or(Fault::Value("size of a picture"))?;
        let length = match head.pixels {
            Pixels::Solid(_) => 0,
            Pixels::Plain => plain,
            Pixels::Layered => {
                check(plain <= MAX_PICTURE / 2, "size with backdrop")?;
                plain * 2
            }
            Pixels::Lz4(n) => n as usize,
        };
        if matches!(head.pixels, Pixels::Lz4(_)) {
            check((1..=plain).contains(&length), "length of a picture")?;
        }
        self.head = Some((head.pixels, length));
        Ok(self.done())
    }

    /// More of it has arrived. Returns the picture if that was the last piece.
    pub fn piece(&mut self, bytes: &[u8]) -> Result<Option<Picture>, Fault> {
        let (_, length) = self.head.ok_or(Fault::Order("a piece before the beginning"))?;
        let left = length.saturating_sub(self.bytes.len());
        if bytes.len() > left {
            return Err(Fault::Long("picture"));
        }
        // Or one picture could come as millions of messages.
        check(!bytes.is_empty() && bytes.len() == left.min(MAX_PIECE), "length of a piece")?;
        self.bytes.extend_from_slice(bytes);
        Ok(self.done())
    }

    fn done(&mut self) -> Option<Picture> {
        let (pixels, _) = self.head.filter(|h| h.1 == self.bytes.len())?;
        (self.head, self.over) = (None, true);
        Some(Picture { size: self.size, pixels, bytes: std::mem::take(&mut self.bytes) })
    }
}
