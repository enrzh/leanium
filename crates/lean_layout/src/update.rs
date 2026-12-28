//! Laying out a page again after small changes.
//!
//! The unit of work is a box that can be exchanged for another one: a block, a
//! flex item, a float, a picture on a line. Its element is built again. A block
//! in a block container is laid out between its neighbours and put in place of
//! the old box; what comes after it is moved. Whether that is enough shows on
//! the way up: every ancestor must simply grow, keep its size, or not notice
//! at all.
//!
//! In all other cases the page is laid out again, but with what the layout
//! before found out ([`Memory`]): only the boxes around a change forget it, so
//! the others are done as soon as they are asked. If only the style of an
//! element is different, and not in a way that leads to other boxes, its boxes
//! get the new style and forget.
//!
//! Replaced boxes stay in the arena until they add up; then the page is laid
//! out from scratch.

use std::collections::{HashMap, HashSet};
use std::rc::Rc;

use lean_dom::{Document, NodeId};
use lean_paint::FontContext;
use lean_style::{
    BorderCollapse, ComputedStyle, Contain, Damage, Display, FieldSizing, LengthOrAuto, Position,
    RestyleResult, Size as Dim, StyleChange, StyleMap, WhiteSpace, WritingMode,
};
use lean_sys::PageVec;

use crate::abs::side_of;
use crate::boxes::*;
use crate::build::{self, Class, Part};
use crate::engine::{Edges, Engine, Inside, Memory, Pace};
use crate::finish::{self, Reach, SLACK};
use crate::flow::{Flow, Strut};
use crate::inline::plain;
use crate::nodes::Nodes;
use crate::slices::Inputs;
use crate::turn::Turn;
use crate::{lay_out, ImageResolver, LayoutResult, Size};

/// Something that happened to a laid out document, for
/// [`LayoutResult::update`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum Change {
    /// The style of an element, as [`StyleMap::restyle`] reports it.
    Style(NodeId, Damage),
    /// A node of any kind was inserted, with everything below it.
    Inserted(NodeId),
    /// A node of any kind was removed, with everything below it.
    Removed {
        /// The node.
        node: NodeId,
        /// The parent it had.
        parent: NodeId,
    },
    /// The content of an element or text node: its text, a loaded picture,
    /// or an attribute that shows, like `value` or `colspan`.
    Content(NodeId),
    /// An element has other children in the flat tree than before, all told:
    /// a slot, or a host that got its shadow root.
    Children(NodeId),
}

impl Change {
    /// The changes to a document together with what they did to its styles.
    pub fn list(changes: &[StyleChange], styles: &RestyleResult) -> Vec<Change> {
        let mut out: Vec<Change> = Vec::with_capacity(changes.len() + styles.changed.len());
        for c in changes {
            match c {
                StyleChange::Attribute { node, name, .. } => {
                    // These only matter through styles.
                    let silent = [
                        "class",
                        "id",
                        "style",
                        "href",
                        "title",
                        "role",
                        "slot",
                        "part",
                        "exportparts",
                    ];
                    let silent = silent.contains(&&**name)
                        || name.starts_with("data-")
                        || name.starts_with("aria-");
                    if !silent {
                        out.push(Change::Content(*node));
                    }
                }
                StyleChange::Inserted { node } => out.push(Change::Inserted(*node)),
                StyleChange::Removed { parent, nodes, .. } => {
                    out.extend(nodes.first().map(|n| Change::Removed {
                        node: *n,
                        parent: *parent,
                    }));
                }
                StyleChange::Text { node } => out.push(Change::Content(*node)),
                StyleChange::ShadowAttached { host: node }
                | StyleChange::SlotChanged { slot: node } => out.push(Change::Children(*node)),
                _ => {}
            }
        }
        out.extend(styles.changed.iter().map(|c| Change::Style(c.0, c.1)));
        out
    }
}

/// What [`LayoutResult::update`] had to do, mildest first.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Updated {
    /// The page looks the same.
    Nothing,
    /// Only colors and the like changed; every position is the same.
    Repainted,
    /// Parts of the page were laid out.
    Relaid,
    /// The whole page was laid out.
    Rebuilt,
}

/// What updates need to find things.
#[derive(Default)]
pub struct Index {
    /// The first box of a node, by arena index.
    nodes: PageVec<u32>,
    /// Positions of styles by address.
    styles: HashMap<usize, u32>,
    /// What is known about the boxes.
    memory: Memory,
    /// Boxes that are not part of the page any more.
    dead: usize,
    first_boxes: usize,
    first_styles: usize,
    /// Lines and what is on them.
    first_lines: usize,
}

impl Index {
    pub fn memory(&self) -> usize {
        self.nodes.bytes() + self.styles.capacity() * 16 + self.memory.bytes()
    }

    /// Keeps what a layout found out, unless it is out of proportion.
    fn keep(&mut self, memory: Memory, boxes: usize) {
        self.memory = match memory.bytes() > boxes * MOST {
            true => {
                let mut new = Memory::keeping();
                new.given = memory.given;
                new
            }
            false => memory,
        };
    }

    /// Makes the boxes from `from` on known.
    fn add(&mut self, t: &Tree, nodes: Nodes, tops: &[NodeId], from: usize) {
        // Nothing around an element in the top layer has it inside.
        let parent = |n: NodeId| nodes.parent(n).filter(|_| !tops.contains(&n));
        let boxes = t.boxes.iter().enumerate().skip(from);
        for (i, b) in boxes.filter(|(_, b)| b.node != 0) {
            let n = self.nodes.get_mut(b.node as usize);
            let Some(n) = n.filter(|n| **n >= HOLLOW) else {
                continue;
            };
            *n = i as u32;
            // Usually the parent was here just before. One without a box may
            // be known from earlier, but the one around it had a box then.
            let mut up = NodeId::from_index(b.node as usize).and_then(parent);
            while let Some(p) = up {
                match self.nodes.get_mut(p.index()) {
                    Some(n) if *n >= HOLLOW => *n = HOLLOW,
                    _ => break,
                }
                up = parent(p);
            }
        }
        for &n in &t.loose {
            // Those around it that have no box either go with it.
            let mut at = NodeId::from_index(n as usize);
            while let Some(n) = at {
                match self.nodes.get_mut(n.index()) {
                    Some(n) if *n == NONE => *n = HOLLOW,
                    _ => break,
                }
                at = parent(n);
            }
        }
    }

    pub fn new(r: &LayoutResult, doc: &Document) -> Self {
        let mut styles = HashMap::with_capacity(r.styles.len());
        for (i, st) in r.styles.iter().enumerate() {
            // These are exchanged without anyone being told.
            if r.moves.owns(i as u32) {
                continue;
            }
            styles.entry(Rc::as_ptr(st) as usize).or_insert(i as u32);
        }
        let mut nodes = PageVec::new();
        nodes.resize(doc.node_capacity() + 1, NONE);
        let mut out = Index {
            nodes,
            styles,
            memory: Memory::keeping(),
            dead: 0,
            first_boxes: r.tree.boxes.len(),
            first_styles: r.styles.len(),
            first_lines: r.tree.lines.len() + r.tree.frags.len(),
        };
        let tops: Vec<NodeId> = r.tree.tops.iter().map(|t| t.node).collect();
        out.add(&r.tree, Nodes { doc, flat: r.flat }, &tops, 0);
        out
    }
}

/// Whether the content goes into columns.
pub fn has_columns(st: &ComputedStyle) -> bool {
    st.rare.column_count.is_some() || st.rare.column_width.is_some()
}

/// Whether what an element in the top layer or something in it has to do with
/// numbers or counters may matter outside, or cannot be told from inside.
fn tells(st: &ComputedStyle, itself: bool) -> bool {
    let item = st.layout.display == Display::ListItem;
    let inside = st.text.list_style_position == lean_style::ListStylePosition::Inside;
    item && (itself || inside && build::numbered(&st.text))
        || build::counts(st)
        || build::shows_counters(st)
}

/// Changes with how far in they are, and for what is gone the parent and the
/// box it had.
type Work = Vec<(usize, Option<(NodeId, u32)>, Change)>;

/// Why a unit cannot be laid out alone.
enum Stop {
    /// This box must be the unit, or contain it.
    Climb(u32, Why),
    /// Lay out the page.
    Page(Why),
}

fn is_vertical(st: &Rc<ComputedStyle>) -> bool {
    st.text.writing_mode != WritingMode::HorizontalTb
}

/// A few words for whoever wonders why updates are slow.
pub type Why = &'static str;

/// In `Index::nodes`: no box, but there are boxes of nodes inside.
const HOLLOW: u32 = NONE - 2;
/// In `Index::nodes`: what is known is about another node.
const STALE: u32 = NONE - 1;

/// More changes to the structure than this are not looked at one by one, unless
/// they are few for the size of the page.
const MANY: usize = 200;
/// On pages with more boxes than this, going through all of them takes longer
/// than looking for a way around it.
const LONG: usize = 4000;
/// What is known about boxes may take this many bytes for each of them.
const MOST: usize = 200;
/// The flags that come from the style of a box, but not its role.
const STYLED: u16 = CLIP | BFC | LAYER;
/// Changes in height below this are rounding.
const TINY: f32 = 0.005;

pub fn update(r: &mut LayoutResult, all: &Inputs, changes: &[Change], viewport: Size) -> Updated {
    let resized = r.viewport != viewport;
    if changes.is_empty() && !resized {
        return Updated::Nothing;
    }
    let mut u = Update::new(r, all, viewport, false);
    let why = match u.apply(changes) {
        Ok(()) => {
            u.run();
            return u.out;
        }
        Err(why) => why,
    };
    // These have no anchors, so nobody needs to know what was picked.
    let before = crate::follow::Before {
        scrolled: std::mem::take(&mut r.scrolled),
        page: r.page_scroll,
        ..Default::default()
    };
    // A page that changes once will change again.
    let skips = std::mem::take(&mut r.tree.skips);
    let (page, memory) = lay_out(
        all.doc, all.map, all.fonts, all.images, r.viewport, true, skips, before,
    );
    *r = page;
    let mut index = Index::new(r, all.doc);
    index.keep(memory, r.tree.boxes.len());
    r.index = Some(Box::new(index));
    r.rebuilt = Some(why);
    Updated::Rebuilt
}

pub struct Update<'a> {
    r: &'a mut LayoutResult,
    doc: &'a Document,
    nodes: Nodes<'a>,
    /// The elements in the top layer, topmost last. For most purposes they are
    /// not in any other element.
    tops: Vec<NodeId>,
    map: &'a StyleMap,
    fonts: &'a FontContext,
    images: &'a dyn ImageResolver,
    pub out: Updated,
    /// The window had this size before.
    old: Size,
    /// The positions of the boxes mean nothing: they were being computed.
    unfinished: bool,
    /// Trims depend on line structure. No unit can be exchanged.
    paint_only: bool,
    /// Elements that were built again, with all their content.
    done: HashSet<NodeId>,
    /// `finish` must run at the end.
    pub finish: bool,
    /// The page must be laid out at the end, from memory where possible.
    pub again: bool,
    /// What numbers and counters show, if that may be different now.
    counts: Option<Counts>,
    /// The last node that was inserted, its container and its box.
    last: Option<(NodeId, u32, u32)>,
    /// Tables whose collapsed borders must be resolved again.
    lines: Vec<u32>,
}

/// Whether a part of a table has the same say in collapsed borders with both
/// styles. Colours are looked up later.
fn same_lines(a: &ComputedStyle, b: &ComputedStyle) -> bool {
    if b.text.border_collapse != BorderCollapse::Collapse {
        return true;
    }
    let of = |s: &ComputedStyle| {
        let v = &s.visual;
        (
            [
                v.border_top_width,
                v.border_right_width,
                v.border_bottom_width,
                v.border_left_width,
            ],
            [
                v.border_top_style,
                v.border_right_style,
                v.border_bottom_style,
                v.border_left_style,
            ],
            s.text.direction,
        )
    };
    of(a) == of(b)
}

/// See [`Part`].
#[derive(Default)]
struct Counts {
    numbers: HashMap<u32, i32>,
    texts: HashMap<u64, Vec<Box<str>>>,
}

impl Counts {
    fn new(shown: &build::Shown) -> Self {
        let mut out = Counts::default();
        for (place, t) in &shown.texts {
            out.texts.entry(*place).or_default().push(t.clone());
        }
        out.numbers.extend(shown.inside.iter().copied());
        out
    }
}

/// Lengths of the arenas, to go back to.
struct Mark {
    boxes: usize,
    text: usize,
    ifcs: usize,
    lines: usize,
    frags: usize,
    replaced: usize,
    controls: usize,
    tables: usize,
    markers: usize,
    decos: usize,
    spans: usize,
    collapsed: usize,
    abs: usize,
}

#[derive(Default)]
struct Saved {
    boxes: Vec<(u32, BoxRec, Inside)>,
    markers: Vec<(usize, Marker)>,
    tables: Vec<(usize, TableArea)>,
    /// Columns place their lines even on trial.
    ifcs: Vec<(usize, Ifc)>,
}

impl Saved {
    fn restore(self, t: &mut Tree, memory: &mut Memory) {
        for (id, b, inside) in self.boxes {
            *t.m(id) = b;
            memory.set_inside(id, inside);
        }
        for (i, m) in self.markers {
            t.markers[i] = m;
        }
        for (i, a) in self.tables {
            t.tables[i] = a;
        }
        for (i, a) in self.ifcs {
            t.ifcs[i] = a;
        }
    }
}

/// Result of laying out a row of blocks on trial.
struct Probe {
    ys: Vec<f32>,
    hs: Vec<f32>,
    lead: Option<Strut>,
    trail: Strut,
    /// Bottom of the last solid thing.
    y: f32,
    first: Option<f32>,
    last: Option<f32>,
    beside: bool,
}

/// The container of a unit.
struct Around {
    id: u32,
    e: Edges,
    cw: f32,
    ch: Option<f32>,
    /// Margins inside may collapse with its own.
    open_top: bool,
    open_bottom: bool,
}

fn close(a: f32, b: f32) -> bool {
    (a - b).abs() < TINY
}

fn has_percent_padding(st: &ComputedStyle) -> bool {
    let p = st.padding();
    [p.top, p.right, p.bottom, p.left]
        .iter()
        .any(|v| v.has_percent())
}

fn keyword_width(st: &ComputedStyle) -> bool {
    let l = &st.layout;
    let key = |s: &Dim| {
        matches!(s, Dim::MinContent | Dim::MaxContent | Dim::FitContent)
            || s.within().is_some()
            || s.calc_size().is_some()
    };
    key(&l.width) || key(&l.min_width) || key(&l.max_width)
}

impl<'a> Update<'a> {
    /// Changes will be made to `r`, whose size becomes `viewport`.
    pub fn new(
        r: &'a mut LayoutResult,
        all: &Inputs<'a>,
        viewport: Size,
        unfinished: bool,
    ) -> Self {
        let old = std::mem::replace(&mut r.viewport, viewport);
        let resized = old != viewport || unfinished;
        let moved = r.moves.forget();
        Update {
            nodes: Nodes {
                doc: all.doc,
                flat: r.flat,
            },
            r,
            tops: Vec::new(),
            doc: all.doc,
            map: all.map,
            fonts: all.fonts,
            images: all.images,
            out: if resized {
                Updated::Relaid
            } else {
                Updated::Nothing
            },
            old,
            unfinished,
            paint_only: false,
            done: HashSet::new(),
            finish: moved,
            // What does not depend on the size is remembered.
            again: resized,
            counts: None,
            last: None,
            lines: Vec::new(),
        }
    }

    fn b(&self, id: u32) -> &BoxRec {
        self.r.tree.b(id)
    }

    fn st(&self, id: u32) -> &ComputedStyle {
        &self.r.styles[self.b(id).style as usize]
    }

    fn index(&mut self) -> &mut Index {
        self.r.index.get_or_insert_with(Default::default)
    }

    fn box_of(&self, node: NodeId) -> u32 {
        let i = self.r.index.as_ref();
        let id = i.and_then(|i| i.nodes.get(node.index()).copied());
        id.filter(|i| *i < HOLLOW).unwrap_or(NONE)
    }

    fn node_of(&self, id: u32) -> Option<NodeId> {
        let n = self.b(id).node;
        NodeId::from_index(n as usize).filter(|_| n != 0)
    }

    /// Puts the changes into the tree. Fails if the whole page must be laid
    /// out.
    pub fn apply(&mut self, changes: &[Change]) -> Result<(), Why> {
        if self.r.tree.boxes.len() < 2 {
            return Err("empty page");
        }
        if self.r.flat != self.map.is_flat() {
            return Err("first shadow tree");
        }
        if self.r.tree.bars != self.map.scrollbar_room() {
            return Err("other scrollbars");
        }
        if self.r.tree.counter_styles != *self.map.counter_styles() {
            return Err("other counter styles");
        }
        if self.b(0).kind == Kind::Flex {
            return Err("vertical page");
        }
        if !self.r.tree.trims.is_empty() || crate::trims::any(self.map.styles()) {
            if self.again
                || !self.r.tree.tops.is_empty()
                || !self.map.top_layer().is_empty()
                || !changes
                    .iter()
                    .all(|c| matches!(c, Change::Style(_, d) if *d < Damage::Relayout))
            {
                return Err("trimmed lines");
            }
            self.paint_only = true;
        }
        let first = self.r.index.is_none();
        if first {
            self.r.index = Some(Box::new(Index::new(self.r, self.doc)));
        }
        let (boxes, styles) = (self.r.tree.boxes.len(), self.r.styles.len());
        let nodes = self.doc.node_capacity() + 1;
        let i = self.index();
        if i.nodes.len() < nodes {
            i.nodes.resize(nodes, NONE);
        }
        let lines = i.first_lines;
        if boxes > i.first_boxes * 2 + 2000 || styles > i.first_styles * 2 + 500 {
            return Err("many replaced boxes");
        }
        let many = |t: &Tree| t.lines.len() + t.frags.len() > lines * 2 + 4000;
        if self.unfinished && many(&self.r.tree) {
            // Usually `finish` does that after every update.
            finish::compact(&mut self.r.tree);
        }
        if many(&self.r.tree) {
            return Err("many replaced lines");
        }

        // Nodes that are gone, or were moved, lose their boxes first: their
        // ids may be in use again.
        let mut work = Vec::new();
        let mut hollow = false;
        // What such a node is now says nothing about the one before.
        let mut reused = HashSet::new();
        for c in changes.iter().filter(|_| first) {
            if let Change::Inserted(n) = *c {
                reused.extend(self.nodes.descendants(n).chain([n]));
            }
        }
        for c in changes {
            if let Change::Removed { node, parent } = *c {
                let parent = self.host_or(parent);
                let mut id = self.box_of(node);
                if id != NONE {
                    let own = self.subtree(id);
                    self.release(own.into_iter());
                } else if first && (reused.contains(&node) || !self.doc.is_text(node))
                    || self.index().nodes.get(node.index()) == Some(&HOLLOW)
                {
                    (id, hollow) = (HOLLOW, true);
                }
                work.push((0, Some((parent, id)), *c));
            }
        }
        let (left, moved) = self.raise(changes, first, &mut work);
        // Nothing is known yet about nodes that are new here.
        for c in changes {
            let (Change::Inserted(node) | Change::Children(node)) = *c else {
                continue;
            };
            let own = matches!(c, Change::Inserted(_)).then_some(node);
            if self.doc.is_alive(node) {
                for n in self.nodes.descendants(node).chain(own) {
                    if let Some(v) = self.index().nodes.get_mut(n.index()) {
                        *v = if *v < HOLLOW { STALE } else { NONE };
                    }
                }
            }
        }
        if hollow {
            for w in &mut work {
                if let Some((parent, id @ HOLLOW)) = &mut w.1 {
                    if !self.orphans(*parent) {
                        *id = NONE;
                    }
                }
            }
        }
        let live = self.r.tree.boxes.len() - self.index().dead;
        let styled = changes.iter().filter(|c| matches!(c, Change::Style(..)));
        let few = live > LONG && styled.take(9).count() < 9;
        let mut paint = Vec::new();
        let letters = !self.r.tree.lettered.is_empty()
            || self.map.has_first_letters()
            || self.map.has_first_lines();
        let whole = letters || self.r.tree.turns || self.map.styles().iter().any(is_vertical);
        for c in changes {
            if matches!(c, Change::Style(n, _) if left.contains(n)) {
                continue;
            }
            if let (Change::Style(n, _), true) = (*c, whole) {
                // The styles of boxes there are not those of the elements.
                if let Some(top) = self.built_at_once(n)? {
                    let own = top == n;
                    work.push((0, None, if own { *c } else { Change::Content(top) }));
                    continue;
                }
            }
            match *c {
                Change::Removed { .. } => {}
                Change::Style(n, d) if d < Damage::Relayout => paint.push((n, d)),
                Change::Style(n, d) if self.stays(n) && !(few && self.is_small_block(n)) => {
                    paint.push((n, d));
                    self.again = true;
                }
                c => work.push((0, None, c)),
            }
        }
        if self.paint_only && !work.is_empty() {
            return Err("trimmed lines");
        }
        if work.len() > MANY.max(live / 16) {
            return Err("many changes");
        }
        // Those that are closed now, too: what follows was nested in them.
        let odd = self.r.shown.odd_quotes;
        self.count_again(&mut work, moved == Some(true));
        if (odd || self.r.shown.odd_quotes) && (moved.is_some() || !work.is_empty()) {
            return Err("open quotes");
        }
        for w in work.iter_mut().filter(|_| whole) {
            let n = match w.2 {
                Change::Removed { parent, .. } => self.host_or(parent),
                Change::Style(n, _)
                | Change::Inserted(n)
                | Change::Content(n)
                | Change::Children(n) => n,
            };
            match self.built_at_once(n)? {
                // That is a change to the element around it.
                Some(top) if top == n && !matches!(w.2, Change::Removed { .. }) => {}
                Some(top) => (w.1, w.2) = (None, Change::Content(top)),
                None => {}
            }
        }
        // What is further out covers what is inside.
        for w in &mut work {
            let n = match w.2 {
                Change::Removed { parent, .. } => self.host_or(parent),
                Change::Style(n, _)
                | Change::Inserted(n)
                | Change::Content(n)
                | Change::Children(n) => n,
            };
            w.0 = self.ancestors(n).count();
        }
        work.sort_by_key(|w| w.0);
        for (_, gone, c) in work {
            match (gone, c) {
                (Some((parent, id)), _) => self.removed(parent, id)?,
                (_, Change::Content(n) | Change::Children(n)) => self.content(n)?,
                (_, Change::Inserted(n)) => self.element(n, true)?,
                (_, Change::Style(n, _)) => self.element(n, false)?,
                _ => {}
            }
        }
        for (n, d) in paint {
            if !self.covered(n) {
                self.repaint(n, d)?;
            }
        }
        self.settle_tops(moved.is_some())?;
        for id in std::mem::take(&mut self.lines) {
            if self.b(id).extra & DEAD != 0 {
                continue;
            }
            let changed = self.with_engine(|en| en.collapse_again(id));
            for k in changed.ok_or("a large table")? {
                self.forget(k);
            }
        }
        if self.out == Updated::Nothing {
            return Ok(());
        }
        if self.old != self.r.viewport {
            self.forget_viewport();
        }
        self.again &= self.out == Updated::Relaid;
        if self.again && self.st(self.r.root.0).rare.aspect_ratio.ratio.is_some() {
            // Clipping matters then, but the root element's is gone by now.
            return Err("root element with a ratio");
        }
        Ok(())
    }

    /// Does what is left to do after [`apply`](Self::apply).
    fn run(&mut self) {
        if self.out == Updated::Nothing && !self.finish {
            return;
        }
        if self.again {
            self.lay_out();
        }
        let r = &mut *self.r;
        if self.finish {
            r.content = finish::finish(&mut r.tree, &r.styles, r.viewport, true);
        }
        r.complete(self.old != r.viewport);
    }

    /// As in the boxes: those in the top layer are not in other elements.
    #[inline]
    fn parent(&self, n: NodeId) -> Option<NodeId> {
        match !self.tops.is_empty() && self.tops.contains(&n) {
            true => Some(self.doc.root()),
            false => self.nodes.parent(n),
        }
    }

    /// See [`parent`](Self::parent).
    fn ancestors(&self, n: NodeId) -> impl Iterator<Item = NodeId> + use<'_, 'a> {
        std::iter::successors(self.parent(n), |n| self.parent(*n))
    }

    /// Finds the elements in the top layer and takes the boxes away from those
    /// that are not there any more, or must be built again. Those that will
    /// get new boxes are `done`, see [`settle_tops`](Self::settle_tops).
    /// Returns those that left it, and if any did or are new, whether numbers
    /// and counters may be different.
    fn raise(
        &mut self,
        changes: &[Change],
        first: bool,
        work: &mut Work,
    ) -> (Vec<NodeId>, Option<bool>) {
        self.tops = build::raised(self.nodes, self.map, self.images, &self.r.tree.skips);
        let was = std::mem::take(&mut self.r.tree.tops);
        let (mut left, mut moved) = (Vec::new(), None);
        if self.tops.is_empty() && was.is_empty() {
            return (left, moved);
        }
        let fresh: HashSet<NodeId> = changes
            .iter()
            .filter_map(|c| match c {
                Change::Inserted(n) | Change::Children(n) => Some(*n),
                _ => None,
            })
            .collect();
        let nodes = self.nodes;
        let is_new = |n: NodeId| {
            !fresh.is_empty() && nodes.ancestors(n).chain([n]).any(|n| fresh.contains(&n))
        };
        let mut kept = Vec::new();
        for top in was {
            let stays = self.tops.contains(&top.node);
            if stays && !is_new(top.node) {
                kept.push(top);
                continue;
            }
            let counts = self.tells(top.id) || !self.r.shown.counting.is_empty();
            moved = Some(moved == Some(true) || counts);
            let gone = self.subtree(top.id);
            let attached = self.doc.is_alive(top.node)
                && nodes.ancestors(top.node).last() == Some(self.doc.root());
            if !attached {
                self.release(gone.iter().copied());
            }
            self.kill(&gone, usize::MAX);
            if top.behind != NONE {
                self.kill(&[top.behind], usize::MAX);
            }
            if stays {
                continue;
            }
            left.push(top.node);
            let st = self.map.get(top.node).filter(|_| attached);
            let hidden = st.is_none_or(|s| s.layout.display == Display::None);
            if !hidden && !is_new(top.node) {
                work.push((0, None, Change::Inserted(top.node)));
            }
        }
        for node in self.tops.clone() {
            if kept.iter().any(|k| k.node == node) {
                continue;
            }
            self.done.insert(node);
            let mut counts = !self.r.shown.counting.is_empty();
            for n in nodes.descendants(node).chain([node]) {
                let own = [self.map.get(n), self.map.before(n), self.map.after(n)];
                counts |= own.into_iter().flatten().any(|s| tells(s, n == node));
            }
            moved = Some(moved == Some(true) || counts);
            let inserted = |c: &Change| *c == Change::Inserted(node);
            if nodes.parent(node).is_some_and(is_new) || changes.iter().any(inserted) {
                continue;
            }
            // It may have been shown where it is in the document.
            let Some(parent) = nodes.parent(node) else {
                continue;
            };
            let id = self.box_of(node);
            if id != NONE {
                for k in self.subtree(id) {
                    let n = self.b(k).node as usize;
                    if let Some(v) = self.index().nodes.get_mut(n).filter(|v| **v == k) {
                        *v = NONE;
                    }
                }
                let gone = Change::Removed { node, parent };
                work.push((0, Some((parent, id)), gone));
            } else if self.index().nodes.get(node.index()) == Some(&HOLLOW)
                || self.leaves_space(node, parent)
                // Its former children are not known as such any more, nor are
                // those of what is in it if nothing was known until now.
                || fresh.contains(&node)
                || first && changes.iter().any(|c| match c {
                    Change::Children(n) => nodes.ancestors(*n).any(|n| n == node),
                    _ => false,
                })
                || work.iter().filter_map(|w| w.1).any(|(p, id)| {
                    let up = nodes.ancestors(p).chain([p]);
                    id != NONE && up.into_iter().any(|n| n == node)
                })
            {
                work.push((0, None, Change::Content(parent)));
            }
        }
        self.r.tree.tops = kept;
        (left, moved)
    }

    /// Whether a space in a node without a box may be shown next to parts of a
    /// table. Nothing tells whose it is.
    fn leaves_space(&self, node: NodeId, parent: NodeId) -> bool {
        let p = self.box_of(parent);
        let apart = |k: Kind| matches!(k, Kind::Block | Kind::Cell | Kind::Flex | Kind::Grid);
        if p < HOLLOW && apart(self.b(p).kind) {
            return false;
        }
        let mut inside = self.nodes.descendants(node);
        inside.any(|n| self.doc.text(n).is_some_and(|t| !t.is_empty()))
    }

    /// Whether numbers or counters of others may depend on a box in the top
    /// layer.
    fn tells(&self, id: u32) -> bool {
        let all = self.subtree(id);
        all.into_iter().any(|k| tells(self.st(k), k == id))
    }

    /// Builds the boxes of the elements that are new in the top layer and puts
    /// all of them in order.
    fn settle_tops(&mut self, mut changed: bool) -> Result<(), Why> {
        if self.tops.is_empty() && !changed {
            return Ok(());
        }
        let mark = self.mark();
        let was = std::mem::take(&mut self.r.tree.tops);
        let mut now = Vec::with_capacity(self.tops.len());
        for node in self.tops.clone() {
            let mut id = self.box_of(node);
            if id == NONE {
                let (first, flags) = (self.b(0).first, self.b(0).flags);
                let new = self.build_part(0, false, node);
                let root = self.r.tree.m(0);
                (root.first, root.flags) = (first, flags);
                id = new.ok_or("not one box in the top layer")?;
                changed = true;
            }
            let r = &mut *self.r;
            let old = was.iter().find(|t| t.node == node).map(|t| t.behind);
            let old = old.filter(|b| *b != NONE);
            let st = self.map.backdrop(node);
            let st = st.filter(|s| s.layout.display != Display::None);
            let style = st.map(|st| {
                let known = &mut r.index.get_or_insert_with(Default::default).styles;
                let i = *known
                    .entry(Rc::as_ptr(st) as usize)
                    .or_insert_with(|| build::push_style(&mut r.styles, st.clone()));
                build::page_style(&mut r.styles, &mut r.derived, i)
            });
            let styles = &r.styles;
            let same = |a: u32, b: u32| a == b || styles[a as usize] == styles[b as usize];
            let behind = match (old, style) {
                (Some(old), Some(s)) if same(r.tree.b(old).style, s) => old,
                (None, None) => NONE,
                (old, style) => {
                    let from = style.map_or(0, |s| s as usize);
                    let new = style.map(|s| build::backdrop(&mut r.tree, &r.styles, s));
                    build::style_images(&r.styles[from..], self.images, &mut r.images);
                    if let Some(old) = old {
                        self.kill(&[old], usize::MAX);
                    }
                    changed = true;
                    new.unwrap_or(NONE)
                }
            };
            now.push(Top {
                node,
                id,
                behind,
                from: NONE,
            });
        }
        if changed {
            self.r.tree.collapsed.truncate(mark.collapsed);
            self.with_engine(|en| en.collapse_borders(mark.boxes as u32));
            self.register(mark.boxes);
            self.forget(0);
            self.again = true;
            self.out = self.out.max(Updated::Relaid);
        }
        let ids = |t: &Vec<Top>| t.iter().map(|t| t.node).collect::<Vec<_>>();
        if ids(&was) != ids(&now) {
            self.finish = true;
            self.out = self.out.max(Updated::Repainted);
        }
        // Nothing but these comes after the root element's box.
        let root = finish::root_box(&self.r.tree);
        if root != NONE {
            self.r.tree.m(root).next = NONE;
        }
        self.r.tree.tops = now;
        build::link_tops(&mut self.r.tree);
        Ok(())
    }

    /// The outermost element around a node, or the node, whose lines are not
    /// horizontal or whose first letter or line has a style of its own. All of it is
    /// built at once.
    fn built_at_once(&self, node: NodeId) -> Result<Option<NodeId>, Why> {
        let (mut out, mut vertical) = (None, None);
        let letters = &self.r.tree.lettered;
        let has_letters = self.map.has_first_letters();
        let has_lines = self.map.has_first_lines();
        let mut at = Some(node);
        while let Some(n) = at {
            if self.map.get(n).is_some_and(is_vertical) {
                (out, vertical) = (Some(n), Some(n));
            } else if letters.contains(&(n.index() as u32))
                || has_letters && self.map.first_letter(n).is_some()
                || has_lines && self.map.first_line(n).is_some()
            {
                out = Some(n);
            }
            at = self.parent(n);
        }
        let page = |n: NodeId| {
            Some(n) == self.doc.document_element() || self.doc.tag(n) == Some(lean_dom::atoms::BODY)
        };
        match vertical {
            Some(n) if page(n) => Err("vertical page"),
            _ => Ok(out),
        }
    }

    /// The host instead of a shadow root, which is not in the flat tree.
    fn host_or(&self, n: NodeId) -> NodeId {
        match self.r.flat && self.doc.is_shadow_root(n) {
            true => self.doc.shadow_host(n).unwrap_or(n),
            false => n,
        }
    }

    /// Boxes lose their nodes.
    fn release(&mut self, boxes: impl Iterator<Item = u32>) {
        for k in boxes {
            let n = self.b(k).node as usize;
            self.r.scrolled.remove(&(n as u32));
            if let Some(v) = self.index().nodes.get_mut(n).filter(|v| **v == k) {
                *v = NONE;
            }
        }
    }

    /// Something was removed from `parent` that had no box itself. Finds the
    /// boxes that were inside of it and returns whether there are any.
    fn orphans(&mut self, parent: NodeId) -> bool {
        let up = std::iter::once(parent).chain(self.ancestors(parent));
        // Blocks inside of an inline box are next to its pieces.
        let around = |b: &u32| *b != NONE && self.b(*b).kind != Kind::Inline;
        let Some(top) = up.map(|n| self.box_of(n)).find(around) else {
            return true;
        };
        let root = self.doc.root();
        let lost: Vec<u32> = self
            .subtree(top)
            .into_iter()
            .filter(|&k| {
                let n = self.b(k).node as usize;
                let known = self.r.index.as_ref().and_then(|i| i.nodes.get(n));
                let gone = |n: NodeId| !self.nodes.ancestors(n).any(|a| a == root);
                n != 0 && (known >= Some(&STALE) || NodeId::from_index(n).is_none_or(gone))
            })
            .collect();
        // Known, but as nothing: it was moved.
        let loose = self.r.tree.loose.iter().any(|&n| {
            let known = self.r.index.as_ref().and_then(|i| i.nodes.get(n as usize));
            let gone = |n: NodeId| !self.nodes.ancestors(n).any(|a| a == root);
            known >= Some(&STALE) || NodeId::from_index(n as usize).is_none_or(gone)
        });
        let any = !lost.is_empty() || loose;
        self.release(lost.into_iter());
        any
    }

    /// Forgets the few things that refer to the window without it being part
    /// of what is known about them.
    fn forget_viewport(&mut self) {
        if self.doc.quirks_mode() == lean_dom::QuirksMode::Quirks {
            // Both fill it.
            let (root, body) = self.r.root;
            for id in [body, root].into_iter().filter(|id| *id != NONE) {
                self.forget(id);
            }
        }
        // So may the widths of boxes that have a part of its height.
        for id in self.index().memory.tall() {
            if (id as usize) < self.r.tree.boxes.len() && self.b(id).extra & DEAD == 0 {
                self.forget(id);
            }
        }
        if !self.r.tree.turns {
            return;
        }
        // Lines that cross others are as long as the window is high or wide.
        for id in 0..self.r.tree.boxes.len() as u32 {
            let b = self.b(id);
            if b.extra & DEAD == 0 && build::turned_content(b, &self.r.styles) {
                self.forget(id);
            }
        }
    }

    /// Lays out the page with what is known about it.
    fn lay_out(&mut self) {
        reset_absolute(&mut self.r.tree);
        self.with_engine(|en| en.run_again());
        self.r.settle_memory();
        self.finish = true;
    }

    fn with_engine<R>(&mut self, f: impl FnOnce(&mut Engine) -> R) -> R {
        self.r.with_engine(self.doc, self.fonts, None, f)
    }

    /// Something in a box is different: nothing is known about it and those
    /// around it.
    fn forget(&mut self, id: u32) {
        let mut at = id;
        while at != NONE {
            self.index().memory.forget(at);
            at = self.b(at).parent;
        }
    }

    /// Whether numbers or counters can be different after a change.
    fn may_count(
        &self,
        gone: &Option<(NodeId, u32)>,
        c: &Change,
        (above, lost): &(HashSet<NodeId>, bool),
    ) -> bool {
        let counts = |s: &ComputedStyle| {
            s.layout.display == Display::ListItem || build::counts(s) || build::shows_counters(s)
        };
        let boxes = |id: u32| {
            // Blocks inside of an inline box are next to its pieces.
            let split = self.b(id).kind == Kind::Inline && self.b(id).has(NO_START | NO_END);
            let all = self.subtree(id);
            split || all.into_iter().any(|k| counts(self.st(k)))
        };
        let nodes = |n: NodeId| {
            self.nodes.descendants(n).chain([n]).any(|n| {
                let own = [self.map.get(n), self.map.before(n), self.map.after(n)];
                own.into_iter().flatten().any(|s| counts(s))
            })
        };
        match (gone, c) {
            (Some(_), _) if *lost => true,
            (Some((_, NONE)), _) => false,
            (Some((_, HOLLOW)), _) => true,
            (Some((_, id)), _) => boxes(*id),
            (_, Change::Content(n)) => {
                use lean_dom::atoms::{IMG, INPUT, TEXTAREA};
                // Attributes of these say nothing about lists.
                let field = matches!(self.doc.tag(*n), Some(INPUT | TEXTAREA | IMG));
                !self.doc.is_text(*n) && !field
            }
            (_, Change::Inserted(n)) => nodes(*n),
            (_, Change::Style(n, _)) => {
                let index = self.r.index.as_ref();
                let hollow = index.and_then(|i| i.nodes.get(n.index())) == Some(&HOLLOW);
                let id = self.box_of(*n);
                hollow || above.contains(n) || id != NONE && boxes(id) || nodes(*n)
            }
            _ => true,
        }
    }

    /// The elements that changed a counter and those around them, and whether
    /// one of them is gone.
    fn counting<'c>(&self, work: impl Iterator<Item = &'c Change>) -> (HashSet<NodeId>, bool) {
        let (mut above, mut lost) = (HashSet::new(), false);
        let all = &self.r.shown.counting;
        if all.is_empty() {
            return (above, lost);
        }
        // Their numbers may have been in use before.
        let new: HashSet<NodeId> = work
            .filter_map(|c| match c {
                Change::Inserted(n) => Some(*n),
                _ => None,
            })
            .collect();
        for &n in all {
            let mut at = NodeId::from_index(n as usize);
            let mut last = None;
            while let Some(n) = at {
                lost |= new.contains(&n);
                last = at;
                if !above.insert(n) {
                    break;
                }
                at = self.nodes.parent(n);
            }
            lost |= at.is_none() && last != Some(self.doc.root());
        }
        (above, lost)
    }

    /// Finds the numbers and counters that are different after changes to the
    /// structure, and adds their elements to the work.
    #[allow(clippy::type_complexity)]
    fn count_again(
        &mut self,
        work: &mut Vec<(usize, Option<(NodeId, u32)>, Change)>,
        surely: bool,
    ) {
        let counting = self.counting(work.iter().map(|w| &w.2));
        let may = |w: &(_, _, _)| self.may_count(&w.1, &w.2, &counting);
        if !surely && !work.iter().any(may) {
            return;
        }
        let shows = |s: &Rc<ComputedStyle>| {
            s.layout.display == Display::ListItem && build::numbered(&s.text)
                || build::shows_counters(s)
        };
        let known = !self.r.shown.texts.is_empty();
        if !known && !self.map.styles().iter().any(shows) {
            return;
        }
        let new = build::build(self.doc, self.map, self.images, self.r.tree.skips.clone());
        let mut counts = Counts::new(&new.shown);
        let old = Counts::new(&self.r.shown);
        let mut changed = Vec::new();
        for m in &new.tree.markers {
            let n = new.tree.b(m.id).node;
            counts.numbers.insert(n, m.value);
            let t = &new.styles[new.tree.b(m.id).style as usize].text;
            let id = NodeId::from_index(n as usize).map_or(NONE, |n| self.box_of(n));
            let marks = &self.r.tree.markers;
            let was = marks.binary_search_by_key(&id, |m| m.id);
            if was.is_ok_and(|i| marks[i].value != m.value) && build::numbered(t) {
                changed.push(NodeId::from_index(n as usize));
            }
        }
        for &(n, v) in &new.shown.inside {
            if old.numbers.get(&n).is_some_and(|w| *w != v) {
                changed.push(NodeId::from_index(n as usize));
            }
        }
        for (place, t) in &counts.texts {
            if old.texts.get(place) != Some(t) {
                changed.push(build::element_of(*place));
            }
        }
        let changed = changed.into_iter().flatten();
        work.extend(changed.map(|n| (0, None, Change::Content(n))));
        self.r.shown = new.shown;
        self.counts = Some(counts);
    }

    /// The node is in an element that was just built.
    fn covered(&self, node: NodeId) -> bool {
        !self.done.is_empty()
            && (self.done.contains(&node) || self.ancestors(node).any(|n| self.done.contains(&n)))
    }

    /// The node is in the document and in nothing with `display: none`, or
    /// whose content is left out.
    fn rendered(&self, node: NodeId) -> bool {
        let mut at = Some(node);
        while let Some(n) = at {
            if n == self.doc.root() {
                return true;
            }
            if self.doc.is_element(n) {
                let st = self.map.get(n);
                if st.is_none_or(|s| s.layout.display == Display::None) {
                    return false;
                }
                if n != node && st.is_some_and(|s| self.skips(s, n)) {
                    return false;
                }
            }
            at = self.parent(n);
        }
        false
    }

    /// Whether an element has a box without its content.
    fn skips(&self, st: &ComputedStyle, n: NodeId) -> bool {
        let left_out = self.r.tree.skips.skips(st, n.index() as u32);
        left_out && {
            let id = self.box_of(n);
            id != NONE && crate::skip::can_skip(self.b(id).kind)
        }
    }

    /// All boxes in and below a box.
    fn subtree(&self, id: u32) -> Vec<u32> {
        let mut out = vec![id];
        let mut i = 0;
        while let Some(&at) = out.get(i) {
            i += 1;
            if self.b(at).kind != Kind::Text {
                out.extend(self.r.tree.children(at));
            }
        }
        out
    }

    // ----- changes -----

    fn removed(&mut self, parent: NodeId, id: u32) -> Result<(), Why> {
        if self.covered(parent) || !self.rendered(parent) {
            return Ok(());
        }
        let around = self.box_of(parent);
        let holds = self.holds_blocks(around) || self.holds_items(around);
        if id == NONE && (holds || self.holds_rows(around)) {
            // White space between blocks, or something hidden.
            return Ok(());
        }
        if id >= HOLLOW || self.b(id).extra & DEAD != 0 {
            return self.content(parent);
        }
        let b = *self.b(id);
        let p = b.parent;
        // An inline parent is in pieces around it, or there because of it.
        // Parts of tables without rows are not placed at all.
        let plain = matches!(
            self.b(p).kind,
            Kind::Block | Kind::Cell | Kind::Flex | Kind::Grid
        );
        let plain = plain || b.kind == Kind::Row && self.holds_rows(p);
        let direct = around == p && plain && !b.has(ATOMIC);
        if direct && self.exchangeable(id) && !self.is_fieldset(p) {
            let prev = self.prev(p, id, None);
            let next = b.next;
            // Loose text around it may become one piece.
            let loose = |b: u32| b != NONE && self.b(b).node == 0;
            let on_line = self.b(p).has(INLINE_KIDS);
            let merge = match self.holds_items(p) {
                true => loose(prev) || loose(next),
                false => loose(prev) || loose(next) || self.leads(p, id),
            };
            // A group without any row has no place.
            let empty = b.kind == Kind::Row && prev == NONE && next == NONE;
            if on_line || !merge && !empty {
                match self.splice(p, prev, id, None) {
                    Ok(()) => return Ok(()),
                    Err(Stop::Page(why)) => return Err(why),
                    Err(Stop::Climb(..)) => {}
                }
            }
        }
        self.content(parent)
    }

    /// Whether text follows as the first thing in `p` once `id` is gone. What
    /// is out of the flow in front of it becomes a part of it then.
    fn leads(&self, p: u32, id: u32) -> bool {
        let mut kids = self.r.tree.children(p).filter(|k| *k != id);
        kids.find(|k| self.b(*k).in_flow())
            .is_some_and(|k| self.b(k).node == 0)
    }

    /// A node was inserted or has a very different style.
    fn element(&mut self, node: NodeId, new: bool) -> Result<(), Why> {
        let Some(parent) = self.parent(node) else {
            return Ok(());
        };
        if self.covered(node) || !self.rendered(parent) {
            return Ok(());
        }
        if self.map.get(parent).is_some_and(|s| self.skips(s, parent)) {
            return Ok(());
        }
        let old = self.box_of(node);
        if !self.doc.is_element(node) {
            let folds = self.map.get(parent).is_some_and(|s| {
                matches!(s.text.white_space, WhiteSpace::Normal | WhiteSpace::Nowrap)
            });
            let space = |t: &str| folds && t.bytes().all(|b| b.is_ascii_whitespace());
            let idle = match self.doc.text(node) {
                Some(t) => space(t) && self.gap(node).is_some(),
                None => true,
            };
            return if idle { Ok(()) } else { self.content(parent) };
        }
        let st = self.map.get(node);
        let hidden = st.is_none_or(|s| s.layout.display == Display::None);
        if old != NONE {
            if hidden {
                return self.removed(parent, old);
            }
            return self.unit(node);
        }
        // Boxes inside: it was split, or had `display: contents`. In that case
        // it may also have had only generated text, which nobody knows of.
        if self.doc.tag(node) == Some(lean_dom::atoms::BODY) && !hidden {
            return Err("a new body");
        }
        let lone = !new && self.nodes.descendants(node).any(|n| self.box_of(n) != NONE);
        if hidden && !lone && new {
            return Ok(());
        }
        let class = st.map(|s| build::role_of(self.doc, node, s));
        let row = class == Some(Class::Part(Kind::Row));
        let boxed = !matches!(
            class,
            None | Some(Class::Inline | Class::Part(_) | Class::Caption)
        ) || row && self.holds_rows(self.box_of(parent));
        let contents = st.is_some_and(|s| s.layout.display == Display::Contents);
        if !lone && boxed && !contents && !hidden {
            if let Some((p, prev)) = self.gap(node) {
                // Text in front of it would take it in.
                let taken = class != Some(Class::Block)
                    && self.holds_blocks(p)
                    && (prev != NONE && self.b(prev).node == 0 || self.leads(p, NONE));
                if !taken {
                    match self.splice(p, prev, NONE, Some(node)) {
                        Ok(()) => {
                            self.done.insert(node);
                            self.last = Some((node, p, self.box_of(node)));
                            return Ok(());
                        }
                        Err(Stop::Page(why)) => return Err(why),
                        Err(Stop::Climb(..)) => {}
                    }
                }
            }
        }
        self.content(parent)
    }

    /// Something inside a node is different.
    fn content(&mut self, node: NodeId) -> Result<(), Why> {
        if self.covered(node) || !self.rendered(node) {
            return Ok(());
        }
        self.unit(node)
    }

    /// Whether a box is nested so deep that it cannot be exchanged alone, nor any around
    /// it that would have it inside.
    fn is_plain(&self, id: u32) -> bool {
        self.r.tree.plain && id != NONE && build::is_plain(&self.r.derived, self.b(id).style)
    }

    /// Builds the smallest possible unit around a node again.
    fn unit(&mut self, node: NodeId) -> Result<(), Why> {
        if self.paint_only {
            return Err("trimmed lines");
        }
        let mut n = node;
        let mut why = "nothing around it can be exchanged";
        loop {
            let id = self.box_of(n);
            if self.is_plain(id) {
                return Err("something nested very deep");
            }
            if id != NONE && self.exchangeable(id) && self.same_role(id, n) {
                if self.exchange_value(id, n) {
                    self.done.insert(n);
                    return Ok(());
                }
                let p = self.b(id).parent;
                let prev = self.prev(p, id, Some(n));
                match self.splice(p, prev, id, Some(n)) {
                    Ok(()) => {
                        self.done.insert(n);
                        return Ok(());
                    }
                    Err(Stop::Page(why)) => return Err(why),
                    Err(Stop::Climb(to, reason)) => {
                        why = reason;
                        // Never down, or this would not end.
                        let to = self
                            .node_of(to)
                            .filter(|t| self.ancestors(n).any(|a| a == *t));
                        if let Some(t) = to {
                            n = t;
                            continue;
                        }
                    }
                }
            }
            n = self.parent(n).ok_or(why)?;
        }
    }

    /// Puts other text into a field whose size does not depend on it, as
    /// typing does. Returns false if there is more to do.
    fn exchange_value(&mut self, id: u32, node: NodeId) -> bool {
        let b = *self.b(id);
        let fixed = |c: &Control| c.cols > 0.0;
        let was = self.r.tree.controls.get(b.aux as usize).copied();
        let Some(was) = was.filter(|c| b.kind == Kind::Control && fixed(c)) else {
            return false;
        };
        let nowhere = b.w == 0.0 && b.h == 0.0 || self.unfinished;
        let sized = self.st(id).extra().field_sizing != FieldSizing::Fixed;
        if nowhere
            || sized
            || b.has(MARKER)
            || has_percent_padding(self.st(id))
            || self.r.shown.odd_quotes
        {
            return false;
        }
        let mark = self.mark();
        let (p, atomic) = (b.parent, b.has(ATOMIC));
        let (first, flags) = (self.b(p).first, self.b(p).flags);
        let new = self.build_part(p, atomic, node);
        let t = &mut self.r.tree;
        let parent = t.m(p);
        (parent.first, parent.flags) = (first, flags);
        let same = new.is_some_and(|new| {
            let n = t.b(new);
            let c = t.controls.get(n.aux as usize);
            let same = |c: &Control| {
                c.kind == was.kind
                    && c.parts == was.parts
                    && (c.cols, c.rows, c.value) == (was.cols, was.rows, was.value)
                    && c.measure.1 == 0
                    && was.measure.1 == 0
            };
            n.kind == Kind::Control
                && (n.style, n.flags) == (b.style, b.flags)
                && c.is_some_and(same)
        });
        let (Some(new), true) = (new, same) else {
            self.go_back(&mark);
            return false;
        };
        let gone = self.subtree(id);
        let text = self.b(new).first;
        if !self.with_engine(|en| en.place_value(id, b.first, text)) {
            self.go_back(&mark);
            return false;
        }
        // The box itself stays, and with it all that refers to it.
        let r = &mut *self.r;
        let before = finish::walk(&mut r.tree, &r.styles, id, false);
        let t = &mut r.tree;
        t.m(id).first = text;
        if text != NONE {
            t.m(text).parent = id;
        }
        let n = t.m(new);
        (n.node, n.first) = (0, NONE);
        let n_aux = n.aux;
        let hint = t.controls.get(n_aux as usize).map_or(NONE, |c| c.hint);
        t.controls.truncate(mark.controls);
        if let Some(c) = t.controls.get_mut(b.aux as usize) {
            c.hint = hint;
        }
        t.m(new).aux = b.aux;
        self.kill(&gone[1..], mark.abs);
        self.kill(&[new], mark.abs);
        self.register(mark.boxes);
        let r = &mut *self.r;
        let after = finish::walk(&mut r.tree, &r.styles, id, true);
        let within = |r: &Reach| {
            let r = r.0;
            r[0] >= -0.5 && r[1] >= -0.5 && r[2] <= b.w + 0.5 && r[3] <= b.h + 0.5
        };
        let same = |a: &Reach, b: &Reach| a.0 == b.0 || within(a) && within(b);
        self.finish |= !same(&before.0, &after.0) || !same(&before.1, &after.1);
        self.out = self.out.max(Updated::Relaid);
        true
    }

    /// Whether a box can be exchanged for one with the same role without
    /// looking at its siblings.
    fn exchangeable(&self, id: u32) -> bool {
        let b = self.b(id);
        let special = b.extra & (LEGEND | DEAD) != 0 || b.has(CAPTION);
        if b.node == 0 || special || id == self.r.root.0 || id == self.r.root.1 {
            return false;
        }
        if b.parent == NONE || b.parent == 0 {
            return self.node_of(id).is_some_and(|n| self.tops.contains(&n));
        }
        let p = self.b(b.parent);
        match b.kind {
            Kind::Inline | Kind::Text | Kind::Break | Kind::Column | Kind::ColumnGroup => false,
            Kind::Cell => p.kind == Kind::Row,
            Kind::Row => matches!(p.kind, Kind::RowGroup | Kind::Table),
            Kind::RowGroup => p.kind == Kind::Table,
            _ => match p.kind {
                Kind::Flex | Kind::Grid => true,
                Kind::Block | Kind::Cell | Kind::Inline => true,
                _ => b.has(ABS),
            },
        }
    }

    /// Whether an element would get a box of the same role again.
    fn same_role(&self, id: u32, node: NodeId) -> bool {
        let Some(st) = self.map.get(node) else {
            return false;
        };
        if matches!(st.layout.display, Display::None | Display::Contents) {
            return false;
        }
        let new = build::class_of(st);
        match self.holds_items(self.b(id).parent) {
            true => matches!(new, Class::Block | Class::Float | Class::Oof),
            false => new == build::class_of(self.st(id)),
        }
    }

    /// Whether laying out a block between its neighbours is worth a try.
    fn is_small_block(&self, node: NodeId) -> bool {
        let id = self.box_of(node);
        if !self.exchangeable(id) || !self.is_block_in_flow(id) {
            return false;
        }
        let (mut stack, mut n) = (vec![id], 0);
        while let Some(at) = stack.pop() {
            n += 1;
            if n > 500 {
                return false;
            }
            if self.b(at).kind != Kind::Text {
                stack.extend(self.r.tree.children(at).take(500));
            }
        }
        true
    }

    fn is_block_in_flow(&self, id: u32) -> bool {
        let b = self.b(id);
        let part = matches!(b.kind, Kind::Cell | Kind::Row | Kind::RowGroup);
        !part && !b.has(FLOAT | ABS | ATOMIC) && self.holds_blocks(b.parent)
    }

    fn holds_items(&self, p: u32) -> bool {
        p != NONE && matches!(self.b(p).kind, Kind::Flex | Kind::Grid)
    }

    fn is_fieldset(&self, p: u32) -> bool {
        let tag = self.node_of(p).and_then(|n| self.doc.tag(n));
        tag == Some(lean_dom::atoms::FIELDSET)
    }

    /// Whether it is the box of an element for rows.
    fn holds_rows(&self, p: u32) -> bool {
        p != NONE && self.b(p).kind == Kind::RowGroup && self.b(p).node != 0
    }

    fn holds_blocks(&self, p: u32) -> bool {
        p != NONE && p != 0 && {
            let b = self.b(p);
            matches!(b.kind, Kind::Block | Kind::Cell) && !b.has(INLINE_KIDS) && b.node != 0
        }
    }

    /// The box before `id` in `p`.
    fn prev(&self, p: u32, id: u32, node: Option<NodeId>) -> u32 {
        if self.b(p).first == id {
            return NONE;
        }
        // Usually the one of the element before it.
        let node = node.or_else(|| self.node_of(id));
        let mut n = node.and_then(|n| self.nodes.prev(n));
        for _ in 0..4 {
            let Some(k) = n else { break };
            let at = self.box_of(k);
            if at != NONE && self.b(at).next == id {
                return at;
            }
            n = self.nodes.prev(k);
        }
        let mut at = self.b(p).first;
        while at != NONE && self.b(at).next != id {
            at = self.b(at).next;
        }
        at
    }

    /// The container and the box before a node without a box, if there are
    /// only blocks or items around it.
    fn gap(&self, node: NodeId) -> Option<(u32, u32)> {
        let parent = self.parent(node)?;
        let p = self.box_of(parent);
        if self.is_plain(p) {
            return None;
        }
        let items = self.holds_items(p);
        let rows = self.holds_rows(p);
        if !self.holds_blocks(p) && !items && !rows || self.is_fieldset(p) {
            return None;
        }
        if rows && self.doc.is_element(node) {
            let class = self.map.get(node);
            let class = class.map(|s| build::role_of(self.doc, node, s));
            if class != Some(Class::Part(Kind::Row)) {
                return None;
            }
        }
        if crate::build::turned_content(self.b(p), &self.r.styles) {
            return None;
        }
        let blank = |k: NodeId| match self.doc.text(k) {
            Some(t) => t.bytes().all(|b| b.is_ascii_whitespace()) && self.box_of(k) == NONE,
            None => false,
        };
        // Often many nodes are inserted one after the other.
        if let Some((last, q, id)) = self.last.filter(|l| l.1 == p) {
            let mut before = self.nodes.prev(node);
            while before.is_some_and(blank) {
                before = before.and_then(|n| self.nodes.prev(n));
            }
            if before == Some(last) && id != NONE && self.b(id).parent == q {
                return Some((p, id));
            }
        }
        let find = |step: &dyn Fn(NodeId) -> Option<NodeId>| {
            let mut n = step(node);
            while let Some(k) = n {
                n = step(k);
                if self.doc.text(k).is_some() {
                    if !blank(k) {
                        return None;
                    }
                    continue;
                }
                let id = self.box_of(k);
                if id == NONE || self.tops.contains(&k) {
                    let st = self.map.get(k).filter(|_| self.doc.is_element(k));
                    if st.is_some_and(|s| s.layout.display == Display::Contents) {
                        return None;
                    }
                    continue;
                }
                let b = self.b(id);
                let block = b.parent == p && b.kind != Kind::Inline;
                let block = block && (!rows || b.kind == Kind::Row);
                return (block && !b.has(ATOMIC)).then_some(id);
            }
            Some(NONE)
        };
        let mut prev = find(&|n| self.nodes.prev(n))?;
        let next = find(&|n| self.nodes.next(n))?;
        let after = |prev: u32| match prev {
            NONE => self.b(p).first,
            prev => self.b(prev).next,
        };
        let generated = |id: u32| id != NONE && self.b(id).node == 0;
        if prev == NONE && self.map.before(parent).is_some() {
            let first = self.b(p).first;
            if first != next && generated(first) {
                // Without another box it could be the one after the node.
                if next == NONE && self.b(first).next == NONE && self.map.after(parent).is_some() {
                    return None;
                }
                prev = first;
            }
        }
        let end = after(prev);
        let last = next == NONE
            && self.map.after(parent).is_some()
            && generated(end)
            && self.b(end).next == NONE;
        (end == next || last).then_some((p, prev))
    }

    // ----- exchanging boxes -----

    fn mark(&self) -> Mark {
        let t = &self.r.tree;
        Mark {
            boxes: t.boxes.len(),
            text: t.text.len(),
            ifcs: t.ifcs.len(),
            lines: t.lines.len(),
            frags: t.frags.len(),
            replaced: t.replaced.len(),
            controls: t.controls.len(),
            tables: t.tables.len(),
            markers: t.markers.len(),
            decos: t.decos.len(),
            spans: t.spans.len(),
            collapsed: t.collapsed.len(),
            abs: t.abs.len(),
        }
    }

    fn go_back(&mut self, m: &Mark) {
        let t = &mut self.r.tree;
        let boxes = t.boxes.len();
        t.boxes.truncate(m.boxes);
        t.pieces.retain(|id, _| (*id as usize) < m.boxes);
        t.leads.retain(|id, _| (*id as usize) < m.boxes);
        t.hidden.retain(|id| (*id as usize) < m.boxes);
        t.dots.retain(|id, _| (*id as usize) < m.boxes);
        t.cuts.retain(|id, _| (*id as usize) < m.boxes);
        t.text.truncate(m.text);
        t.ifcs.truncate(m.ifcs);
        t.lines.truncate(m.lines);
        t.frags.truncate(m.frags);
        t.replaced.truncate(m.replaced);
        t.controls.truncate(m.controls);
        t.tables.truncate(m.tables);
        t.markers.truncate(m.markers);
        t.decos.truncate(m.decos);
        t.spans.truncate(m.spans);
        t.collapsed.truncate(m.collapsed);
        t.abs.truncate(m.abs);
        // Their numbers will be used again.
        for id in m.boxes..boxes {
            self.index().memory.forget(id as u32);
        }
    }

    /// Puts the box of `node` into `p`, after `prev`, in place of `old`.
    fn splice(&mut self, p: u32, prev: u32, old: u32, node: Option<NodeId>) -> Result<(), Stop> {
        let climb = |why| Err(Stop::Climb(p, why));
        let legend = |n: NodeId| self.doc.tag(n) == Some(lean_dom::atoms::LEGEND);
        if node.is_some_and(legend) && self.is_fieldset(p) {
            return climb("a legend");
        }
        let gone = if old == NONE {
            Vec::new()
        } else {
            self.subtree(old)
        };
        let known = self.counts.take();
        let mut counts = known.unwrap_or_else(|| Counts::new(&self.r.shown));
        self.add_numbers(&gone, &mut counts);
        let items = self.holds_items(p);
        let atomic = old != NONE && self.b(old).has(ATOMIC);

        let mark = self.mark();
        let (first, flags) = (self.b(p).first, self.b(p).flags);
        let mut new = NONE;
        if let Some(node) = node {
            if self.r.shown.odd_quotes {
                return Err(Stop::Page("open quotes"));
            }
            self.counts = Some(counts);
            let built = self.build_part(p, atomic, node);
            let r = &mut *self.r;
            let b = r.tree.m(p);
            (b.first, b.flags) = (first, flags);
            const ROLE: u16 = FLOAT | ABS | ATOMIC;
            let fits = |new: &u32| {
                old == NONE || items || (r.tree.b(*new).flags ^ r.tree.b(old).flags) & ROLE == 0
            };
            match built.filter(fits) {
                Some(id) => {
                    new = id;
                    // It still stands between the pieces of an inline box.
                    if old != NONE && r.tree.b(old).node != 0 && r.tree.b(new).node != 0 {
                        let between = r.tree.b(old).flags & NO_START;
                        r.tree.m(new).flags |= between;
                    }
                }
                None => {
                    self.go_back(&mark);
                    return climb("not one box");
                }
            }
        } else {
            self.counts = Some(counts);
        }
        let Some(percent) = self.percent_inside(p, old, new) else {
            self.go_back(&mark);
            return climb("height in percent");
        };

        let block = |id: u32| id == NONE || self.is_block_in_flow(id);
        let alone = !self.again && !percent && self.holds_blocks(p) && block(old) && block(new);
        let alone = alone && !self.crosses(new, p);
        if alone {
            if let Ok(around) = self.around(p) {
                if self.fit(&around, prev, old, new, &gone, &mark).is_ok() {
                    return Ok(());
                }
            }
        }
        // Tables may have been looked at by then.
        self.r.tree.collapsed.truncate(mark.collapsed);
        self.with_engine(|en| en.collapse_borders(mark.boxes as u32));
        let b = self.r.tree.m(p);
        b.flags = b.flags & !PCT_H | if percent { PCT_H } else { 0 };
        self.link(p, prev, old, new);
        self.kill(&gone, mark.abs);
        self.register(mark.boxes);
        self.forget(p);
        self.note_lines(p);
        self.again = true;
        self.out = self.out.max(Updated::Relaid);
        Ok(())
    }

    /// Has the borders of the table resolved again if `p` is a part of one.
    fn note_lines(&mut self, p: u32) {
        let mut at = p;
        while at != NONE && matches!(self.b(at).kind, Kind::Row | Kind::RowGroup) {
            at = self.b(at).parent;
        }
        if at == NONE || self.b(at).kind != Kind::Table || self.lines.contains(&at) {
            return;
        }
        if self.st(at).text.border_collapse == BorderCollapse::Collapse {
            self.lines.push(at);
        }
    }

    /// Builds the box of `node` as the only one in `p`. `None` if that did not
    /// become one box; what was made is there either way.
    fn build_part(&mut self, p: u32, atomic: bool, node: NodeId) -> Option<u32> {
        let counts = self.counts.take();
        let counts = counts.unwrap_or_else(|| Counts::new(&self.r.shown));
        let styles = self.r.styles.len();
        let r = &mut *self.r;
        let index = r.index.as_mut()?;
        let part = Part {
            tree: &mut r.tree,
            styles: &mut r.styles,
            derived: &mut r.derived,
            known: &mut index.styles,
            root: r.root.0,
            body: r.root.1,
            parent: p,
            atomic,
            raised: &self.tops,
            numbers: &counts.numbers,
            texts: &counts.texts,
        };
        let ok = build::build_part(self.doc, self.map, self.images, part, node);
        build::style_images(&r.styles[styles..], self.images, &mut r.images);
        self.counts = Some(counts);
        let new = r.tree.b(p).first;
        let one = ok && new != NONE && {
            let b = r.tree.b(new);
            b.next == NONE && b.node as usize == node.index()
        };
        one.then_some(new)
    }

    /// Whether `p` has a child with a height in percent when `new` is there
    /// instead of `old`. `None` if that is hard to tell.
    fn percent_inside(&self, p: u32, old: u32, new: u32) -> Option<bool> {
        let quirks = self.doc.quirks_mode() == lean_dom::QuirksMode::Quirks;
        let passes = |b: &BoxRec| b.has(PCT_H) && build::passes_height(b, &self.r.styles, quirks);
        let percent = |id: u32| {
            id != NONE && {
                let b = self.b(id);
                !b.has(ABS) && build::percent_height(self.st(id)) || passes(b)
            }
        };
        let had = self.b(p).has(PCT_H);
        let (was, is) = (percent(old), percent(new));
        if was == is {
            return Some(had);
        }
        // It may concern boxes further out, also those around anonymous ones.
        if quirks || self.b(p).node == 0 || self.b(p).kind == Kind::Inline {
            return None;
        }
        if is {
            return Some(true);
        }
        let mut others = self.r.tree.children(p).filter(|k| *k != old);
        let mut odd = false;
        let any = others.any(|k| {
            let b = self.b(k);
            odd |= b.kind == Kind::Inline || b.node == 0 && b.has(PCT_H);
            b.kind != Kind::Text && percent(k)
        });
        match (any, odd) {
            (true, _) => Some(true),
            (_, true) => None,
            _ => Some(false),
        }
    }

    /// Makes `new` the box after `prev` instead of `old`.
    fn link(&mut self, p: u32, prev: u32, old: u32, new: u32) {
        let next = if old != NONE {
            self.b(old).next
        } else if prev != NONE {
            self.b(prev).next
        } else {
            self.b(p).first
        };
        if new != NONE {
            self.r.tree.m(new).next = next;
        }
        let link = if new == NONE { next } else { new };
        match prev {
            NONE => self.r.tree.m(p).first = link,
            prev => self.r.tree.m(prev).next = link,
        }
    }

    /// Adds the numbers of boxes that nobody counted again.
    fn add_numbers(&self, boxes: &[u32], out: &mut Counts) {
        let marks = &self.r.tree.markers;
        for &id in boxes.iter().filter(|id| self.b(**id).has(MARKER)) {
            if let Ok(i) = marks.binary_search_by_key(&id, |m| m.id) {
                let n = self.b(id).node;
                out.numbers.entry(n).or_insert(marks[i].value);
            }
        }
    }

    /// The inside of a container as its layout saw it.
    fn around(&self, p: u32) -> Result<Around, Stop> {
        let b = self.b(p);
        let st = self.st(p);
        // Whether a legend is special depends on what is next to it.
        let tag = self.node_of(p).and_then(|n| self.doc.tag(n));
        if tag == Some(lean_dom::atoms::FIELDSET)
            || b.has(PCT_H | MARKER)
            // It may not be anywhere, behind lines that were cut off.
            || b.w == 0.0 && b.h == 0.0
            || has_percent_padding(st)
            || st.rare.aspect_ratio.ratio.is_some()
        {
            return Err(Stop::Climb(p, "a container that is special"));
        }
        // Its lines are counted with others.
        let mut up = p;
        while !self.b(up).has(BFC) && self.b(up).parent != NONE {
            up = self.b(up).parent;
        }
        if crate::clamp::clamps(self.st(up)) {
            return Err(Stop::Climb(up, "a container with some of its lines"));
        }
        // Lines across those of the container are as long as it is high.
        if self.r.tree.children(p).any(|k| self.crosses(k, p)) {
            return Err(Stop::Climb(p, "lines across the container"));
        }
        let v = &st.visual;
        let pad = st.padding();
        let px = |l: &lean_style::LengthPercentage| l.resolve(0.0).clamp(0.0, 1e7);
        let mut e = Edges {
            border: [
                v.border_top_width,
                v.border_right_width,
                v.border_bottom_width,
                v.border_left_width,
            ],
            padding: [pad.top, pad.right, pad.bottom, pad.left].map(px),
            basis: 0.0,
        };
        if b.has(COLLAPSED) {
            if let Some(c) = self.r.tree.collapsed_border(p) {
                e.border = c.width;
            }
        }
        let bars = finish::gutter(&self.r.tree, p, st);
        for (side, bar) in e.border.iter_mut().zip(bars) {
            *side += bar;
        }
        // Only relative offsets in percent look at the height, and those are
        // sorted out elsewhere.
        let ch = None;
        Ok(Around {
            id: p,
            e,
            cw: (b.w - e.x()).max(0.0),
            ch,
            open_top: !self.closed(p) && e.top() == 0.0,
            open_bottom: !self.closed(p) && e.bottom() == 0.0,
        })
    }

    /// Whether the content is not at the top if there is more room.
    fn moves_content(&self, id: u32) -> bool {
        let b = self.b(id);
        let aligned = || build::content_shift(self.st(id)).is_some_and(|v| v > 0.0);
        b.has(BUTTON) || b.kind == Kind::Block && b.has(BFC) && aligned()
    }

    /// Whether lines in the box `id` go across those of the container `p`.
    fn crosses(&self, id: u32, p: u32) -> bool {
        let turn = |id: u32| Turn::inside(self.st(id));
        self.r.tree.turns && id != NONE && turn(id).crosses(turn(p))
    }

    fn solid(&self, id: u32) -> bool {
        let b = self.b(id);
        b.h > 0.0 || b.has(BFC)
    }

    /// Remembers what laying boxes out on trial overwrites.
    fn save(&self, ids: &[u32]) -> Saved {
        let mut out = Saved::default();
        let t = &self.r.tree;
        for id in ids.iter().flat_map(|&id| self.subtree(id)) {
            let b = *t.b(id);
            let index = self.r.index.as_ref();
            let inside = index.map(|i| i.memory.inside(id));
            out.boxes.push((id, b, inside.unwrap_or_default()));
            if b.has(MARKER) {
                if let Ok(i) = t.markers.binary_search_by_key(&id, |m| m.id) {
                    out.markers.push((i, t.markers[i]));
                }
            }
            if b.has(INLINE_KIDS) {
                let ifc = t.ifcs.get(b.aux as usize);
                out.ifcs.extend(ifc.map(|i| (b.aux as usize, *i)));
            }
            if b.kind == Kind::Table {
                let area = t.tables.get(b.aux as usize);
                out.tables.extend(area.map(|a| (b.aux as usize, *a)));
            }
        }
        out
    }

    /// Lays the new box out between its neighbours and, if everything around
    /// can stay as it is or move along, puts it there.
    fn fit(
        &mut self,
        a: &Around,
        prev: u32,
        old: u32,
        new: u32,
        gone: &[u32],
        mark: &Mark,
    ) -> Result<(), Stop> {
        let p = a.id;
        let climb = |why| Err(Stop::Climb(p, why));
        // The nearest solid boxes on both sides separate the margins.
        let mut before = Vec::new();
        let mut at = prev;
        while at != NONE {
            if !self.b(at).in_flow() || self.b(at).extra & BESIDE != 0 || before.len() > 16 {
                return climb("before: float, positioned or beside floats");
            }
            before.insert(0, at);
            if self.solid(at) {
                break;
            }
            at = self.prev(p, at, None);
        }
        let head = at == NONE;
        let mut after = Vec::new();
        let mut at = match (old, prev) {
            (NONE, NONE) => self.b(p).first,
            (NONE, prev) => self.b(prev).next,
            (old, _) => self.b(old).next,
        };
        let mut tail = true;
        while at != NONE {
            if !self.b(at).in_flow() || self.b(at).extra & BESIDE != 0 || after.len() > 16 {
                return climb("after: float, positioned or beside floats");
            }
            after.push(at);
            if self.solid(at) {
                tail = false;
                break;
            }
            at = self.b(at).next;
        }
        if old != NONE && self.b(old).extra & BESIDE != 0 {
            return climb("beside floats");
        }
        // Quirks mode drops margins at the edges of the body and of cells.
        if self.doc.quirks_mode() == lean_dom::QuirksMode::Quirks
            && (head && (a.open_top || p == self.r.tree.body)
                || tail && (a.open_bottom || self.b(p).kind == Kind::Cell))
        {
            return climb("quirky margins");
        }
        // Cells and buttons may have moved their content down.
        if head && (self.b(p).kind == Kind::Cell || self.moves_content(p)) {
            return climb("top of a cell or button");
        }
        let percent = |id: u32| {
            let st = self.st(id);
            let i = st.inset();
            st.layout.position == Position::Relative
                && [i.top, i.bottom]
                    .iter()
                    .any(|v| matches!(v, LengthOrAuto::Length(l) if l.has_percent()))
        };
        let all = before.iter().chain(&after).chain([&old, &new]);
        if all.copied().any(|id| id != NONE && percent(id)) {
            return climb("offset in percent");
        }

        let sides: Vec<u32> = before.iter().chain(&after).copied().collect();
        let saved = self.save(&sides);
        let row = |mid: u32| {
            let mid = (mid != NONE).then_some(mid);
            before
                .iter()
                .copied()
                .chain(mid)
                .chain(after.iter().copied())
                .collect::<Vec<_>>()
        };
        let (was, is) = (row(old), row(new));
        // Whether the old layout must be looked at, too.
        let mut top = p;
        while self.flows(top) {
            top = self.b(top).parent;
        }
        let exact = head && a.open_top || tail || top != 0;
        let keep = self.save(if old == NONE {
            &[]
        } else {
            std::slice::from_ref(&old)
        });

        let (widths, o, n, deep) = self.with_engine(|en| {
            en.collapse_borders(mark.boxes as u32);
            let mut widths = None;
            if exact {
                let size = |en: &mut Engine, id: u32| match id {
                    NONE => (0.0, 0.0),
                    id => en.contribution(id),
                };
                widths = Some((size(en, old), size(en, new)));
            }
            let o = exact.then(|| probe(en, a, &was, NONE, head));
            let n = probe(en, a, &is, new, head);
            (widths, o, n, en.is_too_deep(p))
        });
        let mut memory = std::mem::take(&mut self.index().memory);
        saved.restore(&mut self.r.tree, &mut memory);
        keep.restore(&mut self.r.tree, &mut memory);
        self.index().memory = memory;
        // Measuring can differ from the real thing where baselines count.
        let true_to_life = |row: &[u32], p: &Probe| {
            row.iter()
                .zip(&p.hs)
                .all(|(&id, h)| id == new || close(self.b(id).h, *h))
        };
        if n.beside || !true_to_life(&is, &n) || o.as_ref().is_some_and(|o| !true_to_life(&was, o))
        {
            return climb("trial differs");
        }
        // The trial does not know what is around the container.
        if deep {
            return climb("too many containers that are laid out twice");
        }

        // From positions in the trial to positions in the container.
        let base = match before.first() {
            Some(&s) if !head => self.b(s).y - n.ys[0],
            _ => 0.0,
        };
        let mut dy = 0.0;
        if let Some(o) = &o {
            if head && a.open_top && (o.lead.is_none() || o.lead != n.lead) {
                return climb("margin at the top");
            }
            if tail {
                if o.lead.is_none() || n.lead.is_none() {
                    return climb("nothing solid inside");
                }
                if a.open_bottom {
                    if o.trail != n.trail {
                        return climb("margin at the bottom");
                    }
                    dy = n.y - o.y;
                } else {
                    dy = n.y + n.trail.sum() - o.y - o.trail.sum();
                }
            }
        }
        let place = before.len() + usize::from(new != NONE);
        if let (false, Some(&c)) = (tail, after.last()) {
            dy = n.ys[place + after.len() - 1] + base - self.b(c).y;
        }
        if dy.abs() < TINY {
            dy = 0.0;
        }
        // What comes later moves with its baselines, whatever happens to `dy`.
        let same_lines = dy == 0.0
            && o.as_ref().is_some_and(|o| {
                let same = |a: Option<f32>, b: Option<f32>| match (a, b) {
                    (Some(a), Some(b)) => close(a, b),
                    (a, b) => a.is_none() && b.is_none(),
                };
                same(o.first, n.first) && same(o.last, n.last)
            });
        // With a ratio the height at other widths, which containers further
        // out may ask for, is another one.
        let ratio = |b: &&BoxRec| {
            let st = &self.r.styles[b.style as usize];
            st.rare.aspect_ratio.ratio.is_some()
        };
        let ratios = gone.iter().map(|&id| self.b(id)).filter(ratio).count();
        // The old one was measured with what is left out now, not then.
        let left_out = |&id: &u32| {
            let st = self.st(id);
            st.rare.content_visibility == lean_style::ContentVisibility::Auto
        };
        let same_widths = widths
            .is_some_and(|(a, b)| old != NONE && new != NONE && close(a.0, b.0) && close(a.1, b.1))
            && !gone.iter().any(left_out)
            && self.r.tree.boxes[mark.boxes..].iter().filter(ratio).count() == ratios;
        let lines_before = before.iter().any(|&b| self.has_line(b));
        let fresh = &self.r.tree.boxes[mark.boxes..];
        let every = || fresh.iter().chain(gone.iter().map(|&id| self.b(id)));
        let floats = every().any(|b| b.has(FLOAT));
        // Margins of boxes inside may be those of the box.
        let hangs = floats
            && every().any(|b| {
                let m = &self.r.styles[b.style as usize].layout.margin_bottom;
                m.resolve(0.0).is_some_and(|m| m < 0.0)
            });
        let chain = self.chain(
            p,
            dy,
            (floats, hangs),
            !lines_before,
            same_widths,
            same_lines,
        )?;

        // ----- everything fits -----
        let y = |i: usize| n.ys[i] + base;
        let place_y = if new == NONE { 0.0 } else { y(before.len()) };
        // Empty boxes can move although nothing after them does.
        let nudged = |i: usize| (y(place + i) - self.b(after[i]).y).abs() > TINY;
        let moved = dy != 0.0 || (0..after.len()).any(nudged);
        let lists = !self.r.tree.abs.is_empty() || !self.r.tree.layers.is_empty();
        let fast = !(moved && lists) && self.simple(&chain, old, (new, place_y), dy, gone, mark);
        self.link(p, prev, old, new);
        self.forget(p);
        if new != NONE {
            self.r.tree.m(new).y = y(before.len());
        }
        for (i, &id) in after.iter().enumerate() {
            self.r.tree.m(id).y = y(place + i);
        }
        if let (true, Some(&c)) = (dy != 0.0, after.last()) {
            self.shift(self.b(c).next, dy);
        }
        self.kill(gone, mark.abs);
        self.register(mark.boxes);
        for &(x, d) in &chain.grown {
            self.r.tree.m(x).h += d;
            if x != 0 && self.flows(x) {
                self.shift(self.b(x).next, d);
            }
        }
        let abs = self.r.tree.abs.len();
        let fresh = self
            .r
            .tree
            .abs
            .iter()
            .rposition(|a| (a.id as usize) < mark.boxes);
        let fresh = fresh.map_or(0, |i| i + 1);
        if moved && abs > 0 || chain.replace || fresh < abs {
            self.place_absolute(if moved || chain.replace { 0 } else { fresh }, mark);
        }
        self.out = self.out.max(Updated::Relaid);
        if !self.finish {
            self.finish = !(fast && self.reindex(p, prev, old, new, dy, &chain));
        }
        Ok(())
    }

    /// Whether a box is a block in the flow of its parent.
    fn flows(&self, id: u32) -> bool {
        let b = self.b(id);
        // Legends are as wide as their content and moved onto the border.
        if id == 0 || !b.in_flow() || b.has(ATOMIC | CAPTION) || b.extra & LEGEND != 0 {
            return false;
        }
        let p = self.b(b.parent);
        matches!(p.kind, Kind::Block | Kind::Cell)
            && !p.has(INLINE_KIDS)
            && !matches!(b.kind, Kind::Cell | Kind::Row | Kind::RowGroup)
    }

    /// Whether margins and floats inside a box stay inside.
    fn closed(&self, id: u32) -> bool {
        self.b(id).has(BFC) || !self.flows(id)
    }

    /// Whether the box certainly has a line of text, which is what baselines
    /// come from.
    fn has_line(&self, id: u32) -> bool {
        let b = self.b(id);
        if !b.has(INLINE_KIDS) || !b.in_flow() {
            return false;
        }
        let i = self.r.tree.ifcs.get(b.aux as usize);
        i.is_some_and(|i| i.line_end > i.line_start)
    }

    /// Follows a change of height `dy` in `p` to the outside.
    fn chain(
        &self,
        p: u32,
        dy: f32,
        (floats, hangs): (bool, bool),
        mut head: bool,
        mut same_widths: bool,
        same_lines: bool,
    ) -> Result<Chain, Stop> {
        let mut out = Chain::default();
        let (mut x, mut d) = (p, dy);
        // Floats may reach out of a box that does not grow with them.
        let mut stuck = floats && hangs;
        // They concern what comes next until a box keeps them inside.
        let mut loose = floats;
        while x != 0 {
            let b = *self.b(x);
            let st = self.st(x);
            let l = &st.layout;
            let climb = |why| Err(Stop::Climb(x, why));
            // As high as if it were empty.
            let sized = crate::skip::can_skip(b.kind) && st.contains().has(Contain::SIZE);
            if keyword_width(st) && !same_widths || has_columns(st) {
                return climb("width by content or columns");
            }
            // A block at a side is only as wide as its content, too.
            if !same_widths && side_of(&self.r.tree, &self.r.styles, x).is_some() {
                return climb("width by content at a side");
            }
            // By a ratio it is at least as wide as that.
            let by_ratio = st.rare.aspect_ratio.ratio.is_some();
            if !same_widths && by_ratio && crate::sized::is_auto(&l.width) {
                return climb("width by content and ratio");
            }
            if self.closed(x) {
                loose = false;
            } else if loose && self.next_rises(x) {
                return climb("floats before what rises");
            }
            if self.closed(x) {
                if stuck && (floats || b.extra & FLOATED != 0) {
                    return climb("floats out of a box");
                }
                stuck = false;
            } else if floats || d != 0.0 {
                let margin = l.margin_bottom.resolve(0.0).unwrap_or(0.0);
                stuck |=
                    margin < 0.0 || l.height != Dim::Auto || l.max_height != Dim::None || sized;
            }
            if d != 0.0 {
                if self.moves_content(x) {
                    return climb("content at the end or in the middle");
                }
                let t = &self.r.tree;
                if x == t.root || x == t.body {
                    // In quirks mode they fill the window, and more than that
                    // if they have negative margins.
                    let below = |id: u32| {
                        if id == NONE {
                            return 0.0;
                        }
                        let l = &self.st(id).layout;
                        let m = [&l.margin_top, &l.margin_bottom].map(|m| m.resolve(0.0));
                        m.into_iter().flatten().fold(0.0, |s, m| s - m.min(0.0))
                    };
                    let view = self.r.viewport.height + below(t.root) + below(t.body);
                    if b.h <= view || b.h + d <= view {
                        return climb("body fills the window");
                    }
                }
                if has_percent_padding(st) || st.rare.aspect_ratio.ratio.is_some() {
                    return climb("padding or ratio");
                }
                if build::content_limits(st) {
                    return climb("limits by content");
                }
                match &l.height {
                    Dim::Length(v) if v.has_percent() => return climb("height in percent around"),
                    Dim::Stretch => return climb("height in percent around"),
                    Dim::Length(_) if b.kind != Kind::Cell => {
                        out.absorbed = Some(x);
                        d = 0.0;
                    }
                    _ if sized => {
                        out.absorbed = Some(x);
                        d = 0.0;
                    }
                    _ => {
                        let percent = |s: &Dim| match s {
                            Dim::Length(v) => v.has_percent(),
                            s => *s == Dim::Stretch,
                        };
                        if percent(&l.min_height) || percent(&l.max_height) || b.has(PCT_H) {
                            return climb("minimum in percent");
                        }
                        let own = |s: &Dim| match s {
                            Dim::Length(v) => v.to_px(),
                            _ => None,
                        };
                        // Edges count or not, depending on `box-sizing`.
                        let v = &st.visual;
                        let bars = finish::gutter(&self.r.tree, x, st);
                        let edges = v.border_top_width
                            + v.border_bottom_width
                            + bars[0]
                            + bars[2]
                            + st.layout.padding_top.resolve(0.0)
                            + st.layout.padding_bottom.resolve(0.0);
                        let min = own(&l.min_height).map_or(0.0, |v| v + edges);
                        let max = own(&l.max_height).unwrap_or(f32::INFINITY);
                        let h = b.h + d;
                        let free = |h: f32| (min == 0.0 || h > min + 0.01) && h < max - 0.01;
                        if !free(b.h) || !free(h) || h <= edges || b.h <= edges {
                            return climb("at a minimum or maximum");
                        }
                        if b.extra & FLOATED != 0 && self.closed(x) && !self.ends_in_content(x) {
                            return climb("height by floats");
                        }
                        out.grown.push((x, d));
                    }
                }
            }
            if matches!(l.width, Dim::Length(ref v) if !v.has_percent()) && b.kind == Kind::Block {
                let flex = matches!(self.b(b.parent).kind, Kind::Flex | Kind::Grid);
                same_widths |= !flex && !keyword_width(st);
            }
            if !self.flows(x) {
                if b.has(ABS) {
                    out.replace = d != 0.0 || !same_widths;
                    if let (true, Some(last)) = (out.replace, out.grown.last()) {
                        if last.0 == x {
                            // Placing it sets its height.
                            out.grown.pop();
                        }
                    }
                    out.outside = true;
                    return Ok(out);
                }
                if d != 0.0 || !same_widths || !same_lines {
                    return climb("an item, cell, float or inline block");
                }
                out.outside = true;
                return Ok(out);
            }
            if b.has(BUTTON) && (d != 0.0 || !same_widths) || b.has(MARKER) && head {
                return climb("button or marker");
            }
            // Its width decides whether it fits next to floats.
            if b.has(BFC) && (d != 0.0 || !same_widths) && b.extra & BESIDE != 0 {
                return climb("beside floats around");
            }
            if head {
                let prev = self.prev(b.parent, x, None);
                head = prev == NONE || !self.has_line(prev);
            }
            x = b.parent;
        }
        Ok(out)
    }

    /// Whether what follows a box may be next to floats in it, although these
    /// do not reach out: negative margins move it up.
    fn next_rises(&self, x: u32) -> bool {
        let up = |id: u32| {
            let m = self.st(id).layout.margin_top.resolve(0.0);
            self.b(id).extra & BESIDE != 0 || m.is_some_and(|m| m < 0.0)
        };
        let mut at = self.b(x).next;
        for _ in 0..8 {
            if at == NONE {
                return false;
            }
            let mut k = at;
            while k != NONE && self.b(k).kind == Kind::Block && self.b(k).in_flow() {
                if up(k) {
                    return true;
                }
                if self.closed(k) || self.b(k).has(INLINE_KIDS) {
                    break;
                }
                k = self.b(k).first;
            }
            if self.b(at).in_flow() && self.solid(at) {
                return false;
            }
            at = self.b(at).next;
        }
        true
    }

    /// Whether the last block in a box, not a float, decides its height.
    fn ends_in_content(&self, x: u32) -> bool {
        let last = |id: u32| {
            let b = self.b(id);
            if b.has(INLINE_KIDS) || b.kind != Kind::Block {
                return None;
            }
            let kids = self.r.tree.children(id);
            kids.filter(|k| self.b(*k).in_flow()).last()
        };
        let Some(mut k) = last(x) else { return false };
        let b = self.b(k);
        let bottom = b.y + b.h;
        let mut margin = 0.0f32;
        loop {
            let st = self.st(k);
            let m = st.layout.margin_bottom.resolve(0.0).unwrap_or(0.0);
            if m < 0.0 || !self.solid(k) {
                return false;
            }
            margin = margin.max(m);
            let closed = st.visual.border_bottom_width > 0.0
                || st.layout.padding_bottom.resolve(0.0) > 0.0
                || st.layout.height != Dim::Auto
                || self.b(k).has(BFC);
            match last(k) {
                Some(n) if !closed => k = n,
                _ => break,
            }
        }
        let st = self.st(x);
        let bar = finish::gutter(&self.r.tree, x, st)[2];
        let below = st.visual.border_bottom_width + st.layout.padding_bottom.resolve(0.0) + bar;
        (bottom + margin + below - self.b(x).h).abs() < 0.1
    }

    /// Moves the boxes from `id` on.
    fn shift(&mut self, id: u32, dy: f32) {
        let t = &mut self.r.tree;
        let mut at = id;
        while at != NONE {
            let b = t.m(at);
            b.y += dy;
            let (out, next) = (b.has(ABS), b.next);
            if out {
                if let Some(a) = t.abs.iter_mut().find(|a| a.id == at) {
                    a.y += dy;
                }
            }
            at = next;
        }
    }

    /// Takes boxes out of all lists. `abs` entries before `known` are old.
    fn kill(&mut self, gone: &[u32], known: usize) {
        let mut out = false;
        for &id in gone {
            let b = self.r.tree.m(id);
            b.extra |= DEAD;
            let b = *b;
            match b.kind {
                Kind::Grid => {
                    self.r.tree.drop_tracks(id);
                    self.r.tree.shared.remove(&id);
                }
                Kind::Text => drop(self.r.tree.pieces.remove(&id)),
                _ => {}
            }
            out |= b.has(ABS);
            if b.has(INLINE_KIDS) {
                if let Some(i) = self.r.tree.ifcs.get_mut(b.aux as usize) {
                    (i.line_start, i.line_end) = (0, 0);
                }
            }
            let nodes = &mut self.index().nodes;
            if let Some(n) = nodes.get_mut(b.node as usize).filter(|n| **n == id) {
                *n = NONE;
            }
        }
        self.index().dead += gone.len();
        if out && known > 0 {
            let Tree { boxes, abs, .. } = &mut self.r.tree;
            abs.retain(|a| boxes[a.id as usize].extra & DEAD == 0);
        }
    }

    /// Makes new boxes known.
    fn register(&mut self, from: usize) {
        let r = &mut *self.r;
        let Some(index) = r.index.as_mut() else {
            return;
        };
        index.add(&r.tree, self.nodes, &self.tops, from);
    }

    fn place_absolute(&mut self, from: usize, mark: &Mark) {
        let r = &mut *self.r;
        for i in from..r.tree.abs.len() {
            let a = r.tree.abs[i];
            if (a.id as usize) < mark.boxes {
                let b = r.tree.m(a.id);
                (b.x, b.y) = (a.x, a.y);
            }
        }
        self.with_engine(|en| en.layout_absolute(from));
    }

    // ----- what painting needs -----

    /// Whether the exchange only matters to the box, its container's index
    /// and the height of the page.
    fn simple(
        &mut self,
        chain: &Chain,
        old: u32,
        (new, new_y): (u32, f32),
        dy: f32,
        gone: &[u32],
        mark: &Mark,
    ) -> bool {
        if self.finish || chain.replace {
            return false;
        }
        let t = &self.r.tree;
        if dy != 0.0 {
            // Only a scroll container can swallow a change silently.
            let hides = |x: u32| t.b(x).has(CLIP);
            if !t.layers.is_empty()
                || !t.abs.is_empty()
                || chain.outside
                || chain.absorbed.is_some_and(|x| !hides(x))
                || chain.grown.iter().any(|g| t.b(g.0).extra & SPILLS != 0)
            {
                return false;
            }
        }
        let special = |b: &BoxRec| b.has(LAYER | ABS | CLIP);
        // The size of what is scrolled may change.
        if !t.scrollers.is_empty() {
            let mut at = t.b(new.min(old)).parent;
            while at != NONE && !t.b(at).has(CLIP) {
                at = t.b(at).parent;
            }
            if at != NONE {
                return false;
            }
        }
        let fresh = &t.boxes[mark.boxes..];
        if fresh.iter().any(special) || gone.iter().any(|&id| special(t.b(id))) {
            return false;
        }
        for (id, record) in [(old, false), (new, true)] {
            if id == NONE {
                continue;
            }
            let r = &mut *self.r;
            let (ink, scroll) = finish::walk(&mut r.tree, &r.styles, id, record);
            let b = *r.tree.b(id);
            // The page would be that much larger.
            const FAR: f32 = 0.05;
            let inside = |r: Reach| {
                let r = r.0;
                r[0] >= -FAR && r[1] >= -FAR && r[2] <= b.w + FAR && r[3] <= b.h + FAR
            };
            let around = r.tree.b(b.parent).w;
            // Without something that stuck out, the page may be smaller.
            let below = id == old && b.y + b.h > r.tree.b(b.parent).h + 0.5;
            let sticks = b.x < 0.0 || b.x + b.w > around + 0.5 || below;
            if !inside(scroll) || sticks || b.has(FLOATS_IN) {
                return false;
            }
            // Glyphs may stick out a little, but then all boxes around must
            // know already. The chunks have room for it.
            let i = ink.0;
            let far = SLACK / 2.0;
            if i[0] < -far || i[1] < -far || i[2] > b.w + far || i[3] > b.h + far {
                return false;
            }
            let t = &self.r.tree;
            let y = if id == new { new_y } else { b.y };
            let (mut i, mut last) = ([i[0], i[1], i[2], i[3]], (b.x, y));
            let mut at = b.parent;
            while at != NONE && !t.b(at).has(CLIP) {
                let b = t.b(at);
                i = [i[0] + last.0, i[1] + last.1, i[2] + last.0, i[3] + last.1];
                let grown = chain.grown.iter().find(|g| g.0 == at && record);
                let h = b.h + grown.map_or(0.0, |g| g.1);
                if i[0] >= -0.5 && i[1] >= -0.5 && i[2] <= b.w + 0.5 && i[3] <= h + 0.5 {
                    break;
                }
                if !b.has(OVERFLOWS) {
                    return false;
                }
                last = (b.x, b.y);
                at = b.parent;
            }
        }
        true
    }

    /// Brings the chunks of the containers up to date. Returns false if that
    /// takes more than looking at a few boxes.
    fn reindex(&mut self, p: u32, prev: u32, old: u32, new: u32, dy: f32, chain: &Chain) -> bool {
        let at = [new, prev, self.b(p).first];
        let at = at.into_iter().find(|a| *a != NONE).unwrap_or(NONE);
        // Negative margins move boxes out of the container.
        let next = if at == NONE { NONE } else { self.b(at).next };
        for id in [at, next].into_iter().filter(|id| *id != NONE) {
            let b = self.b(id);
            if b.y < 0.0 || b.y + b.h > self.b(p).h + 0.5 {
                return false;
            }
        }
        if !self.rechunk(p, at, old, new, dy) {
            return false;
        }
        // What did not reach out of a box before may do so when it is lower.
        let mut fine = NONE;
        for (i, &(x, d)) in chain.grown.iter().enumerate() {
            if d < 0.0 {
                let Some(paint) = self.room(x, &chain.grown[i + 1..]) else {
                    return false;
                };
                if self.sticks_out(x, paint, fine) {
                    return false;
                }
                fine = x;
            }
        }
        for &(x, d) in &chain.grown {
            if x != 0 && self.flows(x) && !self.rechunk(self.b(x).parent, x, NONE, NONE, d) {
                return false;
            }
        }
        let reaches = chain.absorbed.is_none() && !chain.outside;
        if dy != 0.0 && reaches {
            let r = &mut *self.r;
            let root = r.tree.b(r.root.0);
            r.content.height = r.viewport.height.max(root.y + root.h);
        }
        true
    }

    /// How far down paint may reach in a box without anything new to note: to
    /// its end, or if it is known that something reaches out, to the end of
    /// those `around` that do not know. `None` if that is hard to tell.
    fn room(&self, x: u32, around: &[(u32, f32)]) -> Option<f32> {
        if !self.b(x).has(OVERFLOWS) {
            return Some(self.b(x).h);
        }
        let (mut room, mut at, mut y) = (f32::INFINITY, x, 0.0);
        for &(o, _) in around {
            if self.b(at).parent != o {
                return None;
            }
            y += self.b(at).y;
            if !self.b(o).has(OVERFLOWS) {
                room = room.min(self.b(o).h - y);
            }
            at = o;
        }
        Some(room)
    }

    /// Whether something in a box may reach below it, and paint below `paint`.
    /// Nothing reaches out of `fine`, which is known already.
    fn sticks_out(&mut self, x: u32, paint: f32, fine: u32) -> bool {
        let t = &self.r.tree;
        let b = *t.b(x);
        if b.extra & INDEXED != 0 {
            let Ok(i) = t.indexes.binary_search_by_key(&x, |i| i.0) else {
                return true;
            };
            let (_, a, z) = t.indexes[i];
            // The chunks have some room; only a few get beyond it because of
            // a glyph.
            let mut near = Vec::new();
            for k in a as usize..z as usize {
                if t.chunks[k].bottom > b.h + SLACK {
                    let stop = match k + 1 < z as usize {
                        true => t.chunks[k + 1].first,
                        false => NONE,
                    };
                    near.push((t.chunks[k].first, stop));
                }
            }
            return near.len() > 4
                || near
                    .into_iter()
                    .any(|(from, stop)| self.kids_stick_out(x, (from, stop), paint, fine, 100));
        }
        if b.has(INLINE_KIDS) {
            return b.has(OVERFLOWS);
        }
        self.kids_stick_out(x, (b.first, NONE), paint, fine, 8)
    }

    /// The same for a row of its children; `most` of them are looked at
    /// closely.
    fn kids_stick_out(
        &mut self,
        x: u32,
        (from, stop): (u32, u32),
        paint: f32,
        fine: u32,
        most: usize,
    ) -> bool {
        let r = &mut *self.r;
        let h = r.tree.b(x).h + 0.5;
        let (mut k, mut looked) = (from, 0);
        while k != NONE && k != stop {
            let b = *r.tree.b(k);
            if b.kind != Kind::Text && b.y + b.h > h {
                return true;
            }
            if k != fine && (b.has(OVERFLOWS) || b.extra & SPILLS != 0) {
                looked += 1;
                if looked > most {
                    return true;
                }
                let (ink, scroll) = finish::walk(&mut r.tree, &r.styles, k, false);
                if b.y + scroll.0[3] > h || b.y + ink.0[3] > paint + 0.5 {
                    return true;
                }
            }
            k = b.next;
        }
        false
    }

    /// `at` changed in `p`, and what comes after it moved by `dy`.
    fn rechunk(&mut self, p: u32, at: u32, old: u32, new: u32, dy: f32) -> bool {
        let t = &mut self.r.tree;
        if t.b(p).extra & INDEXED == 0 {
            // It may have become worth an index.
            return t.children(p).take(finish::CHUNK as usize + 1).count()
                <= finish::CHUNK as usize;
        }
        let Ok(i) = t.indexes.binary_search_by_key(&p, |i| i.0) else {
            return false;
        };
        let (_, a, z) = t.indexes[i];
        let (a, z) = (a as usize, z as usize);
        // The first box of a chunk may be gone.
        for c in &mut t.chunks[a..z] {
            if old != NONE && c.first == old {
                c.first = if new != NONE {
                    new
                } else {
                    t.boxes[old as usize].next
                };
            }
        }
        if new != NONE && t.b(p).first == new {
            t.chunks[a].first = new;
        }
        if t.chunks[a..z].iter().any(|c| c.first == NONE) {
            return false;
        }
        let y = t.b(at).y;
        let k = t.chunks[a..z]
            .partition_point(|c| t.b(c.first).y <= y)
            .max(1)
            - 1;
        let k = a + k;
        let stop = t.chunks[k + 1..z].first().map_or(NONE, |c| c.first);
        let c = t.chunks[k];
        let (mut top, mut bottom) = (f32::INFINITY, f32::NEG_INFINITY);
        let (mut found, mut count) = (false, 0);
        let mut id = c.first;
        while id != stop && id != NONE {
            count += 1;
            if count > finish::CHUNK * 3 {
                return false;
            }
            found |= id == at;
            let b = t.b(id);
            top = top.min(b.y - SLACK - 1.0);
            bottom = bottom.max(b.y + b.h + SLACK + 1.0);
            if b.has(OVERFLOWS) {
                top = top.min(c.top.min(c.top + dy));
                bottom = bottom.max(c.bottom.max(c.bottom + dy));
            }
            id = b.next;
        }
        if !found {
            return false;
        }
        (t.chunks[k].top, t.chunks[k].bottom) = (top, bottom);
        if dy != 0.0 {
            for c in &mut t.chunks[k + 1..z] {
                c.top += dy;
                c.bottom += dy;
            }
        }
        true
    }

    // ----- new styles for old boxes -----

    /// Whether an element can keep its boxes and take on its new style.
    fn stays(&self, node: NodeId) -> bool {
        let id = self.box_of(node);
        let Some(st) = self.map.get(node).filter(|_| id != NONE) else {
            return false;
        };
        let b = self.b(id);
        let old = self.st(id);
        let auto = |s: &ComputedStyle| {
            let l = &s.layout;
            (l.width == Dim::Auto, l.height == Dim::Auto)
        };
        // Pictures that are missing depend on it, and in quirks mode what
        // percentages refer to.
        let sized = matches!(self.doc.tag(node), Some(lean_dom::atoms::IMG))
            || self.doc.quirks_mode() == lean_dom::QuirksMode::Quirks;
        let part = matches!(
            b.kind,
            Kind::Table
                | Kind::RowGroup
                | Kind::Row
                | Kind::Cell
                | Kind::Column
                | Kind::ColumnGroup
        );
        build::same_boxes(old, st)
            && (!sized || auto(old) == auto(st))
            && !(part && !same_lines(old, st))
            && !self.differs(node, id, old, st)
    }

    /// Generated boxes do not know where they come from, and pieces of boxes
    /// not of each other.
    fn differs(&self, node: NodeId, id: u32, old: &ComputedStyle, st: &ComputedStyle) -> bool {
        let b = self.b(id);
        let item = st.layout.display == Display::ListItem;
        let pseudo = self.map.before(node).is_some() || self.map.after(node).is_some();
        let marks = &self.r.tree.markers;
        let mark = marks.binary_search_by_key(&id, |m| m.id);
        let mark = mark.map_or(NONE, |i| marks[i].style);
        let piece = b.kind == Kind::Inline || b.node == 0;
        b.has(COLLAPSED)
            || piece && b.has(NO_START | NO_END)
            || build::decorates(st) != build::decorates(old)
            || matches!(b.kind, Kind::Text | Kind::Break)
            || item && (mark != NONE || self.map.marker(node).is_some())
            || pseudo && !self.same_pseudo(node, id)
            || match b.kind {
                Kind::Control => !self.same_control_parts(node, b.aux),
                _ => !pseudo && self.has_generated(id),
            }
    }

    /// Whether the placeholder and other parts of a control look as they did.
    fn same_control_parts(&self, node: NodeId, control: u32) -> bool {
        let Some(c) = self.r.tree.controls.get(control as usize) else {
            return true;
        };
        for (old, now) in c.parts.into_iter().zip(self.map.control_parts(node)) {
            if self.r.styles.get(old as usize) != now {
                return false;
            }
        }
        let hint = c.hint;
        let Some(old) = self.r.styles.get(hint as usize) else {
            return true;
        };
        let now = self.map.placeholder(self.doc, node);
        now.is_some_and(|now| Rc::ptr_eq(now, old) || **now == **old)
    }

    /// The flags of a box that depend on its style.
    fn flags_for(&self, id: u32, st: &ComputedStyle) -> u16 {
        let b = self.b(id);
        let mut flags = build::flags_of(b.kind, st) & STYLED;
        if b.kind == Kind::Inline {
            return flags;
        }
        if self.node_of(id).is_some_and(|n| build::cuts_text(self.doc, n, b.kind, st)) {
            flags |= CLIP;
        }
        if finish::is_item(&self.r.tree, id) {
            flags |= BFC;
            if st.layout.z_index != lean_style::ZIndex::Auto {
                flags |= LAYER;
            }
        }
        let (root, body) = self.r.root;
        if b.has(ATOMIC | BUTTON)
            || b.extra & LEGEND != 0
            || matches!(b.kind, Kind::Replaced | Kind::Control)
            || id == root
            || self.is_fieldset(id)
        {
            flags |= BFC;
        }
        if id != root && st.extra().view_transition_name.is_some() {
            flags |= LAYER;
        }
        if id == root {
            // The viewport scrolls instead.
            flags &= !CLIP;
        }
        if id == body && root != NONE && !build::clips(self.st(root)) {
            flags &= !CLIP;
            if b.in_flow() && !build::keeps_inside(b.kind, st) {
                flags &= !BFC;
            }
        }
        flags
    }

    fn repaint(&mut self, node: NodeId, damage: Damage) -> Result<(), Why> {
        let id = self.box_of(node);
        if !self.rendered(node) {
            return Ok(());
        }
        let Some(st) = self.map.get(node).cloned() else {
            return Ok(());
        };
        if id == NONE {
            let pseudo = self.map.before(node).is_some() || self.map.after(node).is_some();
            let inside = self.nodes.descendants(node).any(|n| self.box_of(n) != NONE);
            let had = || self.r.tree.loose.iter().any(|n| *n == node.index() as u32);
            return if inside || pseudo || had() {
                self.content(node)
            } else {
                Ok(())
            };
        }
        if self.is_plain(id) {
            return self.unit(node);
        }
        let b = *self.b(id);
        let old = self.r.styles[b.style as usize].clone();
        let relayout = damage >= Damage::Relayout;
        if self.differs(node, id, &old, &st) || relayout && !self.stays(node) {
            return self.unit(node);
        }
        // What is on the lines is another thing then.
        let relayout = relayout || b.kind == Kind::Inline && plain(&st) != plain(&old);
        if self.paint_only && relayout {
            return Err("trimmed lines");
        }
        let lines = build::decorates(&st) || build::decorates(&old);
        // A non-promoted animation used to append one style per frame,
        // eventually forcing a rebuild even though no box had changed.
        if !relayout
            && !lines
            && b.has(LAYER)
            && damage == Damage::Repaint
            && old.is_isolated() == st.is_isolated()
            && old.holds_fixed() == st.holds_fixed()
            && crate::apart::only_moves(&old, &st)
        {
            if *old != *st {
                let item = finish::is_item(&self.r.tree, id);
                self.finish |= finish::stacks(&old, item) != finish::stacks(&st, item)
                    || old.rare.transform != st.rare.transform
                    || old.rare.translate != st.rare.translate
                    || old.rare.rotate != st.rare.rotate
                    || old.rare.scale != st.rare.scale;
                self.r.replace_motion(id, b.style, &old, &st);
                self.out = self.out.max(Updated::Repainted);
            }
            return Ok(());
        }
        let r = &mut *self.r;
        let known = &mut r.index.as_mut().ok_or("no index")?.styles;
        let known_before = r.styles.len();
        let new = *known
            .entry(Rc::as_ptr(&st) as usize)
            .or_insert_with(|| build::push_style(&mut r.styles, st.clone()));
        build::style_images(&r.styles[known_before..], self.images, &mut r.images);

        if lines {
            // The element's own line is the innermost one of its text.
            let t = &self.r.tree;
            let text = t.children(id).find(|k| {
                let k = t.b(*k);
                k.kind == Kind::Text && k.style == b.style
            });
            let Some(d) = text.map(|k| t.b(k).deco()) else {
                return self.unit(node);
            };
            match self.r.tree.decos.get_mut(d as usize) {
                Some(d) if d.style == b.style => d.style = new,
                _ => return self.unit(node),
            }
        }
        // The root loses this one at the end of a layout, which may be still
        // to come.
        let late = if id == self.r.root.0 { CLIP } else { 0 };
        debug_assert_eq!(self.flags_for(id, &old), b.flags & STYLED & !late, "{b:?}");
        let clipped = id == self.r.root.0 && build::clips(&old) != build::clips(&st);
        self.r.restyle(id, b.style, new);
        let flags = self.flags_for(id, &st);
        let rec = self.r.tree.m(id);
        rec.flags = rec.flags & !STYLED | flags;
        let body = self.r.root.1;
        if clipped && body != NONE {
            let st = self.r.styles[self.b(body).style as usize].clone();
            let flags = self.flags_for(body, &st);
            let rec = self.r.tree.m(body);
            rec.flags = rec.flags & !STYLED | flags;
            self.forget(body);
        }
        if relayout {
            self.forget(id);
            // Lines in anonymous blocks are cut off as the element says.
            let kids = self.r.tree.children(id);
            let loose: Vec<u32> = kids.filter(|k| self.b(*k).node == 0).collect();
            for k in loose {
                self.index().memory.forget(k);
            }
            self.again = true;
            self.out = self.out.max(Updated::Relaid);
            return Ok(());
        }

        // Stacking contexts and the reach of what is painted.
        let (x, y) = (&old.rare, &st.rare);
        let stacks = |s: &ComputedStyle| finish::stacks(s, finish::is_item(&self.r.tree, id));
        self.finish |= (flags ^ b.flags) & LAYER != 0
            || stacks(&old) != stacks(&st)
            || old.layout.z_index != st.layout.z_index
            || old.layout.position != st.layout.position
            || x.mix_blend_mode != y.mix_blend_mode
            || x.filter != y.filter
            || x.backdrop_filter != y.backdrop_filter
            || x.transform != y.transform
            || x.translate != y.translate
            || x.rotate != y.rotate
            || x.scale != y.scale
            || x.transform_origin != y.transform_origin
            || x.box_shadow != y.box_shadow
            || x.outline_width != y.outline_width
            || x.outline_offset != y.outline_offset
            || crate::looks::spread(&old) != crate::looks::spread(&st)
            || crate::looks::shown(&old) != crate::looks::shown(&st)
            || crate::border_image::outset(&old) != crate::border_image::outset(&st);
        if damage > Damage::Invisible {
            self.out = self.out.max(Updated::Repainted);
        }
        Ok(())
    }

    /// Whether `::before` and `::after` still have the styles they were
    /// built with.
    fn same_pseudo(&self, node: NodeId, id: u32) -> bool {
        let now = [self.map.before(node), self.map.after(node)];
        let own = self.b(id).style;
        let anon = |s: u32| self.r.derived.iter().any(|(k, v)| *v == s && k.0 == own);
        let t = &self.r.tree;
        let mut seen = 0;
        for k in t.children(id) {
            let b = t.b(k);
            if b.node != 0 || b.style == own || anon(b.style) {
                continue;
            }
            let st = &self.r.styles[b.style as usize];
            if !now.iter().flatten().any(|n| Rc::ptr_eq(n, st)) {
                return false;
            }
            seen += 1;
        }
        // Anything inside anonymous boxes is not looked for.
        seen == now.iter().flatten().count() && (seen == 0 || !self.holds_generated(node))
    }

    /// Whether children without a box have generated content, which is among
    /// the boxes of `node` then.
    fn holds_generated(&self, node: NodeId) -> bool {
        let mut open = vec![node];
        while let Some(at) = open.pop() {
            for n in self.nodes.children(at) {
                let st = self.map.get(n).filter(|_| self.doc.is_element(n));
                if st.is_none_or(|s| s.layout.display != Display::Contents) {
                    continue;
                }
                if self.map.before(n).is_some() || self.map.after(n).is_some() {
                    return true;
                }
                open.push(n);
            }
        }
        false
    }

    /// Whether a box has generated content, also in anonymous boxes.
    fn has_generated(&self, id: u32) -> bool {
        let own = self.b(id).style;
        let anon = |s: u32| self.r.derived.iter().any(|(k, v)| *v == s && k.0 == own);
        let mut stack = vec![id];
        while let Some(at) = stack.pop() {
            for k in self.r.tree.children(at) {
                let b = self.b(k);
                if b.node != 0 {
                    continue;
                }
                if b.style != own && !anon(b.style) {
                    return true;
                }
                if b.kind != Kind::Text {
                    stack.push(k);
                }
            }
        }
        false
    }
}

impl LayoutResult {
    /// Gives a box, its text and its anonymous boxes another style.
    pub(crate) fn restyle(&mut self, id: u32, old: u32, new: u32) {
        self.tree.m(id).style = new;
        self.tree.ordered |= self.styles[new as usize].rare.order != 0;
        // Styles to replace: that of the element, and those derived from it.
        let mut map = vec![(old, new)];
        let mut stack = vec![id];
        while let Some(at) = stack.pop() {
            if self.tree.b(at).kind == Kind::Text {
                continue;
            }
            let own = |b: &BoxRec| b.kind == Kind::Text || b.node == 0;
            let t = &self.tree;
            let kids: Vec<u32> = t.children(at).filter(|k| own(t.b(*k))).collect();
            for k in kids {
                let style = self.tree.b(k).style;
                let mut next = map.iter().find(|m| m.0 == style).map(|m| m.1);
                if next.is_none() {
                    let r = &mut *self;
                    let from = r.derived.iter().find_map(|(d, v)| {
                        let base = map.iter().find(|m| m.0 == d.0)?;
                        (*v == style).then_some((base.1, d.1))
                    });
                    if let Some((base, variant)) = from {
                        let n = build::derive(&mut r.styles, &mut r.derived, base, variant);
                        map.push((style, n));
                        next = Some(n);
                    }
                }
                if let Some(n) = next {
                    self.tree.m(k).style = n;
                    if let Some(i) = &mut self.index {
                        i.memory.forget(k);
                    }
                    stack.push(k);
                }
            }
        }
    }
}

/// Boxes that do not move keep their static positions: before the page is laid
/// out again, those that are out of the flow go back to them.
pub fn reset_absolute(t: &mut Tree) {
    for i in 0..t.abs.len() {
        let a = t.abs[i];
        if !a.x.is_nan() {
            let b = t.m(a.id);
            (b.x, b.y) = (a.x, a.y);
        }
    }
}

/// The other way round, when layout is interrupted before it has placed them.
pub fn keep_absolute(t: &mut Tree, from: usize) {
    for i in from..t.abs.len() {
        let id = t.abs[i].id;
        let b = *t.b(id);
        t.abs[i] = Abs { id, x: b.x, y: b.y };
    }
}

impl LayoutResult {
    /// Runs layout with what is known about the page. Only for pages with an
    /// index.
    pub(crate) fn with_engine<R>(
        &mut self,
        doc: &Document,
        fonts: &FontContext,
        pace: Option<Pace<'_>>,
        f: impl FnOnce(&mut Engine) -> R,
    ) -> R {
        let index = self.index.get_or_insert_with(Default::default);
        let mut en = Engine::new(
            &mut self.tree,
            &self.styles,
            self.texts.get_mut(),
            fonts,
            self.viewport,
            doc.quirks_mode(),
        );
        en.pace = pace.map(|p| Pace::new(p.ask, p.least));
        en.memory = std::mem::take(&mut index.memory);
        en.memory.forget_tall();
        let out = f(&mut en);
        index.memory = std::mem::take(&mut en.memory);
        out
    }

    /// Layout is done; what it found out stays, within limits.
    pub(crate) fn settle_memory(&mut self) {
        let boxes = self.tree.boxes.len();
        if let Some(i) = &mut self.index {
            let memory = std::mem::take(&mut i.memory);
            i.keep(memory, boxes);
            i.memory.partial = Vec::new();
        }
    }
}

/// What a new height does to the boxes around it.
#[derive(Default)]
struct Chain {
    /// Boxes that get higher by some amount, from the inside out.
    grown: Vec<(u32, f32)>,
    /// A box of fixed height ended the change.
    absorbed: Option<u32>,
    /// The change is inside a box that is not in the page's flow.
    outside: bool,
    /// An absolutely positioned box must be placed again.
    replace: bool,
}

/// Lays out neighbouring children of a container. Only `full` gets lines.
fn probe(en: &mut Engine, a: &Around, row: &[u32], full: u32, head: bool) -> Probe {
    let mut fl = if head && a.open_top {
        let mut fl = Flow::new(0.0);
        fl.open();
        fl
    } else {
        Flow::new(if head { a.e.top() } else { 0.0 })
    };
    let mut ys = Vec::with_capacity(row.len());
    let mut hs = Vec::with_capacity(row.len());
    let mut beside = false;
    for &id in row {
        en.flow_block(id, a.id, &mut fl, 0.0, a.e.left(), a.cw, a.ch, id == full);
        let b = en.t.b(id);
        ys.push(b.y);
        hs.push(b.h);
        beside |= b.extra & BESIDE != 0;
    }
    Probe {
        ys,
        hs,
        lead: fl.lead,
        trail: fl.strut,
        y: fl.y,
        first: fl.first,
        last: fl.last,
        beside,
    }
}
