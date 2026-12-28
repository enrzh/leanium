//! Shared state of layout, box sizing and independent formatting contexts.

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::rc::Rc;

use lean_dom::QuirksMode;
use lean_paint::FontContext;
use lean_style::{
    Align, Appearance, BaselineSource, BorderCollapse, BoxSizing, ColumnSpan, ComputedStyle,
    Contain, FieldSizing, LengthPercentage, Size as Dim, Within,
};
use lean_sys::PageVec;

use crate::box_map::BoxMap;
use crate::boxes::*;
use crate::flex::MAX_TWICE;
use crate::flow::{Flow, Partial, Strut};
use crate::sized::{waits, Waits};
use crate::text::{FontInfo, TextCache};
use crate::Size;

/// Border and padding widths: top, right, bottom, left.
#[derive(Clone, Copy, Debug, Default)]
pub struct Edges {
    pub border: [f32; 4],
    pub padding: [f32; 4],
    /// What percentages refer to.
    pub basis: f32,
}

impl Edges {
    pub fn top(&self) -> f32 {
        self.border[0] + self.padding[0]
    }
    pub fn right(&self) -> f32 {
        self.border[1] + self.padding[1]
    }
    pub fn bottom(&self) -> f32 {
        self.border[2] + self.padding[2]
    }
    pub fn left(&self) -> f32 {
        self.border[3] + self.padding[3]
    }
    pub fn x(&self) -> f32 {
        self.left() + self.right()
    }
    pub fn y(&self) -> f32 {
        self.top() + self.bottom()
    }
}

/// Containing block: width and, if definite, height.
#[derive(Clone, Copy, Debug)]
pub struct Cb {
    pub w: f32,
    pub h: Option<f32>,
}

/// Result of laying out the inside of a box; offsets are from its border box top.
#[derive(Clone, Copy, Debug, Default)]
pub struct Laid {
    /// Border box height.
    pub h: f32,
    /// The height its content asks for.
    pub content: f32,
    pub first: Option<f32>,
    pub last: Option<f32>,
}

/// What the inside of a box depends on.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Key {
    pub w: f32,
    pub h: Option<f32>,
    /// Negative if percentages inside do not refer to `h`.
    pub min_h: f32,
    pub max_h: f32,
    /// Basis of percentage padding, if there is any.
    basis: f32,
    /// What percentage heights inside refer to if `h` does not say.
    pub through: Option<f32>,
    /// Only of results: see [`Depth`].
    depth: Depth,
}

impl Key {
    /// Whether both are the same apart from the depth.
    fn asks(&self, other: &Key) -> bool {
        let depth = self.depth;
        *self == Key { depth, ..*other }
    }
}

/// For how many containers around that are laid out twice something is true.
/// Inside of too many they are laid out once, see
/// [`MAX_TWICE`](crate::flex::MAX_TWICE).
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Depth {
    /// If there were too many: only for one less than this. Otherwise 0.
    at: u8,
    /// As long as there are not too many together with those inside, of which
    /// this many are in each other.
    inside: u8,
}

/// The latest results for a box, at most [`MEMOS`].
#[derive(Clone, Copy)]
struct Memo {
    /// The key that the positions inside the box were computed for.
    placed: Option<Key>,
    /// The first in a list of results.
    first: u32,
    len: u8,
    /// The next to replace when there are as many as allowed.
    turn: u8,
}

const MEMOS: u8 = 6;

impl Memo {
    const NONE: Memo = Memo {
        placed: None,
        first: NONE,
        len: 0,
        turn: 0,
    };
}

/// A result and the number of the next one of the same box.
#[derive(Clone, Copy)]
struct Known {
    key: Key,
    laid: Laid,
    next: u32,
}

/// Lines that a box has, and what they depend on.
#[derive(Clone, Copy)]
pub struct Lined {
    /// Width of the content box; NaN if the lines are not known.
    pub w: f32,
    /// Its left edge in the border box.
    pub left: f32,
    pub ch: Option<f32>,
    pub h: f32,
    /// The floats next to them, see `Floats::shape`.
    pub floats: u32,
    /// Baselines relative to the first line.
    pub first: Option<f32>,
    pub last: Option<f32>,
    /// The lines are the same at all widths from the first to the second one.
    pub range: (f32, f32),
    pub depth: Depth,
}

impl Lined {
    /// Whether the lines are also those of a box of this width.
    pub fn fits(&self, w: f32) -> bool {
        self.w == w || self.range.0 <= w && w < self.range.1 && !self.w.is_nan()
    }
}

/// Blocks that a box has, and what their places depend on. All positions are
/// relative to where the flow was in front of them.
#[derive(Clone, Copy)]
pub struct Flowed {
    /// Width of the content box; NaN if the rest is not known.
    pub w: f32,
    /// Its left edge in the border box.
    pub left: f32,
    pub ch: Option<f32>,
    /// The margins in front, and whether they still move the box itself.
    pub strut: Strut,
    pub loose: bool,
    /// There are floats further up.
    pub floats: bool,
    /// The highest place where floats would have been in the way.
    pub least: f32,
    /// All margins in front of the first solid thing, if there is one.
    pub lead: Option<Strut>,
    pub trail: Strut,
    pub y: f32,
    pub first: Option<f32>,
    pub last: Option<f32>,
    pub depth: Depth,
}

pub type Inside = (Option<Key>, Option<Lined>, Option<Flowed>);

/// What layout found out about boxes. Updates keep it: only boxes with
/// something new inside have to be looked at again.
#[derive(Default)]
pub struct Memory {
    content: BoxMap<(f32, f32)>,
    /// Boxes whose content sizes depend on the height of what is around them.
    tall: Vec<u32>,
    /// Heights of absolutely positioned boxes in which that matters.
    pub given: std::collections::HashMap<u32, f32>,
    memo: BoxMap<Memo>,
    memos: PageVec<Known>,
    /// One more than the first in a list of unused results; 0 without any.
    unused: u32,
    lines: BoxMap<Lined>,
    pub flows: BoxMap<Flowed>,
    /// Boxes in which layout was interrupted, from the inside out.
    pub partial: Vec<Partial>,
    /// Everything is remembered, not only what this run asks for again.
    pub all: bool,
}

impl Memory {
    pub fn keeping() -> Self {
        Memory {
            all: true,
            ..Default::default()
        }
    }

    /// Heights may be different from here on.
    pub fn forget_tall(&mut self) {
        self.tall.sort_unstable();
        self.tall.dedup();
        for id in &self.tall {
            if let Some(c) = self.content.get_mut(*id) {
                c.0 = f32::NAN;
            }
        }
    }

    /// Boxes whose content sizes may depend on the height of the window.
    pub fn tall(&self) -> Vec<u32> {
        self.tall.clone()
    }

    /// Something in the box is different.
    pub fn forget(&mut self, id: u32) {
        self.forget_partial(id);
        if let Some(c) = self.content.get_mut(id) {
            c.0 = f32::NAN;
        }
        if let Some(m) = self.memo.get_mut(id) {
            let mut at = std::mem::replace(m, Memo::NONE).first;
            while let Some(k) = self.memos.get_mut(at as usize) {
                let next = std::mem::replace(&mut k.next, self.unused.wrapping_sub(1));
                self.unused = at + 1;
                at = next;
            }
        }
        self.forget_lines(id);
    }

    pub fn forget_partial(&mut self, id: u32) {
        if !self.partial.is_empty() {
            self.partial.retain(|p| p.id != id);
        }
    }

    pub fn forget_lines(&mut self, id: u32) {
        if let Some(l) = self.lines.get_mut(id) {
            l.w = f32::NAN;
        }
        if let Some(f) = self.flows.get_mut(id) {
            f.w = f32::NAN;
        }
    }

    /// What the positions inside a box were computed for.
    pub fn placed(&self, id: u32) -> Option<Key> {
        self.memo.get(id).and_then(|m| m.placed)
    }

    pub fn set_placed(&mut self, id: u32, key: Option<Key>) {
        if let Some(m) = self.memo.get_mut(id) {
            m.placed = key;
        }
    }

    /// What is known about the positions inside a box.
    pub fn inside(&self, id: u32) -> Inside {
        let lines = self.lines.get(id).copied();
        let flow = self.flows.get(id).copied();
        (self.placed(id), lines, flow)
    }

    /// The positions inside a box are those from when [`inside`](Self::inside)
    /// gave this.
    pub fn set_inside(&mut self, id: u32, (placed, lines, flow): Inside) {
        self.set_placed(id, placed);
        self.forget_lines(id);
        if let Some(l) = lines {
            self.lines.insert(id, l);
        }
        if let Some(f) = flow {
            self.flows.insert(id, f);
        }
    }

    pub fn lines(&self, id: u32) -> Option<&Lined> {
        self.lines.get(id)
    }

    pub fn set_lines(&mut self, id: u32, lines: Lined) {
        self.lines.insert(id, lines);
    }

    pub fn bytes(&self) -> usize {
        self.content.bytes()
            + self.memo.bytes()
            + self.memos.bytes()
            + self.tall.capacity() * 4
            + self.lines.bytes()
            + self.flows.bytes()
    }
}

/// When to stop. Layout asks between two boxes, but only after it has got
/// somewhere, so that it ends however impatient the answers are.
pub struct Pace<'a> {
    pub ask: &'a mut dyn FnMut() -> bool,
    /// Boxes to lay out before the next question.
    pub least: u32,
    /// Those laid out since the last one.
    pub done: u32,
    /// Greater than zero where layout could not go on later.
    pub hold: u32,
}

impl<'a> Pace<'a> {
    pub fn new(ask: &'a mut dyn FnMut() -> bool, least: u32) -> Self {
        Pace {
            ask,
            least,
            done: 0,
            hold: 0,
        }
    }
}

/// Boxes between two questions.
const STRETCH: u32 = 8;

/// What [`Engine::rare`] tells of a style.
pub mod rare {
    use lean_style::{Align, ComputedStyle, FlexBasis};

    const KNOWN: u8 = 1;
    /// Any size has a `calc-size()`.
    pub const CALCULATED: u8 = 2;
    /// See `content_limits`.
    pub const BY_CONTENT: u8 = 4;
    /// `line-clamp`.
    pub const CLAMPS: u8 = 8;
    /// Multiple columns.
    pub const COLUMNS: u8 = 16;
    /// `align-content`.
    pub const SHIFTS: u8 = 32;
    /// `justify-self` or `justify-items`.
    pub const SIDES: u8 = 64;
    /// A padding that depends on the width of the containing block.
    pub const PARTS: u8 = 128;

    #[cold]
    pub fn of(st: &ComputedStyle) -> u8 {
        let l = &st.layout;
        let sizes = [&l.width, &l.min_width, &l.max_width];
        let basis = matches!(&st.rare.flex_basis, FlexBasis::Size(s) if s.calc_size().is_some());
        let calculated =
            basis || crate::sized::has_height(st) || sizes.iter().any(|s| s.calc_size().is_some());
        let given = |a: Align| !matches!(a, Align::Auto | Align::Normal);
        let sides = given(st.rare.justify_self) || given(st.rare.justify_items);
        let p = st.padding();
        let parts = [p.top, p.right, p.bottom, p.left]
            .iter()
            .any(|v| v.has_percent());
        let bit = |on: bool, bit: u8| if on { bit } else { 0 };
        KNOWN
            | bit(calculated, CALCULATED)
            | bit(crate::build::content_limits(st), BY_CONTENT)
            | bit(crate::clamp::clamps(st), CLAMPS)
            | bit(crate::update::has_columns(st), COLUMNS)
            | bit(crate::build::content_shift(st).is_some(), SHIFTS)
            | bit(sides, SIDES)
            | bit(parts, PARTS)
    }
}

pub struct Engine<'a> {
    pub t: &'a mut Tree,
    pub styles: &'a [Rc<ComputedStyle>],
    pub texts: &'a mut TextCache,
    pub fonts: &'a FontContext,
    pub viewport: Size,
    /// Lines are only as high as what is on them.
    pub quirks: bool,
    /// Quirks mode, not only limited quirks.
    pub full_quirks: bool,
    /// Nesting of flex and grid containers, whose items are measured repeatedly.
    pub probing: u32,
    /// The next `layout_root` ignores the height properties.
    pub natural: bool,
    /// The next `layout_root` has the height that its content leads to.
    sure: bool,
    /// Flex and grid items are only placed to find baselines.
    pub dry: bool,
    /// The items of the next grid have the heights they have by themselves.
    pub loose: bool,
    /// The height of the next grid is not known yet, not even for its rows.
    pub open: bool,
    /// A flex container that has to know the first baselines of its items, and
    /// what it has seen of them.
    pub watched: u32,
    pub seen: Vec<(u32, Option<f32>)>,
    /// Left edge and width of the content box of the columns around, for
    /// `column-span`.
    pub across: Option<(f32, f32)>,
    pub memory: Memory,
    /// How often boxes were laid out only to measure what is around them.
    pub tried: u32,
    /// Percentages in the next box laid out do not refer to its given height.
    pub vague: bool,
    /// Which sizes given by the style the next replaced element does not
    /// have: 1 for its width, 2 for its height.
    pub ignore: u8,
    /// The next flex container is laid out as if no item was collapsed.
    pub whole: bool,
    /// The width of the containing block of the grid being measured.
    pub repeat_basis: Option<f32>,
    /// How often content sizes depended on a height further up.
    asked: u32,
    /// What is rare in each style, see [`rare`](Self::rare).
    rare: Vec<Cell<u8>>,
    /// Width by original style and first-line font style.
    pub hyphen_widths: HashMap<(u32, u32), f32>,
    // Boxed, as they are taken out for every block of text.
    #[allow(clippy::vec_box)]
    pub scratch: Vec<Box<crate::inline::Scratch>>,
    pub grids: HashMap<u32, Rc<crate::table::Grid>>,
    /// Containing blocks of absolutely positioned boxes that are not what they
    /// would be, see `anchor.rs`.
    pub areas: HashMap<u32, crate::abs::Area>,
    /// What cells with a `rowspan` have cost in all tables so far: slots that
    /// were passed, and rows.
    pub spanned: (usize, usize),
    /// Whether flex containers with many items are too much to balance, and
    /// what the others cost.
    pub balanced: RefCell<(HashMap<u32, bool>, usize)>,
    /// The lines that subgrids have.
    pub lines: crate::subgrid::Given,
    /// Tracks and names of grids together with those around them.
    pub nested: HashMap<u32, usize>,
    /// How many of the containers around are being laid out twice.
    pub twice: u8,
    /// The most of them in each other so far, with those further inside; more
    /// than [`MAX_TWICE`](crate::flex::MAX_TWICE) if one was laid out once.
    pub reach: u8,
    pub pace: Option<Pace<'a>>,
    /// The block around that shows only some of its lines.
    pub clamp: Option<crate::clamp::Clamp>,
    /// Time is up: everything returns as fast as it can, and nothing that is
    /// computed on the way counts.
    pub stopped: bool,
}

#[cfg(test)]
thread_local! {
    /// How often the inside of a box was laid out on its own.
    pub static LAID: Cell<usize> = const { Cell::new(0) };
}

/// Runs `f` with enough stack. Nesting is capped at build time, so this only
/// moves the last part of very deep trees to another stack segment.
pub fn deep<R>(f: impl FnOnce() -> R) -> R {
    stacker::maybe_grow(256 << 10, 4 << 20, f)
}

pub fn finite(v: f32) -> f32 {
    if v.is_finite() {
        v.clamp(-1e7, 1e7)
    } else {
        0.0
    }
}

impl<'a> Engine<'a> {
    pub fn new(
        t: &'a mut Tree,
        styles: &'a [Rc<ComputedStyle>],
        texts: &'a mut TextCache,
        fonts: &'a FontContext,
        viewport: Size,
        quirks: QuirksMode,
    ) -> Self {
        Engine {
            t,
            styles,
            texts,
            fonts,
            viewport,
            quirks: quirks != QuirksMode::NoQuirks,
            full_quirks: quirks == QuirksMode::Quirks,
            probing: 0,
            natural: false,
            sure: false,
            dry: false,
            loose: false,
            open: false,
            watched: NONE,
            seen: Vec::new(),
            across: None,
            memory: Memory::default(),
            tried: 0,
            vague: false,
            ignore: 0,
            whole: false,
            repeat_basis: None,
            asked: 0,
            rare: vec![Cell::new(0); styles.len()],
            hyphen_widths: HashMap::new(),
            scratch: Vec::new(),
            grids: HashMap::new(),
            areas: HashMap::new(),
            spanned: (0, 0),
            balanced: Default::default(),
            lines: Default::default(),
            nested: HashMap::new(),
            twice: 0,
            reach: 0,
            pace: None,
            clamp: None,
            stopped: false,
        }
    }

    /// Whether to stop here.
    pub fn pause(&mut self) -> bool {
        if let Some(p) = self.pace.as_mut().filter(|p| !self.stopped && p.hold == 0) {
            if p.done >= p.least {
                (p.done, p.least) = (0, STRETCH);
                self.stopped = (p.ask)();
            }
        }
        self.stopped
    }

    /// From here on `reach` is only about what follows. Returns what it was.
    pub fn enter(&mut self) -> u8 {
        std::mem::replace(&mut self.reach, self.twice)
    }

    /// What was found out since [`enter`](Self::enter) is true for this.
    pub fn depth(&self) -> Depth {
        match self.reach > MAX_TWICE {
            true => Depth {
                at: self.twice + 1,
                inside: 0,
            },
            false => Depth {
                at: 0,
                inside: self.reach - self.twice,
            },
        }
    }

    pub fn leave(&mut self, outer: u8) -> Depth {
        let depth = self.depth();
        self.reach = self.reach.max(outer);
        depth
    }

    /// Whether something that was remembered is also true here.
    pub fn fits(&self, d: Depth) -> bool {
        match d.at {
            0 => self.twice + d.inside <= MAX_TWICE,
            at => at == self.twice + 1,
        }
    }

    /// It is used instead of laying out what is inside.
    pub fn reuse(&mut self, d: Depth) {
        let reach = match d.at {
            0 => self.twice + d.inside,
            _ => MAX_TWICE + 1,
        };
        self.reach = self.reach.max(reach);
    }

    /// Something was laid out that will not have to be again.
    pub fn worked(&mut self, boxes: u32) {
        if let Some(p) = &mut self.pace {
            p.done += boxes;
        }
    }

    pub fn run(&mut self) {
        self.collapse_borders(0);
        self.run_again();
    }

    /// Lays out what is not in the memory.
    pub fn run_again(&mut self) {
        self.run_flow();
        self.layout_absolute(0);
    }

    /// The same without absolutely positioned boxes.
    pub fn run_flow(&mut self) {
        let v = self.viewport;
        let cb = Cb {
            w: v.width,
            h: Some(v.height),
        };
        self.layout_root(0, v.width, Some(v.height), cb, true);
    }

    pub fn st(&self, id: u32) -> &'a ComputedStyle {
        &self.styles[self.t.b(id).style as usize]
    }

    /// Which of the things that hardly any style has are in that of a box, by
    /// the constants in [`rare`]. That is asked many times for each box, and
    /// looked up once for each style.
    #[inline(always)]
    pub fn rare(&self, id: u32) -> u8 {
        let known = &self.rare[self.t.b(id).style as usize];
        match known.get() {
            0 => {
                known.set(rare::of(self.st(id)));
                known.get()
            }
            v => v,
        }
    }

    pub fn font(&mut self, style: u32) -> FontInfo {
        self.texts.info(style, self.styles, self.fonts)
    }

    // ----- edges and sizes -----

    pub fn edges(&self, id: u32, basis: f32) -> Edges {
        let st = self.st(id);
        let p = st.padding();
        let r = |l: &LengthPercentage| finite(l.resolve(basis)).max(0.0);
        let mut e = Edges {
            padding: [r(p.top), r(p.right), r(p.bottom), r(p.left)],
            border: [
                st.visual.border_top_width,
                st.visual.border_right_width,
                st.visual.border_bottom_width,
                st.visual.border_left_width,
            ],
            basis,
        };
        let b = self.t.b(id);
        if b.has(COLLAPSED) {
            if b.kind == Kind::Table {
                e = Edges {
                    basis,
                    ..Edges::default()
                };
            } else if let Some(c) = self.t.collapsed_border(id) {
                e.border = c.width;
            }
        }
        if matches!(b.kind, Kind::Row | Kind::RowGroup) {
            e = Edges::default();
        }
        if b.kind == Kind::Table && st.text.border_collapse == BorderCollapse::Collapse {
            e.padding = [0.0; 4];
        }
        if self.t.bars != 0.0 {
            let bars = crate::finish::gutter(self.t, id, st);
            for (side, bar) in e.border.iter_mut().zip(bars) {
                *side += bar;
            }
        }
        e
    }

    /// Margins with `auto` as zero: top, right, bottom, left.
    pub fn margins(&self, id: u32, basis: f32) -> [f32; 4] {
        let m = self.st(id).margin();
        [m.top, m.right, m.bottom, m.left].map(|v| finite(v.resolve(basis).unwrap_or(0.0)))
    }

    /// A length, or `None` for keywords and percentages without a basis.
    pub fn length(&self, s: &Dim, basis: Option<f32>) -> Option<f32> {
        let Dim::Length(l) = s else { return None };
        if let LengthPercentage::Calc(_) = l {
            if let Some(c) = s.calc_size() {
                let known = waits(s, basis.is_some()).is_none();
                return known.then(|| finite(c.resolve(0.0, basis.unwrap_or(0.0))));
            }
            if s.within().is_some() {
                return None;
            }
        }
        let v = match (l.to_px(), basis) {
            (Some(px), _) => px,
            (None, Some(b)) => l.resolve(b),
            (None, None) => return None,
        };
        Some(finite(v).max(0.0))
    }

    /// Converts a `width` or `height` value to the border box. Scrollbars take
    /// their room, which is in the edges, from the content.
    pub fn border_box(st: &ComputedStyle, v: f32, edges: f32, bars: f32) -> f32 {
        match st.layout.box_sizing {
            BoxSizing::ContentBox => (v + edges - bars).max(edges),
            BoxSizing::BorderBox => v.max(edges),
        }
    }

    /// Border box width for a `width`-like value; `None` for `auto` and `none`.
    pub fn width_value(
        &mut self,
        id: u32,
        s: &Dim,
        basis: Option<f32>,
        avail: f32,
        e: &Edges,
    ) -> Option<f32> {
        match s {
            Dim::Auto | Dim::None => None,
            Dim::Length(LengthPercentage::Calc(_)) if s.calc_size().is_some() => {
                self.calculated_width(id, s, basis, avail, e)
            }
            Dim::Length(_) => {
                let outer = |v: f32| {
                    let bars = crate::finish::gutter(self.t, id, self.st(id));
                    let halves = self.outer_halves(id);
                    let edges = e.x() + halves[1] + halves[3];
                    Self::border_box(self.st(id), v, edges, bars[1] + bars[3])
                };
                let Some((function, l)) = s.within() else {
                    return self.length(s, basis).map(outer);
                };
                let v = finite(l.to_px().or(basis.map(|b| l.resolve(b)))?).max(0.0);
                let m = self.margins(id, basis.unwrap_or(0.0));
                let v = (v - m[1] - m[3]).max(e.x());
                if function == Within::Stretch {
                    return Some(v);
                }
                let (min, max) = self.content_sizes_in(id, e);
                Some(max.min(v.max(min)))
            }
            Dim::MinContent => Some(self.content_sizes_in(id, e).0),
            Dim::MaxContent => Some(self.content_sizes_in(id, e).1),
            Dim::FitContent => {
                let (min, max) = self.content_sizes_in(id, e);
                Some(max.min(avail.max(min)))
            }
            Dim::Stretch => Some(avail.max(e.x())),
        }
    }

    /// What a table in the collapsing model has around its content: half of
    /// its outer borders (CSS 2.2 section 17.6.2).
    pub fn outer_halves(&self, id: u32) -> [f32; 4] {
        let b = self.t.b(id);
        match b.kind == Kind::Table && b.has(COLLAPSED) {
            true => self.t.collapsed_border(id).map_or([0.0; 4], |c| c.width),
            false => [0.0; 4],
        }
    }

    pub fn clamp_width(
        &mut self,
        id: u32,
        w: f32,
        basis: Option<f32>,
        avail: f32,
        e: &Edges,
    ) -> f32 {
        let l = &self.st(id).layout;
        let none = |s: &Dim| matches!(s, Dim::Auto | Dim::None);
        if none(&l.min_width) && none(&l.max_width) {
            return w.max(0.0).max(e.x());
        }
        // `fit-content()` stays between the content sizes even if its argument
        // refers to nothing yet.
        let fits = |s: &Dim| matches!(s.within(), Some((Within::FitContent, _)));
        let open = |s: &Dim| waits(s, basis.is_some()) == Some(Waits::Auto);
        let max = match self.width_value(id, &l.max_width, basis, avail, e) {
            _ if open(&l.max_width) => f32::INFINITY,
            None if fits(&l.max_width) => self.content_sizes_in(id, e).1,
            v => v.unwrap_or(f32::INFINITY),
        };
        let min = match self.width_value(id, &l.min_width, basis, avail, e) {
            _ if open(&l.min_width) => {
                let st = self.st(id);
                let by_ratio = st.rare.aspect_ratio.ratio.is_some()
                    && crate::sized::is_auto(&l.width)
                    && !crate::finish::scrolls(st)
                    && self.known_heights(id, e).0.is_some();
                let own = if by_ratio {
                    self.content_sizes(id).0
                } else {
                    e.x()
                };
                self.sized(id, &l.min_width, own, basis, e, 0)
            }
            None if fits(&l.min_width) => self.content_sizes_in(id, e).0,
            v => v.unwrap_or(0.0),
        };
        w.min(max).max(min).max(e.x())
    }

    /// Boxes whose `auto` width comes from their content even in block layout.
    pub fn shrinks(&self, id: u32) -> bool {
        let b = self.t.b(id);
        matches!(b.kind, Kind::Table | Kind::Replaced | Kind::Control)
            || b.has(BUTTON | FLOAT | ABS | ATOMIC)
            || (self.crosses(id) || self.holds_crossing(id))
                && self.st(id).rare.justify_self != Align::Stretch
            || self.block_side(id).is_some()
    }

    /// Used border box width; `avail` is the containing block's width without
    /// the margins.
    pub fn used_width(&mut self, id: u32, basis: f32, avail: f32, e: &Edges) -> f32 {
        let l = &self.st(id).layout;
        let w = match self.width_value(id, &l.width, Some(basis), avail, e) {
            Some(w) => w,
            None if self.t.b(id).kind == Kind::Table => {
                return self.table_width(id, basis, avail, e);
            }
            None if self.shrinks(id) => {
                let (min, max) = self.content_sizes_in(id, e);
                max.min(avail.max(min))
            }
            None => avail,
        };
        let w = self.clamp_width(id, w, Some(basis), avail, e);
        if self.t.b(id).kind == Kind::Table {
            // Tables do not get narrower than their content.
            return w.max(self.content_sizes(id).0);
        }
        w
    }

    /// Height limits of the border box, and the height if it is definite.
    pub fn heights(&self, id: u32, basis: Option<f32>, e: &Edges) -> (Option<f32>, f32, f32) {
        let st = self.st(id);
        let l = &st.layout;
        // Cells count their edges in quirks mode.
        let none = |s: &Dim| matches!(s, Dim::Auto | Dim::None);
        if none(&l.height)
            && none(&l.min_height)
            && none(&l.max_height)
            && !self.contained(id, Contain::SIZE)
        {
            return (None, e.y().max(0.0), f32::INFINITY);
        }
        let whole = self.full_quirks && self.t.b(id).kind == Kind::Cell;
        // Lines that cross those outside of it can be as long as the window.
        let basis = match basis {
            None if self.t.turns && self.crosses(id) => Some(self.window(id).1),
            _ => basis,
        };
        let bars = crate::finish::gutter(self.t, id, st);
        let halves = self.outer_halves(id);
        let v = |s: &Dim| {
            if let Some(h) = self.stretched_height(id, s, basis, e) {
                return Some(h);
            }
            self.length(s, basis).map(|v| match whole {
                true => v.max(e.y()),
                false => Self::border_box(st, v, e.y() + halves[0] + halves[2], bars[0] + bars[2]),
            })
        };
        let v = |s: &Dim, least: bool| match v(s) {
            None if s.calc_size().is_some() => self.calculated_height(id, s, basis, e, least),
            v => v,
        };
        let max = v(&l.max_height, false).unwrap_or(f32::INFINITY);
        let min = v(&l.min_height, true).unwrap_or(0.0).max(e.y());
        let mut h = v(&l.height, false);
        if h.is_none() && self.contained(id, Contain::SIZE) && st.rare.aspect_ratio.ratio.is_none()
        {
            let empty = e.y() + self.empty_size(id).1;
            h = Some(self.sized(id, &l.height, empty, basis, e, 1));
        }
        let h = h.map(|h| h.min(max).max(min));
        (h, min, max.max(min))
    }

    /// The border box height that `stretch` and `stretch()` stand for.
    #[inline(always)]
    pub fn stretched_height(&self, id: u32, s: &Dim, basis: Option<f32>, e: &Edges) -> Option<f32> {
        match s {
            Dim::Stretch | Dim::Length(LengthPercentage::Calc(_)) => {
                self.stretched(id, s, basis, e)
            }
            _ => None,
        }
    }

    #[cold]
    fn stretched(&self, id: u32, s: &Dim, basis: Option<f32>, e: &Edges) -> Option<f32> {
        if !matches!(s, Dim::Stretch) && s.within().is_none() {
            return None;
        }
        // The quirk that percentages look further up is not for these.
        let up = self.t.b(id).parent;
        let quirk = self.full_quirks && id != 0 && !self.t.b(id).has(ABS) && {
            self.t.b(up).kind == Kind::Block
                && up != 0
                && crate::sized::is_auto(&self.st(up).layout.height)
        };
        let basis = basis.filter(|_| !quirk);
        let h = match s {
            Dim::Stretch => basis?,
            Dim::Length(LengthPercentage::Calc(_)) => match s.within()? {
                (Within::Stretch, l) => finite(l.to_px().or(basis.map(|b| l.resolve(b)))?).max(0.0),
                _ => return None,
            },
            _ => return None,
        };
        let m = self.margins(id, e.basis);
        Some((h - m[0] - m[2]).max(e.y()))
    }

    /// Whether a box is as large as if it had no content.
    fn contained(&self, id: u32, how: Contain) -> bool {
        matches!(self.t.b(id).kind, Kind::Block | Kind::Flex | Kind::Grid)
            && (self.st(id).contains().has(how) || self.skips(id))
    }

    /// Whether the content is left out because of where it is.
    fn skips(&self, id: u32) -> bool {
        self.t.skips.on && self.t.skips.skips(self.st(id), self.t.b(id).node)
    }

    /// The size of the content of such a box.
    pub fn empty_size(&self, id: u32) -> (f32, f32) {
        self.t.skips.size(self.st(id), self.t.b(id).node)
    }

    /// What percentage heights in a box without a height of its own refer to if
    /// they look further up; `around` is what its own would.
    pub fn height_through(&self, id: u32, around: Option<f32>) -> Option<f32> {
        if !crate::build::passes_height(self.t.b(id), self.styles, self.full_quirks) {
            return None;
        }
        Some(match self.room_in_viewport(id) {
            Some(h) => (h - self.edges(id, self.window(id).0).y()).max(0.0),
            None => around?,
        })
    }

    /// What percentage heights of a box refer to, as far as that is known
    /// before layout: from styles alone.
    fn height_around(&self, id: u32, depth: u32) -> Option<f32> {
        let b = self.t.b(id);
        if b.has(ABS) || id == 0 || depth > 60 {
            return None;
        }
        let mut p = b.parent;
        while p != 0 && self.t.b(p).kind == Kind::Inline {
            p = self.t.b(p).parent;
        }
        if self.t.b(p).kind == Kind::Grid {
            // The row says it, not the grid.
            use lean_style::{GridTrack, TrackBreadth, TrackSize};
            match &self.st(p).rare.grid_template_rows[..] {
                [] => {}
                [GridTrack::Size(TrackSize::Breadth(b))] => {
                    if let TrackBreadth::Length(LengthPercentage::Px(v)) = b {
                        return Some(finite(*v).max(0.0));
                    }
                }
                _ => return None,
            }
        }
        self.height_inside(p, depth + 1)
    }

    /// The height of the content box, as far as styles tell.
    fn height_inside(&self, id: u32, depth: u32) -> Option<f32> {
        if id == 0 {
            return Some(self.window(0).1);
        }
        let b = self.t.b(id);
        if matches!(
            b.kind,
            Kind::Cell | Kind::Row | Kind::RowGroup | Kind::Table
        ) || self.t.turns && self.crosses(id)
        {
            return None;
        }
        let st = self.st(id);
        let e = self.edges(id, 0.0);
        if b.has(ABS) {
            let h = self.memory.given.get(&id)?;
            return Some((h - e.y()).max(0.0));
        }
        let around = self.height_around(id, depth);
        let (mut h, min, max) = self.heights(id, around, &e);
        if h.is_none() && crate::sized::is_auto(&st.layout.height) {
            h = self.height_through(id, around);
            if h.is_some() {
                return h;
            }
            let w = self.length(&st.layout.width, None);
            h = w
                .and_then(|w| Self::ratio_height(st, w, &e))
                .or_else(|| self.stretched_item(id, around))
                .map(|h| self.sized(id, &st.layout.height, h, around, &e, 1))
                .map(|h| h.min(max).max(min));
        }
        Some((h? - e.y()).max(0.0))
    }

    /// The height of an item that fills the only line of a flex container
    /// that is `around` high inside.
    fn stretched_item(&self, id: u32, around: Option<f32>) -> Option<f32> {
        use lean_style::{Align, FlexWrap, LengthOrAuto};
        let (b, st) = (self.t.b(id), self.st(id));
        let p = b.parent;
        if b.has(ABS) || p == NONE || self.t.b(p).kind != Kind::Flex {
            return None;
        }
        let r = &self.st(p).rare;
        let row = self.lies(p);
        let align = match st.rare.align_self {
            Align::Auto => crate::legacy_box::align(self.st(p)),
            a => a,
        };
        let g = st.margin();
        if !row
            || r.flex_wrap != FlexWrap::Nowrap
            || !matches!(align, Align::Auto | Align::Normal | Align::Stretch)
            || [g.top, g.bottom].contains(&&LengthOrAuto::Auto)
        {
            return None;
        }
        let m = self.margins(id, 0.0);
        Some(around? - m[0] - m[2])
    }

    /// Quirks mode: the height the root element or the body at least has.
    #[inline]
    pub fn room_in_viewport(&self, id: u32) -> Option<f32> {
        match id != 0 && (id == self.t.root || id == self.t.body) {
            true => self.room_at_top(id),
            false => None,
        }
    }

    fn room_at_top(&self, id: u32) -> Option<f32> {
        let (root, body) = (self.t.root, self.t.body);
        // Not if a calculation is made with it.
        let open = |id: u32| {
            let b = self.t.b(id);
            b.kind == Kind::Block && b.in_flow() && self.st(id).layout.height == Dim::Auto
        };
        let w = self.window(root).0;
        let outer = |id: u32| {
            let m = self.margins(id, w);
            m[0] + m[2]
        };
        let mut h = self.window(root).1 - outer(root);
        if !open(root) || !open(id) {
            return None;
        }
        if id == body {
            h -= self.edges(root, w).y() + outer(body);
        }
        Some(h.max(0.0))
    }

    // ----- replaced content and controls -----

    /// Border box of replaced content (CSS 2.2 sections 10.3.2, 10.4, 10.6.2).
    pub fn replaced_size(
        &mut self,
        id: u32,
        basis: Option<f32>,
        basis_h: Option<f32>,
        avail: f32,
    ) -> (f32, f32) {
        let ignore = std::mem::take(&mut self.ignore);
        let st = self.st(id);
        let e = self.edges(id, basis.unwrap_or(0.0));
        let Some(r) = self.t.replaced.get(self.t.b(id).aux as usize).copied() else {
            return (e.x(), e.y());
        };
        let own = st.rare.aspect_ratio;
        let ratio = match own.auto {
            true => r.ratio.or(own.ratio),
            false => own.ratio,
        }
        .filter(|v| v.is_finite() && *v > 0.0);
        let mut l = std::borrow::Cow::Borrowed(&*st.layout);
        if ignore != 0 {
            let l = l.to_mut();
            for (bit, size, min, max) in [
                (1, &mut l.width, &mut l.min_width, &mut l.max_width),
                (2, &mut l.height, &mut l.min_height, &mut l.max_height),
            ] {
                if ignore & bit != 0 {
                    (*size, *min, *max) = (Dim::Auto, Dim::Auto, Dim::None);
                }
            }
        }
        if [&l.width, &l.min_width, &l.max_width]
            .iter()
            .any(|s| waits(s, basis.is_some()).is_some())
        {
            // Without them it is what they are made of.
            self.ignore = ignore | 1;
            let own = self.replaced_size(id, basis, basis_h, avail).0;
            let l = l.to_mut();
            self.replace_waiting(
                [&mut l.width, &mut l.min_width],
                id,
                own,
                basis,
                avail,
                &e,
                0,
            );
            self.replace_waiting([&mut l.max_width], id, own, basis, avail, &e, 0);
        }
        if [&l.height, &l.min_height, &l.max_height]
            .iter()
            .any(|s| waits(s, basis_h.is_some()).is_some())
        {
            self.ignore = ignore | 2;
            let own = self.replaced_size(id, basis, basis_h, avail).1;
            let l = l.to_mut();
            let room = basis_h.unwrap_or(own);
            self.replace_waiting(
                [&mut l.height, &mut l.min_height],
                id,
                own,
                basis_h,
                room,
                &e,
                1,
            );
            self.replace_waiting([&mut l.max_height], id, own, basis_h, room, &e, 1);
        }
        let inner = |v: f32, e: f32| match l.box_sizing {
            BoxSizing::ContentBox => v,
            BoxSizing::BorderBox => (v - e).max(0.0),
        };
        let m = self.margins(id, basis.unwrap_or(0.0));
        let dim = |s: &Dim, b: Option<f32>, e, m: f32| match s.within() {
            None => self.length(s, b).map(|v| inner(v, e)),
            Some((Within::Stretch, l)) => {
                let v = finite(l.to_px().or(b.map(|b| l.resolve(b)))?);
                Some((v.max(0.0) - m - e).max(0.0))
            }
            Some(_) => None,
        };
        let (mx, my) = (m[1] + m[3], m[0] + m[2]);
        let high = |s: &Dim| match s {
            Dim::Stretch => basis_h.map(|b| (b - my - e.y()).max(0.0)),
            s => dim(s, basis_h, e.y(), my),
        };
        let room = (avail - e.x()).max(0.0);
        let mut w = dim(&l.width, basis, e.x(), mx);
        if w.is_none() && matches!(l.width, Dim::Stretch) {
            w = Some(room);
        }
        let h = high(&l.height);
        let (max_w, min_w) = (
            dim(&l.max_width, basis, e.x(), mx).unwrap_or(f32::INFINITY),
            dim(&l.min_width, basis, e.x(), mx).unwrap_or(0.0),
        );
        let (max_h, min_h) = (
            high(&l.max_height).unwrap_or(f32::INFINITY),
            high(&l.min_height).unwrap_or(0.0),
        );
        // Sizes of the content are the natural ones, or what the other given
        // size makes of them.
        let key = |s: &Dim| {
            matches!(s, Dim::MinContent | Dim::MaxContent | Dim::FitContent)
                || matches!(s.within(), Some((Within::FitContent, _)))
        };
        let (mut limits_w, mut limits_h) = ((min_w, max_w), (min_h, max_h));
        if key(&l.min_width) || key(&l.max_width) {
            let own = match (h, ratio) {
                (Some(h), Some(q)) => h.min(max_h).max(min_h) * q,
                _ => r.w.or(r.h.zip(ratio).map(|(h, q)| h * q)).unwrap_or(300.0),
            };
            limits_w = (
                if key(&l.min_width) { own } else { min_w },
                if key(&l.max_width) { own } else { max_w },
            );
        }
        if key(&l.min_height) || key(&l.max_height) {
            let own = match (w, ratio) {
                (Some(w), Some(q)) => w.min(limits_w.1).max(limits_w.0) / q,
                _ => r.h.or(r.w.zip(ratio).map(|(w, q)| w / q)).unwrap_or(150.0),
            };
            limits_h = (
                if key(&l.min_height) { own } else { min_h },
                if key(&l.max_height) { own } else { max_h },
            );
        }
        let cw = |v: f32| v.min(limits_w.1).max(limits_w.0);
        let ch = |v: f32| v.min(limits_h.1).max(limits_h.0);
        let (w, h) = match (w, h) {
            (Some(w), Some(h)) => (cw(w), ch(h)),
            (Some(w), None) => {
                let w = cw(w);
                (w, ch(ratio.map(|q| w / q).or(r.h).unwrap_or(150.0)))
            }
            (None, Some(h)) => {
                let h = ch(h);
                (cw(ratio.map(|q| h * q).or(r.w).unwrap_or(300.0)), h)
            }
            (None, None) => {
                let w = match (r.w, r.h, ratio) {
                    (Some(w), ..) => w,
                    (None, Some(h), Some(q)) => h * q,
                    // It fills the room there is, and asks for none.
                    (None, None, Some(_)) => match basis {
                        Some(_) if room < 1e6 => room,
                        Some(b) => (b - e.x()).max(0.0),
                        // As if there was no ratio, if it wants a part.
                        None if matches!(&l.width, Dim::Length(v) if v.has_percent()) => 300.0,
                        // `taffy` asks for the size to start from, not for
                        // what the content needs.
                        None if room >= 1e6 => 300.0,
                        None => 0.0,
                    },
                    _ => 300.0,
                };
                match ratio {
                    Some(q) => {
                        // Limits keep the ratio as long as they agree.
                        let w = cw(w);
                        let h = ch(w / q);
                        (cw(h * q), h)
                    }
                    None => (cw(w), ch(r.h.unwrap_or(150.0))),
                }
            }
        };
        (finite(w) + e.x(), finite(h) + e.y())
    }

    /// Natural content size of a form control.
    fn control_size(&mut self, id: u32) -> (f32, f32) {
        let b = *self.t.b(id);
        let Some(c) = self.t.controls.get(b.aux as usize).copied() else {
            return (0.0, 0.0);
        };
        if matches!(c.kind, ControlKind::Check | ControlKind::Radio) {
            // For `auto`; with the border, 13 pixels.
            let size = if self.st(id).rare.appearance == Appearance::None { 0.0 } else { 11.0 };
            return (size, size);
        }
        let info = self.texts.index(b.style, self.styles, self.fonts);
        let font = self.font(b.style);
        let by_content = self.sized_by_content(id);
        let mut width = |text: &str| -> f32 {
            let runs = self.texts.shape(info, false, text, self.fonts);
            runs.iter().map(|r| r.advance).sum()
        };
        let (mut w, mut h) = (0.0, c.rows * font.line_height());
        if by_content {
            // There is always room for the caret.
            h = font.line_height();
            if b.first != NONE {
                w = self.content_sizes(b.first).1.ceil();
            }
            if c.kind != ControlKind::Select {
                w = w.max(1.0);
            }
        } else if c.kind == ControlKind::File {
            w = 19.0 * font.size;
        } else if c.cols > 0.0 {
            // About what other browsers make of `size` and `cols`.
            let x = width("x");
            w = match c.kind {
                ControlKind::TextArea => (x * c.cols + 16.0).ceil(),
                _ => x.round() * c.cols + (font.ascent.round() - x.round()).max(0.0),
            };
        } else if c.measure.1 > 0 {
            let (a, n) = (c.measure.0 as usize, c.measure.1 as usize);
            let samples = self.t.text.get(a..a + n).unwrap_or("");
            w = samples.lines().map(&mut width).fold(0.0, f32::max).ceil();
            if c.kind == ControlKind::List {
                w += 20.0;
            }
        } else if b.first != NONE {
            w = self.content_sizes(b.first).1;
        }
        if c.kind == ControlKind::Date && self.arrow(id) {
            w += 20.0;
        }
        if c.kind == ControlKind::Select && self.arrow(id) {
            w += 16.0;
            h += 2.0;
        }
        (w, h)
    }

    /// Whether a control is as large as what is in it, for `field-sizing`.
    pub fn sized_by_content(&self, id: u32) -> bool {
        use ControlKind::*;
        self.st(id).extra().field_sizing == FieldSizing::Content
            && matches!(self.t.controls.get(self.t.b(id).aux as usize), Some(c) if matches!(c.kind, Text | TextArea | Date | Select | File))
    }

    /// Whether a drop-down list looks like one.
    fn arrow(&self, id: u32) -> bool {
        self.st(id).rare.appearance != Appearance::None
    }

    // ----- intrinsic widths -----

    /// Min-content and max-content width of the border box, as if `width`,
    /// `min-width` and `max-width` were not set. Cached.
    pub fn content_sizes(&mut self, id: u32) -> (f32, f32) {
        if let Some(v) = self.memory.content.get(id).filter(|v| !v.0.is_nan()) {
            return *v;
        }
        if self.pause() {
            return (0.0, 0.0);
        }
        let (tried, asked) = (self.tried, self.asked);
        // They are the same wherever the box is asked for them.
        let around = (self.twice, self.reach);
        (self.twice, self.reach) = (0, 0);
        let v = deep(|| self.compute_content_sizes(id));
        (self.twice, self.reach) = around;
        if self.tried != tried {
            // Boxes inside are not where they were placed.
            self.forget(id);
        }
        if self.stopped {
            return (0.0, 0.0);
        }
        self.worked(1);
        let v = (finite(v.0), finite(v.1.max(v.0)));
        if self.asked != asked {
            self.memory.tall.push(id);
        }
        self.memory.content.insert(id, v);
        v
    }

    /// The same with these edges: paddings may be parts of a width that the
    /// content sizes do not know.
    #[inline]
    pub fn content_sizes_in(&mut self, id: u32, e: &Edges) -> (f32, f32) {
        let (min, max) = self.content_sizes(id);
        if self.t.b(id).kind == Kind::Grid && e.basis > 0.0 && self.parts_of_basis(id) {
            // Limits in percent decide about the number of tracks.
            self.repeat_basis = Some(e.basis);
            let v = self.flex_content_sizes(id);
            self.repeat_basis = None;
            // Boxes inside are not where they were placed.
            self.forget(id);
            return v;
        }
        if self.rare(id) & rare::PARTS == 0 {
            return (min, max);
        }
        let p = self.st(id).padding();
        if !(p.left.has_percent() || p.right.has_percent()) {
            return (min, max);
        }
        let more = e.x() - self.edges(id, 0.0).x();
        (min + more, max + more)
    }

    fn parts_of_basis(&self, id: u32) -> bool {
        let st = self.st(id);
        let part = |s: &Dim| matches!(s, Dim::Length(l) if l.has_percent());
        (part(&st.layout.min_width) || part(&st.layout.max_width))
            && crate::flex::repeats(&st.rare.grid_template_columns)
    }

    /// The heights of a box as far as they are known before layout.
    pub fn known_heights(&mut self, id: u32, e: &Edges) -> (Option<f32>, f32, f32) {
        let around = match crate::build::percent_height(self.st(id)) {
            true => {
                self.asked += 1;
                self.height_around(id, 0)
            }
            false => None,
        };
        self.heights(id, around, e)
    }

    fn compute_content_sizes(&mut self, id: u32) -> (f32, f32) {
        let b = *self.t.b(id);
        let e = self.edges(id, 0.0).x();
        if self.contained(id, Contain::INLINE_SIZE) {
            let w = e + self.empty_size(id).0;
            return (w, w);
        }
        let (min, max) = match b.kind {
            Kind::Replaced => {
                let h = match crate::build::percent_height(self.st(id)) {
                    true => {
                        self.asked += 1;
                        self.height_around(id, 0)
                    }
                    false => None,
                };
                let w = self.replaced_size(id, None, h, 0.0).0;
                return (w, w);
            }
            Kind::Control => {
                let w = self.control_size(id).0;
                (w, w)
            }
            Kind::Table => return self.table_content_sizes(id),
            Kind::Flex | Kind::Grid => return self.flex_content_sizes(id),
            _ if b.has(INLINE_KIDS) => {
                let sizes = self.measure_inline(id);
                self.column_sizes(id, sizes)
            }
            _ => {
                let (mut min, mut max) = (0.0f32, 0.0f32);
                let (mut across, columns) = ((0.0f32, 0.0f32), !b.has(BUTTON));
                // Neighbouring floats may share a line.
                let mut floats = 0.0;
                let mut c = b.first;
                while c != NONE {
                    let k = *self.t.b(c);
                    if !k.has(ABS) {
                        let (a, z) = self.contribution(c);
                        if columns && self.st(c).rare.column_span == ColumnSpan::All {
                            across = (across.0.max(a), across.1.max(z));
                            c = k.next;
                            continue;
                        }
                        min = min.max(a);
                        if k.has(FLOAT) {
                            floats += z;
                            max = max.max(floats);
                        } else {
                            floats = if k.has(BFC) { floats } else { 0.0 };
                            max = max.max(z + floats);
                        }
                    }
                    c = k.next;
                }
                let own = self.column_sizes(id, (min, max));
                (own.0.max(across.0), own.1.max(across.1))
            }
        };
        (min + e, max + e)
    }

    /// The content sizes of a multi-column box from those of one column.
    fn column_sizes(&self, id: u32, (min, max): (f32, f32)) -> (f32, f32) {
        let r = &self.st(id).rare;
        if self.t.b(id).has(BUTTON) || self.rare(id) & rare::COLUMNS == 0 {
            return (min, max);
        }
        let gap = crate::columns::columns(self.st(id), 0.0).2;
        let n = r.column_count.unwrap_or(1).clamp(1, 1000) as f32;
        let all = |v: f32| v * n + gap * (n - 1.0);
        match r.column_width {
            // There can be fewer columns than asked for.
            Some(w) if r.column_count.is_none() => (min.min(w), w),
            Some(w) => (min.min(w), all(max.max(w))),
            None => (all(min), all(max)),
        }
    }

    /// What a box adds to its container's min-content and max-content width,
    /// margins included.
    pub fn contribution(&mut self, id: u32) -> (f32, f32) {
        let m = self.margins(id, 0.0);
        let (min, max) = self.outer_sizes(id);
        ((min + m[1] + m[3]).max(0.0), (max + m[1] + m[3]).max(0.0))
    }

    /// Min-content and max-content width of the border box with the width
    /// properties applied.
    pub fn outer_sizes(&mut self, id: u32) -> (f32, f32) {
        let e = self.edges(id, 0.0);
        let l = &self.st(id).layout;
        let (mut min, mut max) = match &l.width {
            s if waits(s, false).is_some() && self.t.b(id).kind != Kind::Replaced => {
                let own = match self.ratio_content(id, &e) {
                    Some(w) => (w, w),
                    None => self.content_sizes(id),
                };
                self.calculated_sizes(id, s, own, &e)
            }
            s @ (Dim::Length(_) | Dim::MinContent | Dim::MaxContent) => {
                match self.width_value(id, s, None, 0.0, &e) {
                    Some(w) => (w, w),
                    None => {
                        // Percentages: replaced content can shrink to nothing.
                        let c = match self.ratio_content(id, &e) {
                            Some(w) => (w, w),
                            None => self.content_sizes(id),
                        };
                        match self.t.b(id).kind {
                            Kind::Replaced | Kind::Control => (e.x(), c.1),
                            _ => c,
                        }
                    }
                }
            }
            _ => {
                let auto = l.width == Dim::Auto;
                match auto.then(|| self.ratio_content(id, &e)).flatten() {
                    Some(w) => (w, w),
                    None => self.content_sizes(id),
                }
            }
        };
        if self.t.b(id).kind == Kind::Table {
            // Columns do not get narrower than their content.
            let c = self.content_sizes(id);
            (min, max) = (min.max(c.0), max.max(c.0));
        }
        if self.t.b(id).kind == Kind::Replaced
            && matches!(&l.max_width, Dim::Length(v) if v.has_percent())
        {
            min = e.x();
        }
        (
            self.clamp_width(id, min, None, 0.0, &e),
            self.clamp_width(id, max, None, f32::MAX, &e),
        )
    }

    /// The width that the height and `aspect-ratio` lead to if nothing is known
    /// about the containing block but perhaps its height.
    fn ratio_content(&mut self, id: u32, e: &Edges) -> Option<f32> {
        let st = self.st(id);
        let q = st.rare.aspect_ratio.ratio?;
        if !(q.is_finite() && q > 0.0)
            || matches!(
                self.t.b(id).kind,
                Kind::Replaced | Kind::Table | Kind::Control
            )
        {
            return None;
        }
        let h = self.known_heights(id, e).0?;
        let st = self.st(id);
        let w = Self::width_by_ratio(st, h, q, e);
        let w = self.least_by_content(id, w, e);
        Some(self.clamp_width(id, w, None, 0.0, e))
    }

    /// A width that comes from the height by a ratio is at least that of the
    /// content (CSS Sizing 4 section 5.1.2), unless `min-width` says something
    /// else or the box is a scroll container.
    fn least_by_content(&mut self, id: u32, w: f32, e: &Edges) -> f32 {
        let open = self.st(id).layout.min_width == Dim::Auto;
        if !open || crate::finish::scrolls(self.st(id)) || self.crosses(id) {
            return w;
        }
        w.max(self.content_sizes_in(id, e).0)
    }

    pub fn width_by_ratio(st: &ComputedStyle, h: f32, q: f32, e: &Edges) -> f32 {
        match st.layout.box_sizing {
            BoxSizing::BorderBox => finite(h * q),
            BoxSizing::ContentBox => finite((h - e.y()).max(0.0) * q) + e.x(),
        }
    }

    /// Fit-content width for boxes sized by their content, margins excluded.
    pub fn fit_width(&mut self, id: u32, basis: f32, avail: f32, e: &Edges) -> f32 {
        if self.t.b(id).kind == Kind::Replaced {
            return self.replaced_size(id, Some(basis), None, avail).0;
        }
        self.used_width(id, basis, avail, e)
    }

    /// The border box width that a given height and `aspect-ratio` lead to if
    /// `width` is `auto`.
    pub fn ratio_width(
        &mut self,
        id: u32,
        h: f32,
        basis: Option<f32>,
        avail: f32,
        e: &Edges,
    ) -> Option<f32> {
        let st = self.st(id);
        let kind = self.t.b(id).kind;
        let q = st.rare.aspect_ratio.ratio?;
        if !crate::sized::is_auto(&st.layout.width)
            || !(q.is_finite() && q > 0.0)
            || matches!(kind, Kind::Replaced | Kind::Table | Kind::Control)
        {
            return None;
        }
        let w = Self::width_by_ratio(st, h, q, e);
        let w = self.least_by_content(id, w, e);
        let w = self.sized(id, &st.layout.width, w, basis, e, 0);
        Some(self.clamp_width(id, w, basis, avail, e))
    }

    /// [`fit_width`](Self::fit_width) for a box in a containing block: the
    /// height counts if there is an `aspect-ratio`.
    pub fn width_in(&mut self, id: u32, cb: Cb, avail: f32, e: &Edges) -> f32 {
        if self.t.b(id).kind == Kind::Replaced {
            return self.replaced_size(id, Some(cb.w), cb.h, avail).0;
        }
        if self.st(id).rare.aspect_ratio.ratio.is_some() {
            if let Some(h) = self.heights(id, cb.h, e).0 {
                if let Some(w) = self.ratio_width(id, h, Some(cb.w), avail, e) {
                    return w;
                }
            }
        }
        if self.crosses(id) && self.st(id).rare.justify_self != Align::Stretch {
            if let Some(w) = self.turned_width(id, cb.h, None, e) {
                let w = self.sized(id, &self.st(id).layout.width, w, Some(cb.w), e, 0);
                return self.clamp_width(id, w, Some(cb.w), avail, e);
            }
        }
        self.fit_width(id, cb.w, avail, e)
    }

    // ----- independent formatting contexts -----

    /// Lays out the inside of a box with a given border box width and sets
    /// its size. `fixed` overrides the height from its style. With `full`
    /// false only the result counts and positions inside are not final.
    pub fn layout_root(&mut self, id: u32, w: f32, fixed: Option<f32>, cb: Cb, full: bool) -> Laid {
        #[cfg(test)]
        crate::tests::LAYOUTS.set(crate::tests::LAYOUTS.get() + 1);
        let b = *self.t.b(id);
        let vague = std::mem::take(&mut self.vague) && fixed.is_some();
        let w = finite(w).max(0.0);
        let e = self.edges(id, cb.w);
        if b.kind == Kind::Replaced {
            let free = std::mem::take(&mut self.natural);
            let h = fixed.unwrap_or_else(|| self.replaced_height(id, w, cb, &e, free));
            self.set_size(id, w, h);
            return Laid {
                h,
                ..Default::default()
            };
        }
        let (mut own, mut min, mut max) = self.heights(id, cb.h, &e);
        let natural = std::mem::take(&mut self.natural);
        if natural {
            let empty = self.contained(id, Contain::SIZE);
            let empty = empty.then(|| e.y() + self.empty_size(id).1);
            (own, min, max) = (empty, e.y(), f32::INFINITY);
        }
        let by_content = fixed.is_none() && !natural && self.rare(id) & rare::BY_CONTENT != 0;
        let two = by_content && self.looks_other(id);
        // Then this may only tell how high it is. Two layouts in each of many
        // boxes in boxes would never end.
        let sure = std::mem::take(&mut self.sure);
        let all = full;
        let full = full && (sure || !two);
        if own.is_none() && fixed.is_none() && !matches!(b.kind, Kind::Cell | Kind::Table) {
            if let Some(h) = Self::ratio_height(self.st(id), w, &e) {
                let size = &self.st(id).layout.height;
                let h = self.sized(id, size, h, cb.h, &e, 1).min(max).max(min);
                if b.has(PCT_H)
                    || crate::finish::scrolls(self.st(id))
                    || crate::sized::has_height(self.st(id))
                {
                    own = Some(h);
                } else {
                    min = h;
                }
            }
        }
        if b.kind == Kind::Cell {
            // Cells grow with their content.
            min = own.take().unwrap_or(0.0).max(min);
        }
        let def = fixed.or(own).map(|h| h.max(e.y()));
        // Only some boxes look different inside when their height changes.
        let sensitive = matches!(
            b.kind,
            Kind::Flex | Kind::Grid | Kind::Table | Kind::Control
        ) || b.has(PCT_H | BUTTON)
            || self.rare(id) & (rare::SHIFTS | rare::COLUMNS | rare::CLAMPS) != 0;
        let relative = self.rare(id) & rare::PARTS != 0;
        let turned = crate::build::turned_content(&b, self.styles);
        let key = Key {
            w,
            h: def.filter(|_| sensitive),
            min_h: match def {
                None if sensitive => min,
                Some(_) if sensitive && vague => -1.0,
                _ => 0.0,
            },
            max_h: if sensitive && def.is_none() {
                max
            } else {
                f32::INFINITY
            },
            basis: if relative { cb.w } else { 0.0 },
            through: match def {
                // How long vertical lines can get.
                None if turned => cb.h,
                None if b.has(PCT_H) => self.height_through(id, cb.h),
                _ => None,
            },
            depth: Depth::default(),
        };
        // Vertical lines are laid out more than once for each time that what is
        // around them is.
        let keep = self.probing > 0 || b.has(PCT_H) || self.memory.all || self.t.turns;
        let known = self
            .memory
            .memo
            .get(id)
            .filter(|m| !full || m.placed.is_some_and(|p| p.asks(&key)))
            .and_then(|m| {
                self.memo_of(m, |s| {
                    s.key.asks(&key) && self.fits(s.key.depth) && (!full || m.placed == Some(s.key))
                })
            })
            .map(|i| self.memory.memos[i as usize]);
        let laid = match known {
            Some(known) => {
                self.reuse(known.key.depth);
                known.laid
            }
            None => {
                if self.pause() {
                    return Laid::default();
                }
                #[cfg(test)]
                LAID.with(|n| n.set(n.get() + 1));
                let outer = self.across.take();
                // Rare, and large to move.
                let clamp = match self.clamp.is_some() {
                    true => self.clamp.take(),
                    false => None,
                };
                let reach = self.enter();
                let laid = deep(|| self.layout_inside(id, key, &e, full));
                let depth = self.leave(reach);
                self.across = outer;
                if clamp.is_some() || self.clamp.is_some() {
                    self.clamp = clamp;
                }
                if self.stopped {
                    // Some of what is inside has moved.
                    let partial = std::mem::take(&mut self.memory.partial);
                    self.forget(id);
                    self.memory.partial = partial;
                    return Laid::default();
                }
                if keep {
                    self.remember(id, Key { depth, ..key }, laid, full);
                }
                laid
            }
        };
        let h = match def {
            // Tables grow with their content, and captions come on top.
            _ if by_content => {
                let limits = (min, max);
                let h = self.height_by_content(id, def, laid.h, limits, cb.h, &e);
                match b.kind {
                    Kind::Table => h.max(laid.h),
                    Kind::Block | Kind::Flex | Kind::Grid | Kind::Control => h,
                    _ => def.unwrap_or(h),
                }
            }
            _ if b.kind == Kind::Table => laid.h.max(min),
            Some(h) => h,
            None => laid.h.min(max).max(min),
        };
        if two && (h - def.unwrap_or(laid.h)).abs() > 0.01 {
            return self.layout_root(id, w, Some(h), cb, all);
        }
        if all && !full {
            self.sure = true;
            return self.layout_root(id, w, None, cb, all);
        }
        self.set_size(id, w, h);
        Laid {
            h,
            content: laid.h,
            ..laid
        }
    }

    /// Whether a box with a height that `calc-size()` makes of that of its
    /// content looks different inside if it is that high.
    #[cold]
    fn looks_other(&self, id: u32) -> bool {
        let (b, st) = (self.t.b(id), self.st(id));
        // Lines are broken as if the height was not known.
        let wraps = b.kind == Kind::Flex
            && st.rare.flex_wrap != lean_style::FlexWrap::Nowrap
            && !self.lies(id);
        (crate::sized::has_height(st) || st.rare.aspect_ratio.ratio.is_some())
            && !wraps
            && (matches!(b.kind, Kind::Flex | Kind::Grid | Kind::Control)
                || b.has(BUTTON)
                || crate::build::content_shift(st).is_some())
    }

    /// Puts a legend onto the upper border of its fieldset and returns how
    /// much room it takes below that.
    fn place_legend(&mut self, id: u32, w: f32, outer: &Edges, full: bool) -> f32 {
        let cw = (w - outer.x()).max(0.0);
        let e = self.edges(id, cw);
        let m = self.margins(id, cw);
        let avail = cw - m[1] - m[3];
        let own = match &self.st(id).layout.width {
            s if crate::sized::is_auto(s) => {
                let (min, max) = self.outer_sizes(id);
                max.min(avail.max(min))
            }
            _ => self.used_width(id, cw, avail, &e),
        };
        let h = self
            .layout_root(id, own, None, Cb { w: cw, h: None }, full)
            .h;
        let x = match self.st(self.t.b(id).parent).text.direction {
            lean_style::Direction::Rtl => w - outer.right() - m[1] - own,
            _ => outer.left() + m[3],
        };
        let border = outer.border[0];
        let b = self.t.m(id);
        (b.x, b.y) = (x, ((border - h) / 2.0).max(0.0));
        (h - border).max(0.0)
    }

    /// The first of a box's results that fits.
    fn memo_of(&self, m: &Memo, mut fits: impl FnMut(&Known) -> bool) -> Option<u32> {
        let mut at = m.first;
        while let Some(s) = self.memory.memos.get(at as usize) {
            if fits(s) {
                return Some(at);
            }
            at = s.next;
        }
        None
    }

    fn remember(&mut self, id: u32, key: Key, laid: Laid, full: bool) {
        self.worked(1);
        let mut m = self.memory.memo.get(id).copied().unwrap_or(Memo::NONE);
        m.placed = full.then_some(key);
        let mut old = self.memo_of(&m, |s| s.key == key);
        if old.is_none() && m.len == MEMOS {
            // The newest comes first.
            let mut skip = MEMOS - 1 - m.turn;
            old = self.memo_of(&m, |_| {
                skip = skip.wrapping_sub(1);
                skip == u8::MAX
            });
            // The height of the content is asked for again and again, others
            // only from outside.
            let open = |i: u32| self.memory.memos[i as usize].key.h.is_none();
            if key.h.is_some() && old.is_some_and(open) {
                old = self.memo_of(&m, |s| s.key.h.is_some()).or(old);
            }
            m.turn = (m.turn + 1) % MEMOS;
        }
        match old {
            Some(i) => {
                let s = &mut self.memory.memos[i as usize];
                (s.key, s.laid) = (key, laid);
            }
            None => {
                let next = m.first;
                let known = Known { key, laid, next };
                let memory = &mut self.memory;
                let at = memory.unused.wrapping_sub(1);
                match memory.memos.get_mut(at as usize) {
                    Some(k) => {
                        memory.unused = k.next.wrapping_add(1);
                        *k = known;
                        m.first = at;
                    }
                    None => {
                        m.first = memory.memos.len() as u32;
                        memory.memos.push(known);
                    }
                }
                m.len += 1;
            }
        }
        self.memory.memo.insert(id, m);
    }

    /// Positions inside the box were changed from outside.
    pub fn forget(&mut self, id: u32) {
        if let Some(m) = self.memory.memo.get_mut(id) {
            m.placed = None;
        }
        self.memory.forget_partial(id);
        self.memory.forget_lines(id);
    }

    pub fn set_size(&mut self, id: u32, w: f32, h: f32) {
        let b = self.t.m(id);
        b.w = finite(w).max(0.0);
        b.h = finite(h).max(0.0);
    }

    fn replaced_height(&mut self, id: u32, w: f32, cb: Cb, e: &Edges, free: bool) -> f32 {
        self.ignore = 2 * u8::from(free);
        let (rw, rh) = self.replaced_size(id, Some(cb.w), cb.h, w);
        if (rw - w).abs() < 0.01 {
            return rh;
        }
        // The width was changed by the container (flex, insets).
        let l = &self.st(id).layout;
        let ratio = (rw - e.x()) / (rh - e.y());
        let given = self
            .length(&l.height, cb.h)
            .or_else(|| self.stretched_height(id, &l.height, cb.h, e));
        if given.is_some() && !free || !(ratio.is_finite() && ratio > 0.0) {
            return rh;
        }
        (w - e.x()).max(0.0) / ratio + e.y()
    }

    fn layout_inside(&mut self, id: u32, key: Key, e: &Edges, full: bool) -> Laid {
        let b = *self.t.b(id);
        if crate::build::turned_content(&b, self.styles) {
            return self.layout_turned(id, &key, e, full);
        }
        match b.kind {
            Kind::Flex | Kind::Grid => {
                return self.layout_flex(id, key.w, key.h, (key.min_h, key.max_h), key.basis, full);
            }
            Kind::Table => return self.layout_table(id, key.w, key.h, e, full),
            Kind::Control => return self.layout_control(id, key.w, key.h, e, full),
            _ => {}
        }
        if self.rare(id) & rare::COLUMNS != 0 && !b.has(BUTTON) {
            let max = self.heights(id, None, e).2;
            return self.layout_columns(id, key.w, key.h, max, e);
        }
        let mut fl = Flow::new(e.top());
        if b.first != NONE && !b.has(INLINE_KIDS) && self.t.b(b.first).extra & LEGEND != 0 {
            fl = Flow::new(e.top() + self.place_legend(b.first, key.w, e, full));
        }
        let inner = key.h.filter(|_| key.min_h >= 0.0);
        let inner = inner.map(|h| (h - e.y()).max(0.0)).or(key.through);
        fl.start = b.kind == Kind::Cell && self.full_quirks;
        let cw = (key.w - e.x()).max(0.0);
        if b.kind == Kind::Block && self.rare(id) & rare::CLAMPS != 0 {
            let room = key.h.unwrap_or(key.max_h) - e.bottom();
            let room = room.is_finite().then_some(room);
            let left = e.left();
            self.flow_clamped(id, &mut fl, room, full, &mut |en, fl, full| {
                en.flow_inside(id, fl, 0.0, left, cw, inner, full)
            });
        } else {
            self.flow_inside(id, &mut fl, 0.0, e.left(), cw, inner, full);
        }
        if b.kind == Kind::Cell {
            fl.strut.end_of_cell();
        }
        fl.settle();
        let mut h = fl.y;
        if b.kind != Kind::Block || !crate::clamp::holds_floats(self.st(id)) {
            h = h.max(fl.floats.bottom());
        }
        let extra = &mut self.t.m(id).extra;
        *extra &= !FLOATED;
        if !fl.floats.is_empty() {
            *extra |= FLOATED;
        }
        if b.has(MARKER) && fl.first.is_none() {
            h = h.max(e.top() + self.font(b.style).line_height());
        }
        let h = h + e.bottom();
        let mut out = Laid {
            h,
            first: fl.first,
            last: fl.last,
            ..Default::default()
        };
        let shift = match b.has(BUTTON) {
            true => Some(0.5),
            false if b.kind == Kind::Block && self.rare(id) & rare::SHIFTS != 0 => {
                crate::build::content_shift(self.st(id))
            }
            false => None,
        };
        if let Some(part) = shift.filter(|v| *v > 0.0) {
            let spare = (key.h.unwrap_or(key.min_h) - h) * part;
            let up = || key.h.is_some() && self.st(id).rare.align_content.is_unsafe();
            if spare > 0.0 || spare < 0.0 && up() {
                if full {
                    self.shift_inside(id, spare);
                }
                out.first = out.first.map(|v| v + spare);
                out.last = out.last.map(|v| v + spare);
            }
        }
        out
    }

    /// Value text of a control, centred in one-line controls.
    fn layout_control(&mut self, id: u32, w: f32, h: Option<f32>, e: &Edges, full: bool) -> Laid {
        let b = *self.t.b(id);
        let mut natural = self.control_size(id).1;
        let button = self
            .t
            .controls
            .get(b.aux as usize)
            .is_some_and(|c| c.kind == ControlKind::File && c.parts[0] != NONE);
        if h.is_none() && b.first != NONE && (button || self.sized_by_content(id)) {
            let cw = (w - e.x()).max(0.0);
            let c = self.layout_root(b.first, cw, None, Cb { w: cw, h: None }, false);
            natural = natural.max(c.h);
        }
        let kind = self.t.controls.get(b.aux as usize).map(|c| c.kind);
        let inner = h.map_or(natural, |h| (h - e.y()).max(0.0));
        let font = self.font(b.style);
        let area = matches!(kind, Some(ControlKind::TextArea | ControlKind::List));
        let space = if area {
            0.0
        } else {
            (inner - font.line_height()) / 2.0
        };
        if b.first != NONE {
            let cw = (w - e.x()).max(0.0);
            let cb = Cb { w: cw, h: None };
            let c = self.layout_root(b.first, cw, None, cb, full);
            let y = if area { 0.0 } else { (inner - c.h) / 2.0 };
            let inset = match kind {
                Some(ControlKind::Select) if self.arrow(id) => 4.0,
                _ => 0.0,
            };
            let c = self.t.m(b.first);
            (c.x, c.y) = (e.left() + inset, e.top() + y);
        }
        let base = match kind {
            Some(
                ControlKind::Text
                | ControlKind::Date
                | ControlKind::Select
                | ControlKind::File
                | ControlKind::Push,
            ) => Some(e.top() + space + font.above),
            // These stand on the baseline without their margin.
            Some(ControlKind::Check | ControlKind::Radio) => Some(h.unwrap_or(natural + e.y())),
            // Only those that ask for one have a line.
            Some(ControlKind::TextArea)
                if self.st(id).extra().baseline_source != BaselineSource::Auto =>
            {
                Some(e.top() + font.above)
            }
            _ => None,
        };
        let more = match b.first {
            NONE => 0.0,
            first if area => (self.t.b(first).h - font.line_height()).max(0.0),
            _ => 0.0,
        };
        Laid {
            h: natural + e.y(),
            first: base,
            last: base.map(|v| v + more),
            ..Default::default()
        }
    }

    /// Puts the text `new` where `old` is in a control of the same size.
    /// Returns false if it is not known where that is.
    pub fn place_value(&mut self, id: u32, old: u32, new: u32) -> bool {
        if new == NONE {
            return true;
        }
        let b = *self.t.b(id);
        let e = self.edges(id, 0.0);
        let area =
            self.t.controls.get(b.aux as usize).map(|c| c.kind) == Some(ControlKind::TextArea);
        // One line is in the middle, wherever that is.
        let middle = match (area, old) {
            (true, _) => 0.0,
            (_, NONE) => {
                let natural = self.control_size(id).1;
                let Some(key) = self.memory.placed(id) else {
                    return false;
                };
                e.top() + key.h.map_or(natural, |h| (h - e.y()).max(0.0)) / 2.0
            }
            (_, old) => self.t.b(old).y + self.t.b(old).h / 2.0,
        };
        let w = (b.w - e.x()).max(0.0);
        let c = self.layout_root(new, w, None, Cb { w, h: None }, true);
        let y = if area { e.top() } else { middle - c.h / 2.0 };
        let c = self.t.m(new);
        (c.x, c.y) = (e.left(), y);
        true
    }

    /// Moves everything inside a block container down.
    pub fn shift_inside(&mut self, id: u32, dy: f32) {
        if dy == 0.0 {
            return;
        }
        let b = *self.t.b(id);
        if b.has(INLINE_KIDS) {
            if let Some(ifc) = self.t.ifcs.get(b.aux as usize).copied() {
                let lines = ifc.line_start as usize..ifc.line_end as usize;
                for l in &mut self.t.lines[lines] {
                    l.y += dy;
                    for f in &mut self.t.frags[l.frag_start as usize..l.frag_end as usize] {
                        f.y += dy;
                    }
                }
            }
        }
        // Every box whose frame is `id`: children, also through inline boxes.
        let mut c = b.first;
        while c != NONE {
            let k = *self.t.b(c);
            // Line breaks are only a part of the text; layout does not place
            // them, so they would move once more each time.
            if !matches!(k.kind, Kind::Text | Kind::Break) {
                self.t.m(c).y += dy;
            }
            if k.kind == Kind::Inline && k.first != NONE {
                c = k.first;
                continue;
            }
            let mut at = c;
            c = k.next;
            while c == NONE {
                at = self.t.b(at).parent;
                if at == id || at == NONE {
                    break;
                }
                c = self.t.b(at).next;
            }
        }
        if let Ok(i) = self.t.markers.binary_search_by_key(&id, |m| m.id) {
            self.t.markers[i].baseline += dy;
        }
        self.forget(id);
    }
}
