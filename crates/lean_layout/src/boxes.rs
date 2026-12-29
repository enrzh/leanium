//! The box tree: one arena of small records addressed by `u32`.

use std::collections::{HashMap, HashSet};
use std::rc::Rc;

use lean_dom::NodeId;
use lean_paint::ImageId;
use lean_sys::{PageString, PageVec};

use crate::skip::Skips;

/// "No box" / "no index".
pub const NONE: u32 = u32::MAX;

/// What a box is. The outer role (float, atomic inline, ...) is in the flags.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum Kind {
    /// Block container: holds block-level boxes, or inline content if
    /// [`INLINE_KIDS`] is set (`aux` is then an index into `Tree::ifcs`).
    Block,
    /// Inline box (`<span>`), possibly one of several pieces.
    Inline,
    /// Text: `first` is the offset in the formatting context's text, `aux` the length.
    Text,
    /// `<br>`; one byte of text.
    Break,
    /// Replaced content; `aux` indexes `Tree::replaced`.
    Replaced,
    /// Form control with natural size; `aux` indexes `Tree::controls`. Its
    /// only child, if any, is a block with the value text.
    Control,
    Flex,
    Grid,
    /// `aux` indexes `Tree::tables` once laid out.
    Table,
    RowGroup,
    Row,
    Cell,
    Column,
    ColumnGroup,
}

pub const FLOAT: u16 = 1;
/// `position: absolute | fixed`.
pub const ABS: u16 = 1 << 1;
/// Inline-level box that is laid out on its own (inline-block, image, ...).
pub const ATOMIC: u16 = 1 << 2;
/// The children are inline-level.
pub const INLINE_KIDS: u16 = 1 << 3;
/// Establishes an independent formatting context.
pub const BFC: u16 = 1 << 4;
/// A child has a percentage height.
pub const PCT_H: u16 = 1 << 5;
/// Painted by the stacking context instead of its parent.
pub const LAYER: u16 = 1 << 6;
/// Piece of a split inline box without its left edge. Any other box without a
/// node is that of a `::before` then, and a block with one stands between the
/// pieces of an inline box, which is its parent for scripts.
pub const NO_START: u16 = 1 << 7;
/// Piece of a split inline box without its right edge, or an `::after`.
pub const NO_END: u16 = 1 << 8;
/// Has an outside list marker.
pub const MARKER: u16 = 1 << 9;
/// Something in the subtree reaches outside the border box.
pub const OVERFLOWS: u16 = 1 << 10;
/// Clips its content to the padding box.
pub const CLIP: u16 = 1 << 11;
/// `<button>`: content is centred vertically.
pub const BUTTON: u16 = 1 << 12;
/// A float is painted somewhere in the subtree (outside of layers).
pub const FLOATS_IN: u16 = 1 << 13;
/// Borders come from `Tree::collapsed`.
pub const COLLAPSED: u16 = 1 << 14;
/// Table caption.
pub const CAPTION: u16 = 1 << 15;

/// In `BoxRec::extra`: the children are in `Tree::chunks`.
pub const INDEXED: u8 = 1;
/// In `BoxRec::extra`: something on a line is painted outside of the line.
pub const TALL_LINES: u8 = 1 << 1;
/// In `BoxRec::extra`: a block next to or right below floats that are not its own.
pub const BESIDE: u8 = 1 << 2;
/// In `BoxRec::extra`: its block formatting context has floats.
pub const FLOATED: u8 = 1 << 3;
/// In `BoxRec::extra`: replaced by an update; not part of the page any more.
pub const DEAD: u8 = 1 << 4;
/// In `BoxRec::extra`: more than the box can be scrolled to.
pub const SPILLS: u8 = 1 << 5;
/// In `BoxRec::extra`: the legend of a fieldset, always its first child.
pub const LEGEND: u8 = 1 << 6;
/// In `BoxRec::extra`: the lines are in columns, so not sorted by position.
pub const SHUFFLED: u8 = 1 << 7;

/// A box. `x`/`y` give the border box relative to the border box of the nearest
/// ancestor that is not [`Kind::Inline`]. Text has no such rectangle and keeps
/// something else in `h`, see [`BoxRec::deco`].
#[derive(Clone, Copy, Debug)]
pub struct BoxRec {
    pub next: u32,
    pub parent: u32,
    pub first: u32,
    pub aux: u32,
    /// Arena index of the DOM node; 0 for anonymous boxes.
    pub node: u32,
    pub style: u32,
    pub x: f32,
    pub y: f32,
    pub w: f32,
    pub h: f32,
    pub kind: Kind,
    /// More flags.
    pub extra: u8,
    pub flags: u16,
}

impl BoxRec {
    pub fn new(kind: Kind, style: u32, node: Option<NodeId>) -> Self {
        BoxRec {
            next: NONE,
            parent: NONE,
            first: NONE,
            aux: NONE,
            node: node.map_or(0, |n| n.index() as u32),
            style,
            x: 0.0,
            y: 0.0,
            w: 0.0,
            h: 0.0,
            kind,
            extra: 0,
            flags: 0,
        }
    }

    /// Text: its decoration chain, see `Tree::decos`.
    pub fn deco(&self) -> u32 {
        match self.kind {
            Kind::Text => self.h.to_bits(),
            _ => NONE,
        }
    }

    /// For text only.
    pub fn set_deco(&mut self, deco: u32) {
        debug_assert_eq!(self.kind, Kind::Text);
        self.h = f32::from_bits(deco);
    }

    pub fn has(&self, flag: u16) -> bool {
        self.flags & flag != 0
    }

    pub fn in_flow(&self) -> bool {
        self.flags & (FLOAT | ABS) == 0
    }
}

/// Inline formatting context: its text and its lines.
#[derive(Clone, Copy, Debug, Default)]
pub struct Ifc {
    pub text: u32,
    pub text_len: u32,
    pub line_start: u32,
    pub line_end: u32,
}

/// A line box. `y` is relative to the block container.
#[derive(Clone, Copy, Debug)]
pub struct Line {
    pub frag_start: u32,
    pub frag_end: u32,
    pub y: f32,
    pub h: f32,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum FragKind {
    /// `a..a+b` in `Tree::text`, baseline at (`x`, `y`).
    Text,
    /// Background and border of an inline box: `h` is its height, `b` the edge flags.
    Box,
    /// An atomic inline; its position is in the box record.
    Atom,
}

/// On which side of a text something stands for what is cut off, like an
/// ellipsis.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Dots {
    No,
    Right,
    Left,
}

/// A piece of a line.
#[derive(Clone, Copy, Debug)]
pub struct Frag {
    pub id: u32,
    pub a: u32,
    pub b: u32,
    pub x: f32,
    pub y: f32,
    pub w: f32,
    /// Text: extra space at every one of its `words::gaps`. Box: height.
    pub h: f32,
    pub kind: FragKind,
    pub rtl: bool,
    /// The text is cut off.
    pub ellipsis: Dots,
    /// A word is cut here; a hyphen follows.
    pub hyphen: bool,
}

/// Natural size of replaced content and its picture.
#[derive(Clone, Copy, Debug)]
pub struct Replaced {
    pub image: Option<ImageId>,
    pub w: Option<f32>,
    pub h: Option<f32>,
    pub ratio: Option<f32>,
    /// Draw a frame because the image is missing.
    pub broken: bool,
    /// Show a play button when a video with controls has no picture.
    pub video_controls: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ControlKind {
    Text,
    TextArea,
    Date,
    Select,
    List,
    Check,
    Radio,
    Range,
    Color,
    Progress,
    Meter,
    File,
    /// Button-like `<input>`.
    Push,
}

#[derive(Clone, Copy, Debug)]
pub struct Control {
    pub kind: ControlKind,
    /// Natural width in average characters; 0: as wide as `measure` or the value.
    pub cols: f32,
    /// Natural height in lines.
    pub rows: f32,
    /// The text that sets the width, in `Tree::text`.
    pub measure: (u32, u32),
    /// Native colour well or meter region.
    pub tint: Option<lean_paint::Color>,
    /// Checked state, one-based selected list row, or a fraction for bars and sliders; negative is "unknown".
    pub value: f32,
    /// The style of the `::placeholder` that it has now, or `NONE`.
    pub hint: u32,
    /// Track and thumb, bar and value, or file button and NONE.
    pub parts: [u32; 2],
}

/// The part of a table box without captions, relative to the box.
#[derive(Clone, Copy, Debug)]
pub struct TableArea {
    pub y: f32,
    pub h: f32,
    /// There are columns with boxes of their own.
    pub columns: bool,
}

#[derive(Clone, Copy, Debug)]
pub enum MarkerKind {
    Disc,
    Circle,
    Square,
    /// Range in `Tree::text`.
    Text(u32, u32),
    Image(ImageId, f32, f32),
}

#[derive(Clone, Copy, Debug)]
pub struct Marker {
    pub id: u32,
    /// The number of the item.
    pub value: i32,
    pub kind: MarkerKind,
    /// The style of `::marker`; `NONE` for that of the item.
    pub style: u32,
    /// Relative to the list item.
    pub baseline: f32,
}

/// An element whose text decoration applies to the text below it.
#[derive(Clone, Copy, Debug)]
pub struct Deco {
    pub parent: u32,
    pub style: u32,
}

/// Used borders of a box in the collapsing model: top, right, bottom, left.
/// Those of tables are the halves that its width and height leave out, as
/// the cells have the lines.
#[derive(Clone, Copy, Debug)]
pub struct CollapsedBorder {
    pub id: u32,
    pub width: [f32; 4],
    /// The box whose border won, and which of its sides.
    pub from: [(u32, u8); 4],
}

/// Looks for a box in a list in the order of ids. The cells of a table are
/// about as far from each other everywhere, so that the search starts where the
/// box would be if they all were, and goes on from there in growing steps.
fn near(all: &[CollapsedBorder], id: u32) -> Option<&CollapsedBorder> {
    let (first, last) = (all.first()?.id, all.last()?.id);
    if id < first || id > last {
        return None;
    }
    let (part, whole) = (u64::from(id - first), u64::from(last - first).max(1));
    let guess = (part * (all.len() as u64 - 1) / whole) as usize;
    // `id` can only be in `from..to`.
    let (mut from, mut to) = (0, all.len());
    let mut step = 1;
    if all.get(guess)?.id <= id {
        from = guess;
        while from + step < to {
            if all[from + step].id > id {
                to = from + step;
                break;
            }
            from += step;
            step *= 2;
        }
    } else {
        to = guess;
        while step < to {
            if all[to - step].id <= id {
                from = to - step;
                break;
            }
            to -= step;
            step *= 2;
        }
    }
    let part = &all[from..to];
    let i = part.binary_search_by_key(&id, |c| c.id).ok()?;
    part.get(i)
}

/// A box painted by a stacking context.
#[derive(Clone, Copy, Debug)]
pub struct Layer {
    /// The stacking context's box.
    pub owner: u32,
    pub z: i32,
    pub id: u32,
    /// Vertical reach of all that is painted with it, relative to the owner;
    /// for a sticky box before it moves.
    pub top: f32,
    pub bottom: f32,
}

/// An absolutely positioned box and its static position, NaN before it was
/// placed.
#[derive(Clone, Copy, Debug)]
pub struct Abs {
    pub id: u32,
    pub x: f32,
    pub y: f32,
}

/// An element in the top layer. Its box and the one for its `::backdrop` are
/// children of the initial containing block, after everything else.
#[derive(Clone, Copy, Debug)]
pub struct Top {
    pub node: NodeId,
    pub id: u32,
    /// `NONE` if there is no box for the backdrop.
    pub behind: u32,
    /// The box that the element is in, which has nothing to do with where its
    /// own one is. Only pages with anchors need it: `NONE` after an update,
    /// which those never get.
    pub from: u32,
}

/// A box whose content can be scrolled, and the size of that content.
#[derive(Clone, Copy, Debug)]
pub struct Scroller {
    pub id: u32,
    pub w: f32,
    pub h: f32,
    /// Where the content begins: zero, or less if its lines follow each other
    /// to the left or up.
    pub x: f32,
    pub y: f32,
}

/// A row of neighbouring children of a box and how far up and down their
/// painting reaches, relative to the box. Long pages are searched by these.
#[derive(Clone, Copy, Debug)]
pub struct Chunk {
    pub first: u32,
    pub top: f32,
    pub bottom: f32,
}

/// Where the tracks of a grid are, and the names of its lines.
#[derive(Debug)]
pub enum Tracks {
    Grid(taffy::DetailedGridInfo<Rc<str>>),
    /// Of a container with tracks in one axis only.
    Lanes(taffy::DetailedGridLanesInfo<Rc<str>>),
}

fn track_bytes(t: &Tracks) -> usize {
    let lines = match t {
        Tracks::Grid(t) => t.rows.positions.capacity() + t.columns.positions.capacity(),
        // Lines are eight bytes, items four.
        Tracks::Lanes(t) => t.tracks.positions.capacity() + t.items.capacity().div_ceil(2),
    };
    size_of::<Tracks>() + 32 + lines * 8
}

/// Everything layout produces, in flat vectors of plain records. The long ones
/// own their pages, so that dropping a page gives its memory back.
#[derive(Clone, Default)]
pub struct Tree {
    pub boxes: PageVec<BoxRec>,
    /// White-space processed text of all inline formatting contexts, markers, ...
    pub text: PageString,
    pub ifcs: PageVec<Ifc>,
    pub lines: PageVec<Line>,
    pub frags: PageVec<Frag>,
    pub replaced: PageVec<Replaced>,
    pub controls: PageVec<Control>,
    pub tables: PageVec<TableArea>,
    pub markers: PageVec<Marker>,
    pub decos: PageVec<Deco>,
    /// Table cells and columns that span several, sorted by id. Cells have
    /// `colspan` in the upper and `rowspan` in the lower half.
    pub spans: PageVec<(u32, u32)>,
    pub collapsed: PageVec<CollapsedBorder>,
    pub layers: PageVec<Layer>,
    /// Absolutely positioned boxes, ancestors first.
    pub abs: PageVec<Abs>,
    pub chunks: PageVec<Chunk>,
    /// Sorted by id.
    pub scrollers: PageVec<Scroller>,
    /// Boxes with [`INDEXED`] and the range of their chunks, sorted by id.
    pub indexes: PageVec<(u32, u32, u32)>,
    /// The boxes of the root element and the body in quirks mode, or 0.
    pub root: u32,
    pub body: u32,
    /// How far a pixel can matter to others through any `backdrop-filter`.
    pub backdrop: f32,
    /// How far lines and outlines of any text are from it at most, beyond
    /// what is usual.
    pub spread: f32,
    /// Whether any box has a `mix-blend-mode`.
    pub blends: bool,
    /// There is a box with `position: sticky`.
    pub sticky: bool,
    /// There are floats in a block with `line-clamp`, which end with it.
    pub clamps_floats: bool,
    /// Some lines are not horizontal; see `turn.rs`.
    pub turns: bool,
    /// Some elements are nested so deep that their boxes do not have their own style.
    pub plain: bool,
    /// Something may be placed by its anchor; see `anchor.rs`.
    pub anchored: bool,
    /// Elements without a box of their own whose `::before` or `::after` has
    /// one.
    pub loose: PageVec<u32>,
    pub skips: Skips,
    /// The `@counter-style` rules that markers and counters use.
    pub counter_styles: lean_style::List<lean_style::CounterStyle>,
    /// How much room scrollbars take; 0 if they lie over the content.
    pub bars: f32,
    /// The top layer, topmost last.
    pub tops: Vec<Top>,
    /// Bytes of text that the style made since the page was built as a whole,
    /// also for boxes that are gone.
    pub made: usize,
    /// The tracks of grid containers, by box.
    /// The number is what they count in `kept`.
    pub grids: HashMap<u32, (Rc<Tracks>, u32)>,
    /// All these numbers together.
    pub kept: usize,
    /// What painting needs of boxes with columns, by box.
    pub columned: HashMap<u32, Rc<crate::fragments::Columned>>,
    /// What subgrids take from the grids around them, by box.
    pub shared: HashMap<u32, Rc<crate::subgrid::Shared>>,
    /// A flex or grid item has an `order`.
    pub ordered: bool,
    /// The elements that had a style for `::first-letter` or `::first-line`,
    /// by arena index.
    pub lettered: HashSet<u32>,
    /// Styles on first lines, by box, see `leads.rs`.
    pub leads: HashMap<u32, crate::leads::Lead>,
    /// What boxes with anchors do when something is scrolled.
    pub ties: crate::follow::Ties,
    /// Boxes that do not show, with all that is inside, see `clamp.rs`.
    pub hidden: HashSet<u32>,
    /// What texts end with where they are cut off, if not an ellipsis.
    pub dots: HashMap<u32, lean_style::ThinStr>,
    /// Blocks with lines that `text-overflow` cuts off, and from where to
    /// where these would reach: that is what can be scrolled over.
    pub cuts: HashMap<u32, (f32, f32)>,
    /// Blocks whose lines end at their letters, see `trims.rs`.
    pub trims: HashMap<u32, crate::trims::Trim>,
    /// Text boxes that show only a part of their node, and which.
    pub pieces: HashMap<u32, (u32, u32)>,
}

/// Appends and returns the position.
pub fn push<T: Copy>(v: &mut PageVec<T>, item: T) -> u32 {
    v.push(item);
    (v.len() - 1) as u32
}

impl Tree {
    pub fn b(&self, id: u32) -> &BoxRec {
        &self.boxes[id as usize]
    }

    pub fn m(&mut self, id: u32) -> &mut BoxRec {
        &mut self.boxes[id as usize]
    }

    /// Whether the first line of a block has a style of its own.
    #[inline]
    pub fn has_lead(&self, id: u32) -> bool {
        !self.leads.is_empty() && self.leads.contains_key(&id)
    }

    /// The style of a box on a first line.
    #[cold]
    pub fn lead_style(&self, id: u32) -> u32 {
        self.leads.get(&id).map_or(self.b(id).style, |l| l.style)
    }

    /// See [`Tree::spans`].
    pub fn span(&self, id: u32) -> Option<u32> {
        let i = self.spans.binary_search_by_key(&id, |s| s.0).ok()?;
        Some(self.spans[i].1)
    }

    pub fn children(&self, id: u32) -> Kids<'_> {
        Kids {
            tree: self,
            at: self.b(id).first,
        }
    }

    /// The lines of a box with inline content.
    pub fn lines_of(&self, id: u32) -> &[Line] {
        let ifc = self.ifcs.get(self.b(id).aux as usize);
        let lines = ifc.and_then(|i| self.lines.get(i.line_start as usize..i.line_end as usize));
        lines.unwrap_or(&[])
    }

    /// The fragments of a line.
    pub fn frags_of(&self, l: &Line) -> &[Frag] {
        let all = self.frags.get(l.frag_start as usize..l.frag_end as usize);
        all.unwrap_or(&[])
    }

    /// The nearest ancestor that `x`/`y` are relative to.
    pub fn frame_of(&self, id: u32) -> u32 {
        let mut p = self.b(id).parent;
        while p != NONE && self.b(p).kind == Kind::Inline {
            p = self.b(p).parent;
        }
        p
    }

    /// Sum of offsets from `id` up to, not including, `top`'s own offset.
    pub fn offset_to(&self, id: u32, top: u32) -> (f32, f32) {
        let (mut x, mut y, mut at) = (0.0, 0.0, id);
        while at != top && at != NONE {
            let b = self.b(at);
            x += b.x;
            y += b.y;
            at = self.frame_of(at);
        }
        (x, y)
    }

    /// The chunks of a box's children; empty if it has only a few.
    pub fn chunks_of(&self, id: u32) -> &[Chunk] {
        if self.b(id).extra & INDEXED == 0 {
            return &[];
        }
        match self.indexes.binary_search_by_key(&id, |i| i.0) {
            Ok(i) => {
                let (_, a, z) = self.indexes[i];
                self.chunks.get(a as usize..z as usize).unwrap_or(&[])
            }
            Err(_) => &[],
        }
    }

    /// Children that may paint between `top` and `bottom`, relative to `id`.
    pub fn children_between(&self, id: u32, top: f32, bottom: f32) -> Between<'_> {
        let chunks = self.chunks_of(id);
        Between {
            sorted: Vec::new(),
            tree: self,
            at: if chunks.is_empty() {
                self.b(id).first
            } else {
                NONE
            },
            stop: NONE,
            chunks,
            top,
            bottom,
        }
    }

    /// Forgets where the tracks of a grid are.
    pub fn drop_tracks(&mut self, id: u32) {
        if let Some((_, weight)) = self.grids.remove(&id) {
            self.kept -= weight as usize;
        }
    }

    pub fn collapsed_border(&self, id: u32) -> Option<&CollapsedBorder> {
        near(&self.collapsed, id)
    }

    pub fn memory(&self) -> usize {
        fn bytes<T: Copy>(v: &PageVec<T>) -> usize {
            v.bytes()
        }
        bytes(&self.boxes)
            + self.text.bytes_held()
            + bytes(&self.ifcs)
            + bytes(&self.lines)
            + bytes(&self.frags)
            + bytes(&self.replaced)
            + bytes(&self.controls)
            + bytes(&self.tables)
            + bytes(&self.markers)
            + bytes(&self.decos)
            + bytes(&self.spans)
            + bytes(&self.collapsed)
            + bytes(&self.layers)
            + bytes(&self.abs)
            + bytes(&self.chunks)
            + bytes(&self.scrollers)
            + bytes(&self.indexes)
            + bytes(&self.loose)
            + self.skips.memory()
            + self.tops.capacity() * size_of::<Top>()
            + self.lettered.capacity() * 5
            + self.pieces.capacity() * 13
            + self.leads.capacity() * 13
            + self.trims.capacity() * 7
            + self.hidden.capacity() * 5
            + self.ties.memory()
            + self.dots.capacity() * 13
            + self.cuts.capacity() * 13
            + self
                .grids
                .values()
                .map(|g| track_bytes(&g.0))
                .sum::<usize>()
            + self.shared.values().map(|s| s.bytes()).sum::<usize>()
            + self.columned.values().map(|c| c.bytes()).sum::<usize>()
    }

    pub fn shrink(&mut self) {
        self.boxes.shrink_to_fit();
        self.text.shrink_to_fit();
        self.ifcs.shrink_to_fit();
        self.lines.shrink_to_fit();
        self.frags.shrink_to_fit();
        self.tables.shrink_to_fit();
        self.markers.shrink_to_fit();
        self.layers.shrink_to_fit();
        self.chunks.shrink_to_fit();
        self.indexes.shrink_to_fit();
        self.loose.shrink_to_fit();
    }
}

pub struct Kids<'a> {
    tree: &'a Tree,
    at: u32,
}

impl Iterator for Kids<'_> {
    type Item = u32;
    fn next(&mut self) -> Option<u32> {
        if self.at == NONE {
            return None;
        }
        let id = self.at;
        self.at = self.tree.b(id).next;
        Some(id)
    }
}

/// See [`Tree::children_between`].
pub struct Between<'a> {
    /// All of them, if they come in another order. The first one is last.
    sorted: Vec<u32>,
    tree: &'a Tree,
    at: u32,
    stop: u32,
    chunks: &'a [Chunk],
    top: f32,
    bottom: f32,
}

impl<'a> Between<'a> {
    /// These boxes, the first one last.
    pub fn sorted(tree: &'a Tree, sorted: Vec<u32>) -> Self {
        Between {
            sorted,
            tree,
            at: NONE,
            stop: NONE,
            chunks: &[],
            top: 0.0,
            bottom: 0.0,
        }
    }
}

impl Iterator for Between<'_> {
    type Item = u32;
    fn next(&mut self) -> Option<u32> {
        if let Some(id) = self.sorted.pop() {
            return Some(id);
        }
        while self.at == self.stop || self.at == NONE {
            let i = self
                .chunks
                .iter()
                .position(|c| c.top <= self.bottom && c.bottom >= self.top)?;
            self.at = self.chunks[i].first;
            self.stop = self.chunks.get(i + 1).map_or(NONE, |c| c.first);
            self.chunks = &self.chunks[i + 1..];
        }
        let id = self.at;
        self.at = self.tree.b(id).next;
        Some(id)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn record_sizes_are_pinned() {
        assert_eq!(size_of::<BoxRec>(), 44);
        assert_eq!(size_of::<Line>(), 16);
        assert_eq!(size_of::<Frag>(), 32);
        assert_eq!(size_of::<Ifc>(), 16);
    }

    /// However far the cells are from each other.
    #[test]
    fn borders_are_found_by_their_box() {
        let border = |id: &u32| CollapsedBorder {
            id: *id,
            width: [0.0; 4],
            from: [(*id, 0); 4],
        };
        let lists: [Vec<u32>; 8] = [
            vec![],
            vec![7],
            vec![0, u32::MAX],
            vec![3, 4, 5],
            (0..500).map(|i| 9 + i * 3).collect(),
            (0..60).map(|i| i * i * i).collect(),
            (0..60).map(|i| 300_000 - (60 - i) * (60 - i)).collect(),
            (0..40).chain(5000..5003).chain(90_000..90_100).collect(),
        ];
        for ids in lists {
            let all: Vec<_> = ids.iter().map(border).collect();
            let around = |id: &u32| [id.saturating_sub(1), *id, id.saturating_add(1)];
            for id in ids.iter().flat_map(around).chain([0, 1, u32::MAX]) {
                let found = near(&all, id).map(|c| c.id);
                assert_eq!(found, ids.contains(&id).then_some(id), "{id} in {ids:?}");
            }
        }
    }
}
