//! Box tree construction.
//!
//! The DOM is walked with an explicit stack. A second stack of [`Ctx`] holds
//! the boxes that are open for children. Anonymous boxes are contexts too:
//! they are opened when a child does not fit its parent and closed when the
//! next one does not fit them.

use std::collections::HashMap;
use std::rc::Rc;

use lean_dom::{atoms as a, Document, FlatChildren, NodeId, NodeKind};
use lean_style::{
    Align, Appearance, BackgroundImage, BorderStyle, ComputedStyle, Contain, ContainerType, Content,
    ContentItem, CounterStyle, CounterSystem, Direction, Display, Float, LengthOrAuto,
    LengthPercentage, ListStylePosition, ListStyleType, Overflow, Position, Quotes, Rgba, Size,
    StyleMap, TextStyle, TextTransform, VerticalAlign, WhiteSpace, WritingMode, ZIndex,
};

use lean_paint::IntrinsicSize;
use lean_sys::PageVec;

use crate::boxes::*;
use crate::leads::{find_leads, Head};
use crate::letter::first_letter;
use crate::letters;
use crate::nodes::Nodes;
use crate::turn::{inner_style, is_inner, map_style, Turn};
use crate::{ImageResolver, ResolvedImage};

/// Deepest nesting of boxes of any kind, and of inline boxes in a block. Elements further
/// down have plain blocks, see `plain`: all that goes through those does so with
/// [`deep`](crate::engine::deep) or without recursion.
const MAX_DEPTH: usize = 512;
/// Deepest nesting of plain blocks. Elements even further down are laid out as if they were
/// children of the box at the limit, which is also what HTML parsers in browsers do.
const MAX_PLAIN: usize = 4096;
/// The most bytes of text that the style makes in a document: `content`,
/// counters and markers. The rest is cut off. A rule can put a long text
/// into each of very many elements. A million numbered lines take 7 MB.
pub const MAX_MADE: usize = if cfg!(test) { 256 << 10 } else { 16 << 20 };
/// The most bytes of all text, whose places are kept in 32 bits. More is not
/// shown.
const MAX_TEXT: usize = u32::MAX as usize / 2;
/// The most counters that there are at one place.
const MAX_COUNTERS: usize = 10_000;
/// The most counters that are looked at for all elements together. Later ones
/// neither count nor show anything but 0.
const MAX_LOOKED: usize = if cfg!(test) { 4_000_000 } else { 200_000_000 };
/// Stands for an atomic inline in the text.
const OBJECT: &str = "\u{FFFC}";

pub struct Built {
    pub tree: Tree,
    pub styles: Vec<Rc<ComputedStyle>>,
    pub images: HashMap<Rc<str>, (ResolvedImage, IntrinsicSize)>,
    pub root: u32,
    pub body: u32,
    pub derived: Derived,
    pub shown: Shown,
}

/// What the page shows of counters and of the numbers of list items, except
/// for those in `Tree::markers`. Empty on most pages.
#[derive(Clone, Default)]
pub struct Shown {
    /// The texts of `counter()` and `counters()`, see [`place_of`].
    pub texts: Vec<(u64, Box<str>)>,
    /// Numbers inside of list items, by node.
    pub inside: PageVec<(u32, i32)>,
    /// Elements that change a counter. They may have no box to tell.
    pub counting: Vec<u32>,
    /// Quotation marks are not closed by the elements that open them, so the
    /// depth of others depends on what comes before.
    pub odd_quotes: bool,
}

impl Shown {
    pub fn memory(&self) -> usize {
        let texts: usize = self.texts.iter().map(|t| t.1.len()).sum();
        self.texts.capacity() * 24 + texts + self.inside.bytes() + self.counting.capacity() * 4
    }
}

/// Where generated text belongs: 0 for `::before`, 1 for `::after` and 2 for
/// `::marker`.
fn place_of(node: NodeId, which: u8) -> u64 {
    (node.index() as u64) << 2 | u64::from(which)
}

/// The element of an entry in [`Shown::texts`].
pub fn element_of(place: u64) -> Option<NodeId> {
    NodeId::from_index((place >> 2) as usize)
}

/// Whether an element with this style changes counters.
pub fn counts(st: &ComputedStyle) -> bool {
    let r = &*st.rare;
    !(r.counter_reset.is_empty() && r.counter_increment.is_empty() && r.counter_set.is_empty())
}

/// Whether a style shows counters.
pub fn shows_counters(st: &ComputedStyle) -> bool {
    use ContentItem::{Counter, Counters};
    matches!(&st.rare.content, Content::Items(i)
        if i.iter().any(|i| matches!(i, Counter(..) | Counters(..))))
}

/// Anonymous styles by parent style and variant.
pub type Derived = HashMap<(u32, u8), u32>;

/// Appends a style and returns its number.
pub fn push_style(styles: &mut Vec<Rc<ComputedStyle>>, st: Rc<ComputedStyle>) -> u32 {
    styles.push(st);
    styles.len() as u32 - 1
}

/// What is needed to build a single element of a page again.
pub struct Part<'a> {
    pub tree: &'a mut Tree,
    pub styles: &'a mut Vec<Rc<ComputedStyle>>,
    pub derived: &'a mut Derived,
    /// Positions in `styles` by address.
    pub known: &'a mut HashMap<usize, u32>,
    pub root: u32,
    pub body: u32,
    /// The box that gets the element's box as its only child.
    pub parent: u32,
    /// The box is on a line.
    pub atomic: bool,
    /// See [`raised`]. Those inside of the element are left out.
    pub raised: &'a [NodeId],
    /// The numbers of list items.
    pub numbers: &'a HashMap<u32, i32>,
    /// What counters show, by place.
    pub texts: &'a HashMap<u64, Vec<Box<str>>>,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Class {
    Inline,
    /// Absolutely positioned boxes.
    Oof,
    Float,
    Block,
    Part(Kind),
    Caption,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Mode {
    Empty,
    Inline,
    Block,
}

/// Text of an inline formatting context while it is open.
struct Buf {
    text: String,
    /// The text ends in a place where a collapsible space would vanish.
    space: bool,
}

/// An open box.
struct Ctx {
    /// `NONE` for an inline box that waits for content to get its next piece.
    id: u32,
    last: u32,
    style: u32,
    kind: Kind,
    /// Opened by the builder, not by an element.
    anon: bool,
    mode: Mode,
    /// Inline content other than floats and positioned boxes was added.
    has_inline: bool,
    /// Inline: an earlier piece existed or was skipped.
    split: bool,
    node: Option<NodeId>,
    buf: Option<Buf>,
    /// The space in front of a box out of the flow, for what follows it.
    gap: Option<(u32, u32)>,
}

struct Frame {
    node: NodeId,
    child: Option<NodeId>,
    style: u32,
    deco: u32,
    /// Has a context to close.
    ctx: bool,
    /// So many boxes were opened to turn the content.
    turned: u8,
    /// How lines run in it.
    flow: WritingMode,
    /// Counters before this one are not changed inside.
    fence: usize,
    /// Next ordinal and step, for lists.
    list: Option<(i32, i32)>,
    /// Not an element: between one in the top layer and the one around it.
    raised: bool,
}

struct Counter {
    name: Rc<str>,
    value: i32,
    /// Lives until the frame stack is shorter than this.
    depth: usize,
}

/// An open box whose first letter may have a style of its own.
struct Letter {
    /// The number of frames when its element is open.
    depth: usize,
    node: NodeId,
    /// Not after there was something on the first line.
    style: Option<Rc<ComputedStyle>>,
    /// The first line of what is around is not in here.
    fence: bool,
}

/// What building asks about a style again and again.
#[derive(Clone, Copy, PartialEq, Eq)]
struct Facts {
    /// The kind that `flags` are for.
    kind: Kind,
    flags: u16,
    percent_height: bool,
    /// Counters inside are apart.
    apart: bool,
}

impl Facts {
    fn new(kind: Kind, st: &ComputedStyle) -> Self {
        Facts {
            kind,
            flags: flags_of(kind, st),
            percent_height: percent_height(st),
            apart: st.contains().has(Contain::STYLE),
        }
    }
}

struct Builder<'a> {
    doc: &'a Document,
    nodes: Nodes<'a>,
    map: &'a StyleMap,
    images: &'a dyn ImageResolver,
    /// Quirks mode, not only limited quirks.
    quirks: bool,
    tree: Tree,
    styles: Vec<Rc<ComputedStyle>>,
    /// By position in `styles`.
    facts: Vec<Option<Facts>>,
    derived: Derived,
    /// Styles of pseudo-elements, or of everything when `part` is set.
    known: HashMap<usize, u32>,
    shown: Shown,
    /// Where the current generated text belongs, and how many counters it has
    /// shown already.
    place: (u64, usize),
    /// Bytes of text that the style made, see [`Tree::made`], and of all text.
    made: usize,
    texts_len: usize,
    /// Counters that were looked at.
    looked: usize,
    /// Text from the style was asked for.
    took: bool,
    /// Only one element is built.
    part: bool,
    /// With `part`, what [`Part`] says.
    numbers: Option<&'a HashMap<u32, i32>>,
    texts: Option<&'a HashMap<u64, Vec<Box<str>>>>,
    /// Something depends on what comes before the element, or the other way
    /// around, so it cannot be built alone.
    entangled: bool,
    /// How lines run around the root element.
    flow: WritingMode,
    depth: usize,
    ctx: Vec<Ctx>,
    frames: Vec<Frame>,
    /// What is left of the nodes assigned to open slots, with the number of
    /// frames then.
    slots: Vec<(usize, FlatChildren<'a>)>,
    counters: Vec<Counter>,
    /// The elements with open quotation marks.
    quotes: Vec<NodeId>,
    spare: Vec<String>,
    root: u32,
    body: u32,
    /// See [`raised`].
    raised: Vec<NodeId>,
    /// The boxes of those that were built already, and the ones that they
    /// would be in.
    lifted: Vec<(NodeId, u32, u32)>,
    /// What was open around elements in the top layer that are open, and what
    /// was the first box in the initial containing block.
    stash: Vec<(Vec<Ctx>, u32)>,
    /// Empty if there is no `::first-letter`.
    letters: Vec<Letter>,
    has_letters: bool,
    /// A space between parts of a table and what comes next: style, decoration.
    gap: Option<(u32, u32)>,
    has_first_lines: bool,
    /// The boxes whose first line has a style of its own, outer ones first.
    heads: Vec<Head>,
    /// Styles of first letters inside other elements, by both styles.
    inner_letters: HashMap<(u32, u32), u32>,
}

/// The elements in the top layer that have a box there, topmost last. Others
/// in the list are not rendered.
pub fn raised(
    nodes: Nodes,
    map: &StyleMap,
    images: &dyn ImageResolver,
    skips: &crate::skip::Skips,
) -> Vec<NodeId> {
    let list = map.top_layer();
    if list.is_empty() {
        return Vec::new();
    }
    let doc = nodes.doc;
    let hides = |n: NodeId| {
        let Some(st) = map.get(n) else { return true };
        let display = st.layout.display;
        let html = doc.is_html_element(n);
        display == Display::None
            || leaf_tag(doc.tag(n).unwrap_or(a::DIV), html)
            || html && doc.tag(n) == Some(a::OBJECT) && images.element_image(doc, n).is_some()
            || display != Display::Contents
                && crate::skip::can_skip(box_kind(st))
                && skips.skips(st, n.index() as u32)
    };
    let fits = |n: &NodeId| {
        let shown = doc.is_alive(*n)
            && doc.is_element(*n)
            && map.get(*n).is_some_and(|s| {
                s.layout.overlay && !matches!(s.layout.display, Display::None | Display::Contents)
            });
        let special = matches!(doc.tag(*n), Some(a::BODY | a::BR | a::WBR));
        if !shown || special && doc.is_html_element(*n) || Some(*n) == doc.document_element() {
            return false;
        }
        let mut last = None;
        for up in nodes.ancestors(*n) {
            if doc.is_element(up) && hides(up) {
                return false;
            }
            last = Some(up);
        }
        last == Some(doc.root())
    };
    let mut out: Vec<NodeId> = Vec::new();
    for n in list.iter().filter(|n| fits(n)) {
        if !out.contains(n) {
            out.push(*n);
        }
    }
    out
}

/// The style of a box in the initial containing block without lines in it.
pub fn page_style(styles: &mut Vec<Rc<ComputedStyle>>, derived: &mut Derived, style: u32) -> u32 {
    match Turn::of(styles[style as usize].text.writing_mode) {
        Turn::None => style,
        _ => derive(styles, derived, style, MAPPED),
    }
}

/// Makes the box for a `::backdrop` with this style. It is not linked.
pub fn backdrop(tree: &mut Tree, styles: &[Rc<ComputedStyle>], style: u32) -> u32 {
    let mut rec = BoxRec::new(Kind::Block, style, None);
    rec.flags = flags_of(Kind::Block, &styles[style as usize]);
    rec.parent = 0;
    let id = push(&mut tree.boxes, rec);
    let (x, y) = (f32::NAN, f32::NAN);
    tree.abs.push(Abs { id, x, y });
    id
}

/// Puts the boxes of the top layer behind the others.
pub fn link_tops(tree: &mut Tree) {
    let mut last = tree.b(0).first;
    if last == NONE {
        return;
    }
    for i in 0..tree.tops.len() {
        let top = tree.tops[i];
        for id in [top.behind, top.id].into_iter().filter(|id| *id != NONE) {
            tree.m(last).next = id;
            last = id;
        }
    }
    tree.m(last).next = NONE;
}

impl<'a> Builder<'a> {
    fn new(doc: &'a Document, map: &'a StyleMap, images: &'a dyn ImageResolver) -> Self {
        Builder {
            doc,
            nodes: Nodes {
                doc,
                flat: map.is_flat(),
            },
            map,
            images,
            quirks: doc.quirks_mode() == lean_dom::QuirksMode::Quirks,
            tree: Tree {
                bars: map.scrollbar_room(),
                counter_styles: map.counter_styles().clone(),
                ..Tree::default()
            },
            styles: Vec::new(),
            facts: Vec::new(),
            derived: HashMap::new(),
            known: HashMap::new(),
            shown: Shown::default(),
            place: (0, 0),
            made: 0,
            texts_len: 0,
            looked: 0,
            took: false,
            part: false,
            numbers: None,
            texts: None,
            entangled: false,
            flow: WritingMode::HorizontalTb,
            depth: 0,
            ctx: Vec::new(),
            frames: Vec::new(),
            slots: Vec::new(),
            counters: Vec::new(),
            quotes: Vec::new(),
            spare: Vec::new(),
            root: NONE,
            body: NONE,
            raised: Vec::new(),
            lifted: Vec::new(),
            stash: Vec::new(),
            letters: Vec::new(),
            has_letters: map.has_first_letters(),
            gap: None,
            has_first_lines: map.has_first_lines(),
            heads: Vec::new(),
            inner_letters: HashMap::new(),
        }
    }
}

/// Builds the box of one element inside `p.parent`, which must be able to take
/// it without an anonymous box in between. Returns false if the element cannot
/// be built alone. Whatever happens, `first` of the parent is overwritten.
pub fn build_part(
    doc: &Document,
    map: &StyleMap,
    images: &dyn ImageResolver,
    p: Part,
    node: NodeId,
) -> bool {
    let mut b = Builder::new(doc, map, images);
    let Some(outer) = b.nodes.parent(node) else {
        return false;
    };
    b.part = true;
    (b.numbers, b.texts) = (Some(p.numbers), Some(p.texts));
    b.tree = std::mem::take(p.tree);
    (b.made, b.texts_len) = (b.tree.made.min(MAX_MADE), b.tree.text.len());
    b.styles = std::mem::take(p.styles);
    b.derived = std::mem::take(p.derived);
    b.known = std::mem::take(p.known);
    (b.root, b.body) = (p.root, p.body);
    b.raised = p.raised.to_vec();
    let mut at = p.parent;
    while at != NONE {
        b.depth += 1;
        at = b.tree.b(at).parent;
    }
    let rec = *b.tree.b(p.parent);
    // Everything in other spaces is built with the outermost element there.
    b.entangled = Turn::inside(&b.styles[rec.style as usize]) != Turn::None;
    b.tree.m(p.parent).first = NONE;
    let mut ctx = Ctx::new(p.parent, rec.style, rec.kind);
    ctx.mode = Mode::Block;
    if p.atomic {
        // The text is there already.
        ctx.mode = Mode::Inline;
        ctx.buf = Some(Buf {
            text: String::new(),
            space: false,
        });
    }
    b.ctx.push(ctx);
    let deco = b.outer_decorations(outer);
    b.frames.push(Frame {
        node: outer,
        child: None,
        style: rec.style,
        deco,
        ctx: false,
        turned: 0,
        flow: WritingMode::HorizontalTb,
        fence: 0,
        list: None,
        raised: false,
    });
    b.element(node, deco);
    b.run(1);
    find_leads(&mut b.tree, &mut b.styles, &b.heads);
    b.entangled |= b.shown.odd_quotes || !b.quotes.is_empty();
    // Something may be cut off, although much of the rest is gone by now. A
    // new page counts from the start.
    b.entangled |= b.took && b.made == MAX_MADE;
    b.tree.made = b.made;
    let mut ok = !b.entangled && b.ctx.len() == 1;
    if p.atomic {
        let text = b.ctx.first().and_then(|c| c.buf.as_ref());
        ok &= text.is_some_and(|b| b.text == OBJECT);
    }
    *p.tree = b.tree;
    *p.styles = b.styles;
    *p.derived = b.derived;
    *p.known = b.known;
    ok
}

pub fn build(
    doc: &Document,
    map: &StyleMap,
    images: &dyn ImageResolver,
    skips: crate::skip::Skips,
) -> Built {
    build_tree(doc, map, images, skips, None)
}

/// For an embedded block, intern just the styles used below it. In particular
/// do not walk the whole page for top-layer elements or background images.
pub fn build_tree(
    doc: &Document,
    map: &StyleMap,
    images: &dyn ImageResolver,
    skips: crate::skip::Skips,
    block: Option<(NodeId, f32)>,
) -> Built {
    let mut b = Builder::new(doc, map, images);
    b.tree.skips = skips;
    if block.is_some() {
        b.part = true;
    } else {
        b.raised = raised(b.nodes, map, images, &b.tree.skips);
        b.styles = map.styles().to_vec();
        if map.has_anchors() {
            b.tree.anchored = true;
            crate::anchor::forget_in_flow(&mut b.styles);
        }
        b.flow = principal_mode(doc, map);
    }
    // Box 0 is the initial containing block.
    let mut initial = ComputedStyle::default();
    Rc::make_mut(&mut initial.layout).display = Display::Block;
    let turned = Turn::of(b.flow) != Turn::None;
    let mut kind = Kind::Block;
    if turned {
        Rc::make_mut(&mut initial.text).writing_mode = b.flow;
        kind = Kind::Flex;
        b.tree.turns = true;
    }
    b.styles.push(Rc::new(initial));
    let style = b.styles.len() as u32 - 1;
    let mut rec = BoxRec::new(kind, style, None);
    rec.flags |= BFC;
    b.tree.boxes.push(rec);
    b.ctx.push(Ctx::new(0, style, kind));
    if turned {
        let inner = b.derive(style, INNER_BOX);
        b.open(Kind::Block, Class::Block, inner, None, BFC);
    }
    if let Some((node, height)) = block {
        // SVG owns the position, clipping and effects. Only inherited text
        // properties pass through to the anonymous HTML block.
        let mut container = ComputedStyle::default();
        if let Some(st) = map.get(node) {
            container.text = st.text.clone();
        }
        let layout = Rc::make_mut(&mut container.layout);
        layout.display = Display::Block;
        layout.height = Size::Length(LengthPercentage::Px(height));
        let style = push_style(&mut b.styles, Rc::new(container));
        b.open(Kind::Block, Class::Block, style, Some(node), BFC);
        b.root = b.top().id;
        b.enter(node, (style, style), NONE, true, None);
        b.run(0);
    } else if let Some(root) = doc.document_element() {
        b.element(root, NONE);
        b.run(0);
    }
    if turned {
        b.close_ctx();
    }
    b.close_ctx();
    for node in std::mem::take(&mut b.raised) {
        let Some(&(_, id, from)) = b.lifted.iter().find(|l| l.0 == node) else {
            continue;
        };
        let mut behind = NONE;
        let st = map.backdrop(node);
        if let Some(st) = st.filter(|s| s.layout.display != Display::None) {
            let style = b.intern(st);
            let style = page_style(&mut b.styles, &mut b.derived, style);
            behind = backdrop(&mut b.tree, &b.styles, style);
        }
        b.tree.tops.push(Top {
            node,
            id,
            behind,
            from,
        });
    }
    link_tops(&mut b.tree);
    crate::trims::find_trims(&mut b.tree, &b.styles);
    find_leads(&mut b.tree, &mut b.styles, &b.heads);
    b.shown.odd_quotes |= !b.quotes.is_empty();
    b.tree.made = b.made;
    let mut images = HashMap::new();
    style_images(&b.styles, b.images, &mut images);
    Built {
        tree: b.tree,
        styles: b.styles,
        images,
        root: b.root,
        body: b.body,
        derived: b.derived,
        shown: b.shown,
    }
}

/// How lines run on the page: as in the body, or else in the root element.
fn principal_mode(doc: &Document, map: &StyleMap) -> WritingMode {
    let Some(root) = doc.document_element() else {
        return WritingMode::HorizontalTb;
    };
    let is_body = |n: &NodeId| doc.tag(*n) == Some(a::BODY) && doc.is_html_element(*n);
    let body = doc.children(root).find(is_body);
    let shown = |n: NodeId| map.get(n).filter(|s| s.layout.display != Display::None);
    let of = body.and_then(shown).or_else(|| shown(root));
    of.map_or(WritingMode::HorizontalTb, |s| s.text.writing_mode)
}

impl Ctx {
    fn new(id: u32, style: u32, kind: Kind) -> Self {
        Ctx {
            id,
            last: NONE,
            style,
            kind,
            anon: false,
            mode: Mode::Empty,
            has_inline: false,
            split: false,
            node: None,
            buf: None,
            gap: None,
        }
    }
    fn tableish(&self) -> bool {
        matches!(
            self.kind,
            Kind::Table | Kind::RowGroup | Kind::Row | Kind::ColumnGroup
        )
    }
    fn flexish(&self) -> bool {
        matches!(self.kind, Kind::Flex | Kind::Grid)
    }
}

fn accepts(parent: Kind, child: Class) -> bool {
    matches!(
        (parent, child),
        (
            Kind::Table,
            Class::Caption
                | Class::Part(Kind::RowGroup | Kind::Row | Kind::Column | Kind::ColumnGroup)
        ) | (Kind::RowGroup, Class::Part(Kind::Row))
            | (Kind::Row, Class::Part(Kind::Cell))
            | (Kind::ColumnGroup, Class::Part(Kind::Column))
    )
}

/// `align-content` of a block container: the part of the free space above its
/// content.
pub fn content_shift(st: &ComputedStyle) -> Option<f32> {
    match st.rare.align_content.safety().0 {
        Align::Center | Align::SpaceAround | Align::SpaceEvenly => Some(0.5),
        Align::End | Align::FlexEnd | Align::LastBaseline => Some(1.0),
        Align::Normal | Align::Auto => None,
        _ => Some(0.0),
    }
}

/// Whether this is the box of a picture that has failed, with its text, and so high as the
/// page says: what does not fit is not to be seen over what comes next.
pub fn cuts_text(doc: &Document, node: NodeId, kind: Kind, st: &ComputedStyle) -> bool {
    let l = &st.layout;
    let fixed = !crate::sized::is_auto(&l.height) || !matches!(l.max_height, Size::None);
    kind == Kind::Block && fixed && doc.tag(node) == Some(a::IMG) && doc.is_html_element(node)
}

// An explicitly empty alt suppresses the title as well.
fn alternative(doc: &Document, node: NodeId) -> &str {
    doc.attr(node, a::ALT)
        .or_else(|| doc.attr(node, a::TITLE))
        .unwrap_or("")
}

pub fn clips(st: &ComputedStyle) -> bool {
    st.layout.overflow_x != Overflow::Visible
        || st.layout.overflow_y != Overflow::Visible
        || st.contains().has(Contain::PAINT)
}

fn is_space(b: u8) -> bool {
    matches!(b, b' ' | b'\t' | b'\n' | b'\r' | b'\x0C')
}

pub fn collapses(ws: WhiteSpace) -> bool {
    matches!(
        ws,
        WhiteSpace::Normal | WhiteSpace::Nowrap | WhiteSpace::PreLine
    )
}

/// Whether percentage heights in this box refer to the height that its own
/// would refer to: always for anonymous blocks, and more in quirks mode.
pub fn passes_height(b: &BoxRec, styles: &[Rc<ComputedStyle>], quirks: bool) -> bool {
    if !quirks {
        let st = &styles[b.style as usize];
        return b.node == 0
            && b.kind == Kind::Block
            && !b.has(ABS | FLOAT | ATOMIC)
            && crate::sized::is_auto(&st.layout.height)
            && !is_inner(st)
            // Generated boxes are not anonymous.
            && !matches!(st.rare.content, Content::Items(_));
    }
    b.kind == Kind::Inline
        || b.kind == Kind::Block
            && !b.has(ABS)
            && crate::sized::is_auto(&styles[b.style as usize].layout.height)
}

/// Whether the content limits the height, even a given one, or is only a part
/// of what makes it.
pub fn content_limits(st: &ComputedStyle) -> bool {
    let key = |s: &Size| matches!(s, Size::MinContent | Size::MaxContent | Size::FitContent);
    // A height from the width is at least that of the content.
    let grows = st.rare.aspect_ratio.ratio.is_some()
        && st.layout.min_height == Size::Auto
        && crate::sized::is_auto(&st.layout.height);
    key(&st.layout.min_height)
        || key(&st.layout.max_height)
        || grows
        || crate::sized::has_height(st)
}

pub fn percent_height(st: &ComputedStyle) -> bool {
    let p = |s: &Size| match s {
        Size::Length(l) => l.has_percent(),
        s => matches!(s, Size::Stretch),
    };
    let i = |v: &LengthOrAuto| matches!(v, LengthOrAuto::Length(l) if l.has_percent());
    let moved = st.layout.position == Position::Relative;
    p(&st.layout.height)
        || p(&st.layout.min_height)
        || p(&st.layout.max_height)
        || moved && (i(st.inset().top) || i(st.inset().bottom))
}

fn has_side_edges(st: &ComputedStyle) -> bool {
    has_edge(st, true) || has_edge(st, false)
}

/// Whether the beginning or end of an inline box takes space.
fn has_edge(st: &ComputedStyle, start: bool) -> bool {
    let zero = LengthOrAuto::Length(LengthPercentage::ZERO);
    let (l, v) = (&*st.layout, &*st.visual);
    if start == (st.text.direction == lean_style::Direction::Ltr) {
        v.border_left_width > 0.0
            || l.padding_left != LengthPercentage::ZERO
            || l.margin_left != zero
    } else {
        v.border_right_width > 0.0
            || l.padding_right != LengthPercentage::ZERO
            || l.margin_right != zero
    }
}

impl<'a> Builder<'a> {
    fn st(&self, i: u32) -> Rc<ComputedStyle> {
        self.styles[i as usize].clone()
    }

    /// The position of a style in `styles`.
    fn intern(&mut self, st: &Rc<ComputedStyle>) -> u32 {
        let key = Rc::as_ptr(st) as usize;
        if let Some(&i) = self.known.get(&key) {
            return i;
        }
        let i = push_style(&mut self.styles, st.clone());
        self.known.insert(key, i);
        i
    }

    /// The decorations that apply to the content of an element.
    fn outer_decorations(&mut self, node: NodeId) -> u32 {
        let mut path = Vec::new();
        let mut at = Some(node);
        while let Some(n) = at {
            if let Some(st) = self.map.get(n) {
                path.push(st.clone());
            }
            let quotes = |st: &Rc<ComputedStyle>| match &st.rare.content {
                Content::Items(i) => i.contains(&ContentItem::OpenQuote),
                _ => false,
            };
            self.entangled |= self.map.before(n).is_some_and(quotes);
            at = self.nodes.parent(n);
        }
        let mut deco = NONE;
        for st in path.iter().rev() {
            if apart(st) {
                deco = NONE;
            }
            if decorates(st) {
                let style = self.intern(st);
                let parent = deco;
                deco = push(&mut self.tree.decos, Deco { parent, style });
            }
        }
        deco
    }

    /// Works until only `rest` elements are open.
    fn run(&mut self, rest: usize) {
        while self.frames.len() > rest {
            let open = self.frames.len();
            let Some(f) = self.frames.last_mut() else {
                break;
            };
            let Some(c) = f.child else {
                self.close_element();
                continue;
            };
            f.child = match self.slots.last_mut() {
                Some((n, left)) if *n == open => left.next(),
                _ => self.doc.next_sibling(c),
            };
            let (style, deco, parent) = (f.style, f.deco, f.node);
            match self.doc.kind(c) {
                Some(NodeKind::Text) => {
                    // Text of a closed <details> is hidden like its elements.
                    if self.doc.tag(parent) == Some(a::DETAILS)
                        && self.doc.attr(parent, a::OPEN).is_none()
                    {
                        continue;
                    }
                    if let Some(t) = self.doc.text(c) {
                        self.text(t, style, deco, Some(c));
                    }
                }
                Some(NodeKind::Element) => self.element(c, deco),
                _ => {}
            }
        }
    }

    // ----- elements -----

    fn element(&mut self, node: NodeId, deco: u32) {
        if !self.raised.is_empty() && self.raised.contains(&node) {
            if !self.part {
                self.lift(node);
            } else if self.frames.len() > 1 {
                return self.pass_by(node);
            }
        }
        let found = match self.part {
            true => self.map.get(node).map(|st| self.intern(st)),
            false => self.map.style_index(node),
        };
        let Some(raw) = found else { return };
        let style = self.adapt(raw, false);
        let st = self.st(style);
        let display = st.layout.display;
        if display == Display::None {
            return;
        }
        if self.has_letters && self.map.first_letter(node).is_some()
            || self.has_first_lines && self.map.first_line(node).is_some()
        {
            self.tree.lettered.insert(node.index() as u32);
        }
        let tag = self.doc.tag(node).unwrap_or(a::DIV);
        let html = self.doc.is_html_element(node);
        self.count(node, &st);
        let list = if html && matches!(tag, a::OL | a::UL | a::MENU | a::DIR) {
            Some(self.list_start(node, tag == a::OL))
        } else {
            None
        };

        let is_root = self.root == NONE;
        let mut deco = if apart(&st) { NONE } else { deco };
        if decorates(&st) {
            deco = push(
                &mut self.tree.decos,
                Deco {
                    parent: deco,
                    style,
                },
            );
        }
        if display == Display::Contents {
            if leaf_tag(tag, html) {
                return;
            }
            if self.map.before(node).is_some() || self.map.after(node).is_some() {
                push(&mut self.tree.loose, node.index() as u32);
            }
            self.enter(node, (style, style), deco, false, list);
            return;
        }
        if html {
            match tag {
                a::BR => return self.line_break(node, style),
                a::WBR => return self.text("\u{200B}", style, deco, Some(node)),
                _ => {}
            }
        }
        if self.special(node, tag, html, style, &st, deco) {
            return;
        }
        // Table columns only carry sizes.
        let depth = self.ctx.len() + self.depth;
        if depth >= MAX_DEPTH {
            self.entangled |= self.part;
            let (kind, class) = match class_of(&st) {
                Class::Inline if box_kind(&st) == Kind::Inline => (Kind::Inline, Class::Inline),
                _ => (Kind::Block, Class::Block),
            };
            // A line has a piece of each inline box that is open.
            let lines = self.ctx.len() - self.base();
            let boxed = depth < MAX_PLAIN && (kind == Kind::Block || lines < MAX_DEPTH);
            let mut style = style;
            if boxed {
                self.tree.plain = true;
                style = self.derive(style, if kind == Kind::Block { PLAIN } else { PLAIN_INLINE });
                self.open(kind, class, style, Some(node), 0);
            }
            self.enter(node, (style, style), deco, boxed, list);
            return;
        }
        let kind = box_kind(&st);
        let turned = !is_root && self.turns(raw, kind);
        let odd = is_odd(&st) || html && matches!(tag, a::BUTTON | a::FIELDSET | a::LEGEND);
        let (style, st) = match turned && !odd {
            true => {
                let style = self.adapt(raw, true);
                (style, self.st(style))
            }
            false => (style, st),
        };
        let mut flags = 0;
        if html && tag == a::BUTTON {
            flags |= BUTTON | BFC;
        }
        if is_root || html && tag == a::FIELDSET {
            flags |= BFC;
        }
        if cuts_text(self.doc, node, kind, &st) {
            flags |= CLIP;
        }
        self.open(kind, class_of(&st), style, Some(node), flags);
        if html && tag == a::LEGEND && kind == Kind::Block {
            let id = self.top().id;
            let b = *self.tree.b(id);
            let outer = self.nodes.parent(node).filter(|p| {
                b.parent != NONE && {
                    let p = p.index() as u32;
                    let outer = self.tree.b(b.parent);
                    // With columns it is content like any other.
                    outer.node == p
                        && outer.kind == Kind::Block
                        && !crate::update::has_columns(&self.st(outer.style))
                }
            });
            let first = b.parent != NONE && self.tree.b(b.parent).first == id;
            if first && b.in_flow() && outer.is_some_and(|p| self.doc.tag(p) == Some(a::FIELDSET)) {
                let b = self.tree.m(id);
                b.extra |= LEGEND;
                b.flags |= BFC;
            }
        }
        if matches!(kind, Kind::Cell | Kind::Column | Kind::ColumnGroup) && html {
            let span = |name, max: u32| {
                let v = self
                    .doc
                    .attr(node, name)
                    .and_then(|v| v.trim().parse().ok());
                v.unwrap_or(1u32).min(max)
            };
            let spans = match kind {
                Kind::Cell => span(a::COLSPAN, 1000).max(1) << 16 | span(a::ROWSPAN, 65534),
                _ => span(a::SPAN, 1000).max(1),
            };
            let default = if kind == Kind::Cell { 1 << 16 | 1 } else { 1 };
            if spans != default {
                let id = self.top().id;
                self.tree.spans.push((id, spans));
            }
        }
        if is_root {
            self.root = self.top().id;
        } else if tag == a::BODY && html && self.body == NONE && self.frames.len() == 1 {
            self.body = self.top().id;
            // The viewport takes the body's overflow if the root has none.
            let root_clips = self.root != NONE && {
                let s = self.tree.b(self.root).style;
                clips(&self.styles[s as usize])
            };
            if !root_clips && self.body != NONE {
                let body = self.tree.m(self.body);
                body.flags &= !CLIP;
                if body.in_flow() && !keeps_inside(body.kind, &st) {
                    body.flags &= !BFC;
                }
            }
        }
        if display == Display::ListItem {
            let map = self.map;
            self.marker(node, map.marker(node), style, deco);
        }
        if self.tree.skips.skips(&st, node.index() as u32) && crate::skip::can_skip(kind) {
            if turned && !odd {
                // As large as if there were lines in the other direction.
                self.tree.turns = true;
                let id = self.top().id;
                let b = self.tree.m(id);
                b.kind = Kind::Flex;
                b.flags |= BFC;
            }
            self.close_ctx();
            self.end_counters();
            return;
        }
        if self.has_letters && kind != Kind::Inline {
            self.letter(node, kind, class_of(&st));
        }
        let mut boxes = 0;
        let mut inside = style;
        if turned {
            (boxes, inside) = self.turn(raw, odd);
        }
        let line = match self.has_first_lines {
            true => self.map.first_line(node),
            false => None,
        };
        if let Some(line) = line {
            let id = self.top().id;
            if id != NONE && matches!(self.tree.b(id).kind, Kind::Block | Kind::Cell) {
                let line = self.intern(line);
                let line = self.adapt(line, false);
                self.heads.push(Head { id, line });
            }
        }
        self.enter(node, (style, inside), deco, true, list);
        if let Some(f) = self.frames.last_mut() {
            f.turned = boxes;
        }
        if html && tag == a::IMG {
            // The picture has failed: this is a box with its text, and not
            // with what script has put into the element.
            if let Some(f) = self.frames.last_mut() {
                f.child = None;
            }
            let alt = alternative(self.doc, node);
            self.text(alt, inside, deco, None);
        }
    }

    /// What comes next, an element in the top layer, has its box in the
    /// initial containing block. Ends when this frame is closed.
    fn lift(&mut self, node: NodeId) {
        let BoxRec { first, style, .. } = *self.tree.b(0);
        let mut ctx = Ctx::new(0, style, Kind::Block);
        ctx.mode = Mode::Block;
        self.tree.m(0).first = NONE;
        let around = std::mem::replace(&mut self.ctx, vec![ctx]);
        self.stash.push((around, first));
        self.frames.push(Frame {
            node,
            child: None,
            style,
            deco: NONE,
            ctx: false,
            turned: 0,
            flow: WritingMode::HorizontalTb,
            fence: self.frames.last().map_or(0, |f| f.fence),
            list: None,
            raised: true,
        });
    }

    /// The end of [`lift`](Self::lift); its frame is gone already.
    fn lower(&mut self, node: NodeId) {
        // What the element did to counters is seen by those after it.
        let depth = self.frames.len();
        for c in self.counters.iter_mut().rev() {
            if c.depth <= depth {
                break;
            }
            c.depth = depth;
        }
        let id = self.tree.b(0).first;
        let mut from = NONE;
        if let Some((ctx, first)) = self.stash.pop() {
            // An inline box may still wait for its next piece.
            let box_of = |c: &Ctx| Some(c.id).filter(|id| *id != NONE);
            from = ctx.iter().rev().find_map(box_of).unwrap_or(NONE);
            self.ctx = ctx;
            self.tree.m(0).first = first;
        }
        if id != NONE && self.tree.b(id).node as usize == node.index() {
            self.lifted.push((node, id, from));
        }
    }

    /// Leaves out an element, but not its number.
    fn pass_by(&mut self, node: NodeId) {
        let Some(st) = self.map.get(node) else { return };
        let list = |f: &Frame| f.list.is_some();
        if st.layout.display == Display::ListItem {
            if let Some(i) = self.list_of_item().filter(|i| list(&self.frames[*i])) {
                self.number(node, i);
            }
        }
    }

    /// A box was opened for an element: what `::first-letter` applies to in it.
    fn letter(&mut self, node: NodeId, kind: Kind, class: Class) {
        let holds_lines = matches!(kind, Kind::Block | Kind::Cell);
        if !holds_lines && !matches!(class, Class::Oof | Class::Float) {
            self.no_letter();
        }
        let style = self.map.first_letter(node);
        let fence = !holds_lines || class != Class::Block;
        if fence || style.is_some() {
            self.letters.push(Letter {
                depth: self.frames.len() + 1,
                node,
                style: style.filter(|_| holds_lines).cloned(),
                fence,
            });
        }
    }

    /// The first line has something else in front of any letter.
    fn no_letter(&mut self) {
        for l in self.letters.iter_mut().rev() {
            l.style = None;
            if l.fence {
                break;
            }
        }
    }

    /// The style for the first letter of a text in the style `inner`.
    fn letter_style(&mut self, inner: u32) -> Option<u32> {
        let fence = self.letters.iter().rposition(|l| l.fence).unwrap_or(0);
        let mut open = self.letters[fence..].iter().rev();
        let (node, st) = open.find_map(|l| Some((l.node, l.style.clone()?)))?;
        let raw = self.intern(&st);
        let direct = self
            .frames
            .last()
            .is_some_and(|f| f.node == node && f.style == inner);
        let style = match self.map.get(node) {
            Some(block) if !direct && self.flow() == WritingMode::HorizontalTb => {
                match self.inner_letters.get(&(raw, inner)) {
                    Some(&i) => i,
                    None => {
                        let st = st.letter_inside(block, &self.styles[inner as usize]);
                        let i = push_style(&mut self.styles, Rc::new(st));
                        self.inner_letters.insert((raw, inner), i);
                        i
                    }
                }
            }
            _ => raw,
        };
        let drop = self.styles[style as usize].extra().initial_letter;
        let style = if drop.0 > 0.0 && self.flow() == WritingMode::HorizontalTb {
            let base = &self.styles[inner as usize].text;
            let mut cap = (*self.styles[style as usize]).clone();
            crate::letter::size_initial(&mut cap, base, drop);
            push_style(&mut self.styles, Rc::new(cap))
        } else {
            style
        };
        Some(self.adapt(style, false))
    }

    /// How lines run around what comes next.
    fn flow(&self) -> WritingMode {
        self.frames.last().map_or(self.flow, |f| f.flow)
    }

    /// Whether the lines of an element run in another direction than those
    /// around it.
    fn turns(&self, style: u32, kind: Kind) -> bool {
        let mode = self.styles[style as usize].text.writing_mode;
        Turn::of(mode) != Turn::of(self.flow())
            && matches!(
                kind,
                Kind::Block | Kind::Flex | Kind::Grid | Kind::Table | Kind::Cell
            )
    }

    /// The style as it is where lines run as they do here. Unless the element
    /// turns its content, that goes for its own ones, too.
    fn adapt(&mut self, style: u32, turns: bool) -> u32 {
        let (flow, t) = (self.flow(), &self.styles[style as usize].text);
        let own = t.writing_mode;
        if own == WritingMode::HorizontalTb && flow == own {
            return style;
        }
        let around = Turn::of(flow);
        let mode = match turns || Turn::of(own) == around {
            true => own,
            false => flow,
        };
        if around == Turn::None && mode == own && t.text_shadow.is_empty() {
            return style;
        }
        let i = MODES.iter().position(|m| *m == mode).unwrap_or(0) as u8;
        self.derive(style, MAPPED + around as u8 * 8 + i)
    }

    /// Opens the box for the content of the element whose box was just opened,
    /// with lines in its own direction. If the element's box has other things
    /// to do (`odd`), there is one more around it. Returns how many there are,
    /// and the style for text.
    fn turn(&mut self, raw: u32, odd: bool) -> (u8, u32) {
        self.tree.turns = true;
        let style = self.adapt(raw, true);
        let id = self.top().id;
        let b = self.tree.m(id);
        if odd {
            let lead = self.derive(style, LEAD);
            self.open(Kind::Flex, Class::Block, lead, None, BFC);
        } else {
            b.kind = Kind::Flex;
            b.flags |= BFC;
            if let Some(c) = self.ctx.last_mut() {
                let mut own = Ctx::new(id, style, Kind::Flex);
                (own.node, own.gap) = (c.node, c.gap);
                *c = own;
            }
        }
        let inner = self.derive(style, INNER_BOX);
        let kind = box_kind(&self.styles[inner as usize]);
        self.open(kind, Class::Block, inner, None, BFC);
        (1 + u8::from(odd), inner)
    }

    /// `own` is the style of the element's box, `style` the one of its content.
    #[inline]
    fn enter(
        &mut self,
        node: NodeId,
        (own, style): (u32, u32),
        deco: u32,
        ctx: bool,
        list: Option<(i32, i32)>,
    ) {
        let child = match self.nodes.flat {
            false => self.doc.first_child(node),
            true => self.first_in_flat_tree(node),
        };
        let outer = self.frames.last().map_or(0, |f| f.fence);
        let flow = match ctx {
            true => self.styles[style as usize].text.writing_mode,
            false => self.flow(),
        };
        let kind = self.ctx.last().map_or(Kind::Block, |c| c.kind);
        let apart = ctx && self.facts(kind, own).apart;
        self.frames.push(Frame {
            fence: if apart { self.counters.len() } else { outer },
            node,
            child,
            style,
            deco,
            ctx,
            turned: 0,
            flow,
            list,
            raised: false,
        });
        let map = self.map;
        if let Some(st) = map.before(node) {
            self.generated(node, 0, st, deco);
        }
    }

    /// The first child in the flat tree. If the others are not next to it,
    /// they are kept in `slots`.
    fn first_in_flat_tree(&mut self, node: NodeId) -> Option<NodeId> {
        let mut all = self.doc.flat_children(node);
        let first = all.next()?;
        if self.doc.assigned_slot(first).is_some() {
            self.slots.push((self.frames.len() + 1, all));
        }
        Some(first)
    }

    fn close_element(&mut self) {
        let Some(f) = self.frames.last() else { return };
        let (node, deco) = (f.node, f.deco);
        if f.raised {
            self.frames.pop();
            return self.lower(node);
        }
        let map = self.map;
        if let Some(st) = map.after(node) {
            self.generated(node, 1, st, deco);
        }
        if let Some(f) = self.frames.pop() {
            for _ in 0..f.turned {
                self.close_ctx();
            }
            if f.ctx {
                self.close_ctx();
            }
        }
        let depth = self.frames.len();
        if self.slots.last().is_some_and(|s| s.0 > depth) {
            self.slots.pop();
        }
        while self.letters.last().is_some_and(|l| l.depth > depth) {
            self.letters.pop();
        }
        self.end_counters();
    }

    fn end_counters(&mut self) {
        let depth = self.frames.len();
        while self.counters.last().is_some_and(|c| c.depth > depth) {
            self.counters.pop();
        }
    }

    /// Replaced elements and form controls. Returns true if handled.
    fn special(
        &mut self,
        node: NodeId,
        tag: lean_dom::Atom,
        html: bool,
        style: u32,
        st: &ComputedStyle,
        deco: u32,
    ) -> bool {
        let class = class_of(st);
        if !html {
            if tag != a::SVG {
                return false;
            }
            let mut r = self.natural(node, None, None);
            // Not the size of the picture, which may have been drawn for the
            // size of the box.
            let px = |n| {
                let v = self.doc.attr(node, n)?.trim();
                let v = v.strip_suffix("px").unwrap_or(v);
                v.parse::<f32>().ok().filter(|v| *v >= 0.0 && v.is_finite())
            };
            (r.w, r.h) = (px(a::WIDTH), px(a::HEIGHT));
            r.ratio = match (r.w, r.h) {
                (Some(w), Some(h)) if w > 0.0 && h > 0.0 => Some(w / h),
                _ => None,
            };
            if let Some(v) = self
                .doc
                .attr(node, a::VIEW_BOX)
                .filter(|_| r.ratio.is_none())
            {
                let mut n = v
                    .split(|c: char| c.is_ascii_whitespace() || c == ',')
                    .filter(|s| !s.is_empty())
                    .map(|s| s.parse::<f32>().unwrap_or(0.0));
                let (w, h) = (n.nth(2).unwrap_or(0.0), n.next().unwrap_or(0.0));
                if w > 0.0 && h > 0.0 && (w / h).is_finite() {
                    r.ratio = Some(w / h);
                }
            }
            if r.ratio.is_none() {
                (r.w, r.h) = (r.w.or(Some(300.0)), r.h.or(Some(150.0)));
            }
            self.replaced(node, style, class, r);
            return true;
        }
        // A single image replaces the element's contents, including its children.
        if let Content::Items(items) = &st.rare.content {
            if let [ContentItem::Url(url)] = &items[..] {
                if let Some(image) = self.images.url_image(url) {
                    self.replaced(node, style, class, self.picture(image));
                    return true;
                }
            }
        }
        let attr = |n| self.doc.attr(node, n);
        let number = |n| attr(n).and_then(|v| v.trim().parse::<f32>().ok());
        match tag {
            a::IMG => {
                let mut r = self.natural(node, None, None);
                if r.image.is_none() {
                    let failed = self.is_gone(node);
                    let alt = alternative(self.doc, node);
                    if failed && !alt.is_empty() {
                        if self.ctx.len() + self.depth >= MAX_DEPTH {
                            self.text(alt, style, deco, Some(node));
                            return true;
                        }
                        // A normal box so scripts can measure the text in onerror.
                        return false;
                    }
                    // Reserve space for a missing-image marker only without alt.
                    r.broken = failed
                        && attr(a::ALT).is_none()
                        && (attr(a::SRC).is_some()
                            || attr(a::SRCSET).is_some()
                            || self.doc.parent(node).and_then(|p| self.doc.tag(p)) == Some(a::PICTURE));
                    let side = if r.broken { 16.0 } else { 0.0 };
                    r.w = Some(side);
                    r.h = Some(side);
                }
                self.replaced(node, style, class, r);
            }
            a::CANVAS => {
                let (w, h) = (number(a::WIDTH), number(a::HEIGHT));
                let r = self.natural(node, w.or(Some(300.0)), h.or(Some(150.0)));
                self.replaced(node, style, class, r);
            }
            a::VIDEO | a::IFRAME | a::EMBED => {
                let mut r = self.natural(node, Some(300.0), Some(150.0));
                if tag == a::IFRAME {
                    r.ratio = None;
                }
                r.video_controls = tag == a::VIDEO && self.doc.attr(node, a::CONTROLS).is_some();
                self.replaced(node, style, class, r);
            }
            a::AUDIO => {
                let r = self.natural(node, Some(300.0), Some(54.0));
                self.replaced(node, style, class, r);
            }
            a::OBJECT => {
                let r = self.natural(node, None, None);
                if r.image.is_none() {
                    return false;
                }
                self.replaced(node, style, class, r);
            }
            a::INPUT if self.is_dressed(node, st) => return false,
            a::INPUT => self.input(node, style, class, deco),
            a::TEXTAREA => {
                // Not what is in elements inside, which only scripts put there.
                let doc = self.doc;
                let text = doc.textarea_value(node);
                let (text, gray) = match text.is_empty() {
                    true => (attr(a::PLACEHOLDER).unwrap_or("").to_owned(), true),
                    false => (text, false),
                };
                let count = |n, fallback| {
                    number(n)
                        .filter(|v| v.is_finite() && *v >= 1.0)
                        .map(f32::floor)
                        .unwrap_or(fallback)
                        .min(1000.0)
                };
                let c = Control {
                    kind: ControlKind::TextArea,
                    cols: count(a::COLS, 20.0),
                    rows: count(a::ROWS, 2.0),
                    measure: (0, 0),
                    value: 0.0,
                    tint: None,
                    hint: NONE,
                    parts: [NONE; 2],
                };
                self.control(node, style, class, c, &text, gray);
            }
            a::SELECT => self.select(node, style, class),
            a::PROGRESS | a::METER => {
                let (value, tint) = crate::controls::gauge(self.doc, node);
                let c = Control {
                    kind: match tag {
                        a::METER => ControlKind::Meter,
                        _ => ControlKind::Progress,
                    },
                    cols: 0.0,
                    rows: 0.0,
                    measure: (0, 0),
                    value,
                    tint,
                    hint: NONE,
                    parts: [NONE; 2],
                };
                self.control(node, style, class, c, "", false);
            }
            _ => return false,
        }
        true
    }

    fn natural(&self, node: NodeId, w: Option<f32>, h: Option<f32>) -> Replaced {
        let image = self.images.element_image(self.doc, node);
        if let Some(i) = image {
            return self.picture(i);
        }
        Replaced {
            image: None,
            w,
            h,
            ratio: match (w, h) {
                (Some(w), Some(h)) if w > 0.0 && h > 0.0 => Some(w / h),
                _ => None,
            },
            broken: false,
            video_controls: false,
        }
    }

    /// A picture may have only some of the natural dimensions.
    fn picture(&self, i: ResolvedImage) -> Replaced {
        let (w, h) = (i.size.width.max(0.0), i.size.height.max(0.0));
        let known = self.images.intrinsic_size(i.id).unwrap_or(IntrinsicSize {
            width: Some(w),
            height: Some(h),
            ratio: Some(w / h),
        });
        let good = |q: &f32| q.is_finite() && *q > 0.0;
        // The sizes themselves may be those of a denser picture.
        Replaced {
            image: Some(i.id),
            w: known.width.map(|_| w),
            h: known.height.map(|_| h),
            ratio: known.ratio.filter(good),
            broken: false,
            video_controls: false,
        }
    }

    /// Pictures are not turned, but what is their width here is the height.
    fn along(&self, r: Replaced) -> Replaced {
        if Turn::of(self.flow()) == Turn::None {
            return r;
        }
        Replaced {
            w: r.h,
            h: r.w,
            ratio: r.ratio.map(|q| 1.0 / q),
            ..r
        }
    }

    fn replaced(&mut self, node: NodeId, style: u32, class: Class, r: Replaced) {
        let mut r = self.along(r);
        let zoom = self.styles[style as usize].extra().zoom;
        if zoom != 1.0 {
            (r.w, r.h) = (r.w.map(|v| v * zoom), r.h.map(|v| v * zoom));
        }
        let i = push(&mut self.tree.replaced, r);
        self.leaf(Kind::Replaced, i, node, style, class);
    }

    /// Whether an `<img>` will not get a picture any more, as far as is known.
    fn is_gone(&self, node: NodeId) -> bool {
        let doc = self.doc;
        let blank = |n| doc.attr(node, n).is_none_or(|v| v.trim().is_empty());
        let chosen = doc.parent(node).and_then(|p| doc.tag(p)) == Some(a::PICTURE);
        blank(a::SRC) && blank(a::SRCSET) && !chosen || self.images.has_failed(doc, node)
    }

    /// Adds a box without children. As a part of a table it stands in a line, like letters.
    fn leaf(&mut self, kind: Kind, aux: u32, node: NodeId, style: u32, class: Class) -> u32 {
        let class = whole(class);
        let mut rec = self.record(kind, style, Some(node));
        rec.aux = aux;
        rec.flags |= BFC;
        self.add(rec, class)
    }

    /// Whether this is a check box or radio button without its native look, to which the page
    /// gives contents: tabs, switches and stars are made that way. It is a box like others.
    fn is_dressed(&self, node: NodeId, st: &ComputedStyle) -> bool {
        let kind = self.doc.attr(node, a::TYPE).unwrap_or("").trim();
        st.rare.appearance == Appearance::None
            && (kind.eq_ignore_ascii_case("checkbox") || kind.eq_ignore_ascii_case("radio"))
            && (self.map.before(node).is_some() || self.map.after(node).is_some())
    }

    fn input(&mut self, node: NodeId, style: u32, class: Class, _deco: u32) {
        let doc = self.doc;
        let attr = |n| doc.attr(node, n);
        let kind = attr(a::TYPE).unwrap_or("text").trim().to_ascii_lowercase();
        let value = doc.current_value(node);
        let mut c = Control {
            kind: ControlKind::Text,
            cols: 0.0,
            rows: 1.0,
            measure: (0, 0),
            value: 0.0,
            tint: None,
            hint: NONE,
            parts: [NONE; 2],
        };
        let checked = f32::from(u8::from(attr(a::CHECKED).is_some()));
        match kind.as_str() {
            "hidden" => {}
            "image" => {
                let mut r = self.natural(node, None, None);
                r.broken = r.image.is_none();
                self.replaced(node, style, class, r);
            }
            "file" => {
                c.kind = ControlKind::File;
                // The value attribute cannot select a file.
                let name = doc
                    .typed_value(node)
                    .filter(|v| !v.is_empty())
                    .unwrap_or("No file chosen");
                self.control(node, style, class, c, name, false);
            }
            "submit" | "reset" | "button" => {
                c.kind = ControlKind::Push;
                let fallback = match kind.as_str() {
                    "submit" => "Submit",
                    "reset" => "Reset",
                    _ => "",
                };
                self.control(node, style, class, c, value.unwrap_or(fallback), false);
            }
            "checkbox" | "radio" => {
                c.kind = match kind.as_str() {
                    "radio" => ControlKind::Radio,
                    _ => ControlKind::Check,
                };
                c.value = checked;
                self.control(node, style, class, c, "", false);
            }
            "range" => {
                c.kind = ControlKind::Range;
                c.value = crate::controls::range(doc, node);
                self.control(node, style, class, c, "", false);
            }
            "color" => {
                c.kind = ControlKind::Color;
                c.tint = Some(crate::controls::swatch(
                    value,
                    doc.attr_by_name(node, "alpha").is_some(),
                ));
                self.control(node, style, class, c, "", false);
            }
            "date" | "month" | "week" | "time" | "datetime-local" => {
                let pattern = crate::controls::date_pattern(&kind);
                c.measure = self.keep_text(pattern);
                if kind == "date" {
                    c.kind = ControlKind::Date;
                }
                self.control(
                    node,
                    style,
                    class,
                    c,
                    value.filter(|v| !v.is_empty()).unwrap_or(pattern),
                    false,
                );
            }
            _ => {
                c.cols = attr(a::SIZE)
                    .filter(|_| kind != "number")
                    .and_then(|v| v.trim().parse::<f32>().ok())
                    .filter(|v| *v >= 1.0)
                    .unwrap_or(20.0)
                    .min(1000.0);
                match value.filter(|v| !v.is_empty()) {
                    Some(v) if kind == "password" => {
                        let dots = "\u{2022}".repeat(v.chars().count().min(200));
                        self.control(node, style, class, c, &dots, false);
                    }
                    Some(v) => self.control(node, style, class, c, v, false),
                    None => {
                        let p = attr(a::PLACEHOLDER).unwrap_or("");
                        if p.contains(['\r', '\n']) {
                            self.control(node, style, class, c, &p.replace(['\r', '\n'], ""), true);
                        } else {
                            self.control(node, style, class, c, p, true);
                        }
                    }
                }
            }
        }
    }

    fn select(&mut self, node: NodeId, style: u32, class: Class) {
        let custom = self.styles[style as usize].rare.appearance == Appearance::BaseSelect;
        let options = crate::controls::options(self.doc, node, custom);
        let c = Control {
            kind: if options.rows.is_some() {
                ControlKind::List
            } else {
                ControlKind::Select
            },
            cols: 0.0,
            rows: options.rows.unwrap_or(1) as f32,
            measure: self.keep_text(&options.samples),
            value: options.selected_row.map_or(0.0, |row| (row + 1) as f32),
            tint: None,
            hint: NONE,
            parts: [NONE; 2],
        };
        self.control(node, style, class, c, &options.shown, false);
    }

    fn control(
        &mut self,
        node: NodeId,
        style: u32,
        class: Class,
        mut c: Control,
        mut text: &str,
        is_hint: bool,
    ) {
        let map = self.map;
        c.parts = map.control_parts(node).map(|part| part.map_or(NONE, |s| self.intern(s)));
        let own = map.placeholder(self.doc, node).filter(|_| is_hint && !text.is_empty());
        if let Some(st) = own {
            c.hint = self.intern(st);
            if st.layout.display == Display::None {
                text = "";
            }
        }
        let i = push(&mut self.tree.controls, c);
        let id = self.leaf(Kind::Control, i, node, style, class);
        if id == NONE || text.is_empty() {
            return;
        }
        let (mut inner, mut lines) = (style, NONE);
        if decorates(&self.styles[style as usize]) {
            lines = push(
                &mut self.tree.decos,
                Deco {
                    parent: NONE,
                    style,
                },
            );
        }
        if c.hint != NONE {
            inner = self.adapt(c.hint, false);
            if decorates(&self.styles[c.hint as usize]) {
                let d = Deco {
                    parent: lines,
                    style: c.hint,
                };
                lines = push(&mut self.tree.decos, d);
            }
        }
        let inner = self.derive(inner, if c.hint != NONE { HINT } else { BLOCK });
        let mut rec = BoxRec::new(Kind::Block, inner, None);
        rec.parent = id;
        rec.flags |= BFC;
        let child = push(&mut self.tree.boxes, rec);
        self.tree.m(id).first = child;
        // A context of its own, so that it does not disturb the open ones.
        let outer = std::mem::take(&mut self.ctx);
        self.ctx.push(Ctx::new(child, inner, Kind::Block));
        if c.kind == ControlKind::File && c.parts[0] != NONE {
            let button = c.parts[0];
            if self.styles[button as usize].layout.display != Display::None {
                self.open(Kind::Block, Class::Inline, button, None, BFC);
                let label = if self.doc.attr(node, a::MULTIPLE).is_some() {
                    "Choose Files"
                } else {
                    "Choose File"
                };
                self.text_run(label, button, NONE, None, None);
                self.close_ctx();
            }
        }
        self.text_run(text, inner, lines, None, None);
        self.close_ctx();
        self.ctx = outer;
    }

    fn line_break(&mut self, node: NodeId, style: u32) {
        self.no_letter();
        self.place(Class::Inline);
        let rec = self.record(Kind::Break, style, Some(node));
        self.link_top(rec);
        if let Some(b) = self.buf() {
            b.text.push('\n');
            b.space = true;
        }
    }

    // ----- text -----

    fn buf(&mut self) -> Option<&mut Buf> {
        let i = self.base();
        self.ctx.get_mut(i)?.buf.as_mut()
    }

    fn text(&mut self, text: &str, style: u32, deco: u32, node: Option<NodeId>) {
        if !self.letters.is_empty() && text != "\u{200B}" {
            if let Some(at) = first_letter(text) {
                if let Some(letter) = self.letter_style(style) {
                    return self.lettered(text, at, (style, letter), deco, node);
                }
            }
        }
        self.text_run(text, style, deco, node, None);
    }

    /// A text with a letter that has a style of its own.
    fn lettered(
        &mut self,
        text: &str,
        at: std::ops::Range<usize>,
        (style, letter): (u32, u32),
        deco: u32,
        node: Option<NodeId>,
    ) {
        self.no_letter();
        let run = |b: &mut Self, part: std::ops::Range<usize>, style, deco, before| {
            let id = b.text_run(&text[part.clone()], style, deco, node, before);
            if id != NONE && node.is_some() && part.end <= u32::MAX as usize {
                let part = (part.start as u32, part.end as u32);
                b.tree.pieces.insert(id, part);
            }
        };
        run(self, 0..at.start, style, deco, None);
        let st = self.st(letter);
        let mut own = deco;
        if class_of(&st) == Class::Float {
            own = NONE;
        }
        if decorates(&st) {
            let d = Deco {
                parent: own,
                style: letter,
            };
            own = push(&mut self.tree.decos, d);
        }
        self.open(box_kind(&st), class_of(&st), letter, None, 0);
        run(self, at.clone(), letter, own, None);
        self.close_ctx();
        let before = text[at.clone()].chars().next_back();
        run(self, at.end..text.len(), style, deco, before);
    }

    /// Adds a text box, unless nothing of the text shows. If `before` is
    /// given, this character comes before it, wherever that is.
    fn text_run(
        &mut self,
        text: &str,
        style: u32,
        deco: u32,
        node: Option<NodeId>,
        before: Option<char>,
    ) -> u32 {
        if text.is_empty() {
            return NONE;
        }
        let st = self.styles[style as usize].text.clone();
        let ws = st.white_space;
        if text.bytes().all(is_space) {
            let c = &self.ctx[self.base()];
            if c.tableish() {
                // It shows in front of what is not a part of the table.
                self.gap = Some((style, deco));
                return NONE;
            }
            if c.flexish() {
                return NONE;
            }
            let kept = !collapses(ws) || (ws == WhiteSpace::PreLine && text.contains('\n'));
            let at_start = c.mode != Mode::Inline || c.buf.as_ref().is_none_or(|b| b.space);
            if at_start && !kept {
                return NONE;
            }
        }
        // Other cases can make a letter three times as long.
        if self.texts_len + 3 * text.len() > MAX_TEXT {
            self.entangled = true;
            return NONE;
        }
        self.place(Class::Inline);
        let mask = letters::mask(&self.styles[style as usize]);
        let Some(buf) = self.buf() else { return NONE };
        let start = buf.text.len();
        let changed;
        let text = match (mask, st.text_transform) {
            (Some(mask), _) => {
                changed = letters::masked(text, mask, !collapses(ws));
                &changed
            }
            (None, TextTransform::None) => text,
            (None, t) => {
                let before = before.or(buf.text.chars().next_back());
                let lang = st.lang.as_ref().map_or("", |l| l);
                changed = letters::transform(text, t, before, lang, !collapses(ws));
                &changed
            }
        };
        let shown;
        let text = match letters::may_have_controls(text) {
            false => text,
            true => {
                shown = letters::show_controls(text);
                &shown
            }
        };
        append(buf, text, ws);
        let len = buf.text.len() - start;
        self.texts_len += len;
        if len == 0 {
            return NONE;
        }
        let mut rec = BoxRec::new(Kind::Text, style, node);
        rec.first = start as u32;
        rec.aux = len as u32;
        rec.set_deco(deco);
        self.link_top(rec)
    }

    /// Stores text that is not part of a line.
    fn keep_text(&mut self, mut text: &str) -> (u32, u32) {
        if self.texts_len + text.len() > MAX_TEXT {
            self.entangled = true;
            text = "";
        }
        self.texts_len += text.len();
        let start = self.tree.text.len() as u32;
        self.tree.text.push_str(text);
        (start, text.len() as u32)
    }

    // ----- contexts -----

    fn top(&self) -> &Ctx {
        // The initial containing block stays open until the end.
        &self.ctx[self.ctx.len() - 1]
    }

    /// Index of the innermost open box that is not inline.
    fn base(&self) -> usize {
        self.ctx
            .iter()
            .rposition(|c| c.kind != Kind::Inline)
            .unwrap_or(0)
    }

    #[inline]
    fn facts(&mut self, kind: Kind, style: u32) -> Facts {
        match self.facts.get(style as usize) {
            Some(Some(f)) if f.kind == kind => *f,
            _ => self.find_facts(kind, style),
        }
    }

    fn find_facts(&mut self, kind: Kind, style: u32) -> Facts {
        let i = style as usize;
        let f = Facts::new(kind, &self.styles[i]);
        // A part of a page has only few boxes.
        if !self.part {
            if i >= self.facts.len() {
                self.facts.resize(self.styles.len(), None);
            }
            self.facts[i] = Some(f);
        }
        f
    }

    fn record(&mut self, kind: Kind, style: u32, node: Option<NodeId>) -> BoxRec {
        let mut rec = BoxRec::new(kind, style, node);
        rec.flags = self.facts(kind, style).flags;
        if self.root != NONE
            && node.is_some()
            && !matches!(kind, Kind::Inline | Kind::Text | Kind::Break)
            && self.styles[style as usize]
                .extra()
                .view_transition_name
                .is_some()
        {
            rec.flags |= LAYER;
        }
        rec
    }

    /// Links a box as the last child of context `i`.
    fn link(&mut self, i: usize, mut rec: BoxRec) -> u32 {
        let c = &self.ctx[i];
        let (parent, last, flex) = (c.id, c.last, c.flexish());
        rec.parent = parent;
        if flex {
            // `float` has no effect on flex and grid items.
            rec.flags = rec.flags & !FLOAT | BFC;
            let st = &self.styles[rec.style as usize];
            if st.layout.z_index != ZIndex::Auto {
                rec.flags |= LAYER;
            }
            self.tree.ordered |= st.rare.order != 0;
        }
        let pct = rec.kind != Kind::Text && self.facts(rec.kind, rec.style).percent_height;
        let out = rec.flags & ABS != 0;
        let id = push(&mut self.tree.boxes, rec);
        if out {
            let (x, y) = (f32::NAN, f32::NAN);
            self.tree.abs.push(Abs { id, x, y });
        }
        if pct && !out {
            let at = if self.tree.b(parent).kind == Kind::Inline {
                self.ctx[self.base()].id
            } else {
                parent
            };
            self.tree.m(at).flags |= PCT_H;
            // Percentages may look for a height further up.
            let mut at = at;
            while at != 0 && passes_height(self.tree.b(at), &self.styles, self.quirks) {
                at = self.tree.b(at).parent;
                self.tree.m(at).flags |= PCT_H;
            }
        }
        if last == NONE {
            self.tree.m(parent).first = id;
        } else {
            self.tree.m(last).next = id;
        }
        self.ctx[i].last = id;
        id
    }

    fn link_top(&mut self, rec: BoxRec) -> u32 {
        self.link(self.ctx.len() - 1, rec)
    }

    /// Finds the place for a new box of a class and links it there.
    fn add(&mut self, mut rec: BoxRec, class: Class) -> u32 {
        let i = self.place(class);
        if class == Class::Block && rec.node != 0 && i + 1 < self.ctx.len() {
            rec.flags |= NO_START;
        }
        let atomic = class == Class::Inline && rec.kind != Kind::Inline;
        if atomic {
            self.no_letter();
            rec.flags |= ATOMIC | BFC;
        }
        let id = self.link(i, rec);
        if atomic {
            if let Some(b) = self.buf() {
                b.text.push_str(OBJECT);
                b.space = false;
            }
        }
        id
    }

    /// Opens a box for an element.
    fn open(&mut self, kind: Kind, class: Class, style: u32, node: Option<NodeId>, flags: u16) {
        let mut ctx = Ctx::new(NONE, style, kind);
        ctx.node = node;
        if kind == Kind::Inline {
            // Gets a box when there is something to put into it.
            self.ctx.push(ctx);
            return;
        }
        let mut rec = self.record(kind, style, node);
        rec.flags |= flags;
        if class == Class::Caption {
            rec.flags |= CAPTION;
        }
        ctx.id = self.add(rec, class);
        ctx.gap = self.gap.take();
        self.ctx.push(ctx);
    }

    fn push_anon(&mut self, i: usize, kind: Kind) {
        let variant = match kind {
            Kind::Table => TABLE,
            Kind::Row => ROW,
            Kind::Cell => CELL,
            _ => BLOCK,
        };
        let style = self.derive(self.ctx[i].style, variant);
        let mut rec = BoxRec::new(kind, style, None);
        if matches!(kind, Kind::Table | Kind::Cell) {
            rec.flags |= BFC;
        }
        let id = self.link(i, rec);
        let mut c = Ctx::new(id, style, kind);
        c.anon = true;
        // Suspended inline boxes stay on top.
        self.ctx.insert(i + 1, c);
    }

    /// Whether a box below context `b`, reached through anonymous ones only,
    /// takes a table part.
    fn outer_takes(&self, b: usize, class: Class) -> bool {
        for c in self.ctx[..b].iter().rev() {
            if accepts(c.kind, class) {
                return true;
            }
            if !c.anon {
                break;
            }
        }
        false
    }

    /// Prepares the open boxes for a child of the class and returns the index
    /// of the one that takes it.
    fn place(&mut self, class: Class) -> usize {
        let b = self.make_room(class);
        if class != Class::Oof {
            self.gap = None;
        }
        b
    }

    /// Adds the space that was in front of the inline content that follows to
    /// context `i`.
    fn fill_gap(&mut self, i: usize) {
        let Some((style, deco)) = self.gap.take() else {
            return;
        };
        let ws = self.styles[style as usize].text.white_space;
        if self.ctx[i].kind != Kind::Inline {
            self.start_inline(i);
        }
        let mut bufs = self.ctx[..=i].iter_mut().rev();
        let Some(buf) = bufs.find_map(|c| c.buf.as_mut()) else {
            return;
        };
        if collapses(ws) && buf.space {
            return;
        }
        let start = buf.text.len();
        append(buf, " ", ws);
        let len = buf.text.len() - start;
        if len == 0 || start > u32::MAX as usize / 2 {
            return;
        }
        let mut rec = BoxRec::new(Kind::Text, style, None);
        (rec.first, rec.aux) = (start as u32, len as u32);
        rec.set_deco(deco);
        self.link(i, rec);
    }

    fn make_room(&mut self, class: Class) -> usize {
        // Each round opens or closes an anonymous box; the longest chain is
        // table, row, cell.
        let out = matches!(class, Class::Oof | Class::Float);
        for _ in 0..16 {
            let b = self.base();
            let (kind, anon, mode) = (self.ctx[b].kind, self.ctx[b].anon, self.ctx[b].mode);
            let (tableish, flexish) = (self.ctx[b].tableish(), self.ctx[b].flexish());
            let part = matches!(class, Class::Part(_) | Class::Caption);
            if part {
                if accepts(kind, class) {
                    return b;
                }
                if anon && kind == Kind::Table && self.outer_takes(b, class) {
                    // A cell after other content of a row is a cell of that row.
                    self.close_at(b);
                    continue;
                }
                if tableish && (!anon || kind == Kind::Table) {
                    let wrap = match (kind, class) {
                        (Kind::Table | Kind::RowGroup, Class::Part(Kind::Cell)) => Kind::Row,
                        (Kind::ColumnGroup, _) => return b,
                        _ if kind == Kind::Row => Kind::Cell,
                        _ => Kind::Row,
                    };
                    self.push_anon(b, wrap);
                    continue;
                }
            }
            if tableish {
                if class == Class::Oof {
                    return b;
                }
                // An anonymous row inside of a real table takes any content.
                let below = self.ctx[..b].iter().rfind(|c| c.kind != Kind::Inline);
                let real = below.is_some_and(|c| c.tableish() && !c.anon);
                let leave = if part {
                    self.outer_takes(b, class)
                } else {
                    !real
                };
                if anon && b > 0 && leave {
                    self.close_at(b);
                    let c = &self.ctx[b - 1];
                    let inline = c.kind == Kind::Inline && c.id != NONE;
                    if kind == Kind::Table && class == Class::Inline && inline {
                        self.fill_gap(b - 1);
                    }
                } else {
                    self.push_anon(
                        b,
                        if kind == Kind::Row {
                            Kind::Cell
                        } else {
                            Kind::Row
                        },
                    );
                    if kind == Kind::Row && class == Class::Inline {
                        self.fill_gap(b + 1);
                    }
                }
                continue;
            }
            if flexish {
                match class {
                    Class::Inline => self.push_anon(b, Kind::Block),
                    Class::Oof | Class::Float | Class::Block => return b,
                    _ => {
                        self.push_anon(b, Kind::Table);
                    }
                }
                continue;
            }
            // A block container.
            if class == Class::Oof && anon && b + 1 == self.ctx.len() {
                // Text in a flex or grid container ends in front of a box
                // that is out of the flow; that one is the container's child.
                let below = self.ctx[..b].iter().rfind(|c| c.kind != Kind::Inline);
                if below.is_some_and(|c| c.flexish()) {
                    self.close_at(b);
                    continue;
                }
            }
            if class == Class::Inline || out {
                if b + 1 < self.ctx.len() {
                    self.materialize(b);
                    let b = self.base();
                    self.ctx[b].has_inline = true;
                    return self.ctx.len() - 1;
                }
                if out {
                    return b;
                }
                if mode == Mode::Block {
                    self.push_anon(b, Kind::Block);
                    continue;
                }
                self.start_inline(b);
                return b;
            }
            if part && b + 1 < self.ctx.len() {
                // The table around parts in an inline box is an inline one.
                self.materialize(b);
                self.no_letter();
                let top = self.ctx.len() - 1;
                self.push_anon(top, Kind::Table);
                let b = self.base();
                let table = self.ctx[b].id;
                self.tree.m(table).flags |= ATOMIC;
                if let Some(text) = self.ctx[..b].iter_mut().rev().find_map(|c| c.buf.as_mut()) {
                    text.text.push_str(OBJECT);
                    text.space = false;
                }
                continue;
            }
            // The beginning of an inline box stays in front of the block.
            let begins = |c: &Ctx| {
                c.id == NONE && !c.split && has_edge(&self.styles[c.style as usize], true)
            };
            if self.ctx[b + 1..].iter().any(begins) {
                self.materialize(b);
                continue;
            }
            self.suspend(b);
            // Anonymous blocks hold only lines, anonymous cells also blocks.
            if anon && b > 0 && (kind == Kind::Block || part && self.outer_takes(b, class)) {
                let next = self.ctx.len();
                self.close_at(b);
                debug_assert!(self.ctx.len() < next);
                continue;
            }
            if mode == Mode::Inline {
                self.wrap(b);
            }
            self.ctx[b].mode = Mode::Block;
            if class == Class::Block {
                return b;
            }
            self.push_anon(b, Kind::Table);
        }
        debug_assert!(false, "no place for {class:?}");
        self.base()
    }

    fn start_inline(&mut self, b: usize) {
        if self.ctx[b].buf.is_none() {
            let text = self.spare.pop().unwrap_or_default();
            self.ctx[b].buf = Some(Buf { text, space: true });
        }
        self.ctx[b].mode = Mode::Inline;
        self.ctx[b].has_inline = true;
    }

    /// Gives every open inline box above `b` a box to put content into.
    fn materialize(&mut self, b: usize) {
        let mut b = b;
        if self.ctx[b].mode == Mode::Block {
            self.push_anon(b, Kind::Block);
            b += 1;
        }
        self.start_inline(b);
        for i in b + 1..self.ctx.len() {
            if self.ctx[i].id != NONE {
                continue;
            }
            let (style, node, split) = (self.ctx[i].style, self.ctx[i].node, self.ctx[i].split);
            let mut rec = self.record(Kind::Inline, style, node);
            if split {
                rec.flags |= NO_START;
            }
            let id = self.link(i - 1, rec);
            self.ctx[i].id = id;
            self.ctx[i].last = NONE;
        }
    }

    /// Ends the current pieces of the inline boxes above `b`: a block follows.
    fn suspend(&mut self, b: usize) {
        for i in b + 1..self.ctx.len() {
            let c = &mut self.ctx[i];
            c.split = true;
            if c.id != NONE {
                self.tree.boxes[c.id as usize].flags |= NO_END;
                c.id = NONE;
                c.last = NONE;
            }
        }
    }

    /// Moves the inline content of a block container into an anonymous block.
    fn wrap(&mut self, b: usize) {
        if !self.ctx[b].has_inline {
            self.finish_inline(b, NONE);
            return;
        }
        let (id, style) = (self.ctx[b].id, self.ctx[b].style);
        let style = self.derive(style, BLOCK);
        let mut rec = BoxRec::new(Kind::Block, style, None);
        rec.parent = id;
        rec.first = self.tree.b(id).first;
        rec.flags |= self.tree.b(id).flags & PCT_H;
        let anon = push(&mut self.tree.boxes, rec);
        let mut c = rec.first;
        while c != NONE {
            self.tree.m(c).parent = anon;
            c = self.tree.b(c).next;
        }
        self.tree.m(id).first = anon;
        self.ctx[b].last = anon;
        self.finish_inline(b, anon);
        self.ctx[b].has_inline = false;
    }

    /// Stores the text of an inline formatting context that belongs to `owner`.
    fn finish_inline(&mut self, b: usize, owner: u32) {
        let Some(mut buf) = self.ctx[b].buf.take() else {
            return;
        };
        if owner != NONE {
            let text = self.tree.text.len() as u32;
            self.tree.text.push_str(&buf.text);
            let ifc = push(
                &mut self.tree.ifcs,
                Ifc {
                    text,
                    text_len: buf.text.len() as u32,
                    ..Default::default()
                },
            );
            let o = self.tree.m(owner);
            o.aux = ifc;
            o.flags |= INLINE_KIDS;
        }
        if buf.text.capacity() <= 1 << 16 && self.spare.len() < 8 {
            buf.text.clear();
            self.spare.push(buf.text);
        }
    }

    /// Closes the context at `i`, leaving suspended inline boxes above it.
    fn close_at(&mut self, i: usize) {
        if self.ctx[i].mode == Mode::Inline {
            let id = self.ctx[i].id;
            self.finish_inline(i, id);
        }
        self.ctx.remove(i);
    }

    /// Closes the innermost element's box and anonymous boxes inside it.
    fn close_ctx(&mut self) {
        while self.ctx.len() > 1 && self.top().anon {
            self.close_at(self.ctx.len() - 1);
        }
        let i = self.ctx.len() - 1;
        let c = &self.ctx[i];
        if c.kind == Kind::Inline && c.id == NONE {
            // Nothing inside, but its edges may take space, and scripts ask
            // where an element is or watch when it comes into view.
            let st = self.st(c.style);
            if c.split {
                if has_edge(&st, false) {
                    self.place(Class::Inline);
                }
            } else if has_side_edges(&st) || c.node.is_some() {
                self.place(Class::Inline);
                // `place` may have opened an anonymous block below.
            }
        }
        if self.top().kind != Kind::Inline {
            self.gap = self.top().gap;
        }
        self.close_at(self.ctx.len() - 1);
    }

    // ----- styles -----

    fn derive(&mut self, style: u32, variant: u8) -> u32 {
        derive(&mut self.styles, &mut self.derived, style, variant)
    }

    // ----- generated content -----

    /// `::before` or `::after`.
    fn generated(&mut self, node: NodeId, which: u8, st: &Rc<ComputedStyle>, deco: u32) {
        let Content::Items(items) = &st.rare.content else {
            return;
        };
        if st.layout.display == Display::None {
            return;
        }
        if self.has_letters && matches!(class_of(st), Class::Oof | Class::Float) {
            let letters = std::mem::take(&mut self.letters);
            self.has_letters = false;
            self.generated(node, which, st, deco);
            self.letters = letters;
            self.has_letters = true;
            return;
        }
        let raw = self.intern(st);
        self.count(node, st);
        let boxed = st.layout.display != Display::Contents && self.ctx.len() < MAX_DEPTH;
        let turned = boxed && self.turns(raw, box_kind(st));
        let odd = is_odd(st);
        let mut style = self.adapt(raw, turned && !odd);
        let flow = self.flow();
        let mut boxes = 0;
        if boxed {
            let st = self.st(style);
            // See `NO_START` for what these mean.
            let which = if which == 0 { NO_START } else { NO_END };
            self.open(box_kind(&st), class_of(&st), style, None, which);
            if st.layout.display == Display::ListItem {
                self.marker(node, None, style, deco);
            }
            if turned {
                (boxes, style) = self.turn(raw, odd);
                let flow = self.styles[style as usize].text.writing_mode;
                if let Some(f) = self.frames.last_mut() {
                    f.flow = flow;
                }
            }
        }
        self.place = (place_of(node, which), 0);
        // Strings side by side are one text, so that letters fit together.
        let mut text = String::new();
        for item in items.clone().iter() {
            if let ContentItem::Url(url) = item {
                if !text.is_empty() {
                    self.text(&std::mem::take(&mut text), style, deco, None);
                }
                if let Some(i) = self.images.url_image(url) {
                    self.inline_picture(style, self.picture(i));
                }
            } else {
                let t = self.content_text(node, style, item);
                text.push_str(&t[..self.take(&t)]);
            }
        }
        if !text.is_empty() {
            self.text(&text, style, deco, None);
        }
        if let Some(f) = self.frames.last_mut() {
            f.flow = flow;
        }
        for _ in 0..boxes + u8::from(boxed) {
            self.close_ctx();
        }
    }

    fn inline_picture(&mut self, style: u32, image: Replaced) {
        let r = self.along(image);
        let mut rec = BoxRec::new(Kind::Replaced, self.derive(style, INLINE), None);
        rec.aux = push(&mut self.tree.replaced, r);
        self.add(rec, Class::Inline);
    }

    /// How much of a text that the style makes is shown, which counts then.
    fn take(&mut self, text: &str) -> usize {
        let n = cut(text, MAX_MADE - self.made);
        self.made += n;
        self.took = true;
        n
    }

    /// The text of an item of `content`. Not much longer than what is shown of
    /// it, unless it is there already.
    fn content_text(&mut self, node: NodeId, style: u32, item: &ContentItem) -> Rc<str> {
        let room = MAX_MADE - self.made;
        match item {
            ContentItem::String(s) => s.clone(),
            ContentItem::Attr(name) => {
                let t = self.doc.attr_by_name(node, name).unwrap_or("");
                t[..cut(t, room)].into()
            }
            ContentItem::Url(_) => "".into(),
            ContentItem::Counter(..) | ContentItem::Counters(..) if self.part => {
                let (place, n) = self.place;
                self.place.1 += 1;
                let known = self.texts.and_then(|t| t.get(&place)?.get(n));
                self.entangled |= known.is_none();
                known.map_or("".into(), |t| (**t).into())
            }
            ContentItem::Counter(..) | ContentItem::Counters(..) if room == 0 => {
                self.show(String::new())
            }
            ContentItem::Counter(name, kind) => {
                let t = ordinal(self.counter(name).unwrap_or(0), kind, self.map);
                self.show(t)
            }
            ContentItem::Counters(name, sep, kind) => {
                let looks = self.look(1, self.counters.len());
                let all = self.counters.iter().filter(|c| looks && c.name == *name);
                let (mut t, mut any) = (String::new(), false);
                for c in all {
                    if t.len() >= room {
                        break;
                    }
                    if any {
                        t.push_str(sep);
                    }
                    t.push_str(&ordinal(c.value, kind, self.map));
                    any = true;
                }
                if !any {
                    t = ordinal(0, kind, self.map);
                }
                self.show(t)
            }
            ContentItem::OpenQuote => {
                let q = self.quote(node, style, 0);
                self.quotes.push(node);
                q
            }
            ContentItem::CloseQuote => {
                // Without one that is open there is none to close.
                let any = !self.quotes.is_empty();
                self.close_quote(node);
                match any {
                    true => self.quote(node, style, 1),
                    false => "".into(),
                }
            }
            ContentItem::NoOpenQuote => {
                self.quotes.push(node);
                "".into()
            }
            ContentItem::NoCloseQuote => {
                self.close_quote(node);
                "".into()
            }
        }
    }

    fn close_quote(&mut self, node: NodeId) {
        self.shown.odd_quotes |= self.quotes.pop() != Some(node);
    }

    fn show(&mut self, mut text: String) -> Rc<str> {
        text.truncate(cut(&text, MAX_MADE - self.made));
        let out = text.as_str().into();
        self.shown.texts.push((self.place.0, text.into()));
        out
    }

    /// The quotation mark for the current depth: 0 opens, 1 closes.
    fn quote(&self, node: NodeId, style: u32, side: usize) -> Rc<str> {
        let depth = self.quotes.len();
        match &self.styles[style as usize].text.quotes {
            Quotes::None => return "".into(),
            Quotes::Pairs(p) => {
                let pair = p.get(depth.min(p.len().saturating_sub(1)));
                return pair.map_or("".into(), |p| [&p.0, &p.1][side].clone());
            }
            Quotes::Auto => {}
        }
        // The language comes from the tree a node is in, and out of that.
        let host = |n: NodeId| self.doc.shadow_host(n).filter(|_| self.nodes.flat);
        let up = |n: &NodeId| self.doc.parent(*n).or_else(|| host(*n));
        let mut up = std::iter::successors(Some(node), up);
        let lang = up.find_map(|n| self.doc.attr(n, a::LANG)).unwrap_or("");
        let lang = lang.split('-').next().unwrap_or("").to_ascii_lowercase();
        let marks = match &*lang {
            "de" | "cs" | "sk" | "sl" | "et" | "lt" | "is" => {
                ["\u{201E}\u{201C}", "\u{201A}\u{2018}"]
            }
            "pl" | "ro" | "hu" => ["\u{201E}\u{201D}", "\u{AB}\u{BB}"],
            "fr" | "it" | "es" | "pt" | "el" | "no" | "nb" | "nn" => {
                ["\u{AB}\u{BB}", "\u{201C}\u{201D}"]
            }
            "ru" | "uk" | "be" | "bg" => ["\u{AB}\u{BB}", "\u{201E}\u{201C}"],
            "sv" | "fi" => ["\u{201D}\u{201D}", "\u{2019}\u{2019}"],
            "ja" | "zh" => ["\u{300C}\u{300D}", "\u{300E}\u{300F}"],
            _ => ["\u{201C}\u{201D}", "\u{2018}\u{2019}"],
        };
        let mark = marks[depth.min(1)].chars().nth(side);
        mark.map_or("".into(), |c| c.to_string().into())
    }

    /// Applies `counter-reset` and `counter-increment`.
    fn count(&mut self, node: NodeId, st: &ComputedStyle) {
        if !counts(st) {
            return;
        }
        self.shown.counting.push(node.index() as u32);
        if self.looked > MAX_LOOKED {
            return;
        }
        let depth = self.frames.len();
        let fence = self.frames.last().map_or(0, |f| f.fence);
        let fence = fence.min(self.counters.len());
        // A reset looks at the counters of this depth only, the others at
        // those inside the fence.
        let r = &st.rare;
        let resets = r.counter_reset.len();
        let here = match resets {
            0 => 0,
            _ => {
                let all = self.counters.iter().rev();
                all.take_while(|x| x.depth == depth).count()
            }
        };
        let others = r.counter_increment.len() + r.counter_set.len();
        let inside = self.counters.len() - fence + resets;
        if !self.look(resets, here) || !self.look(others, inside) {
            return;
        }
        for c in st.rare.counter_reset.iter() {
            let full = self.counters.len() >= MAX_COUNTERS;
            match self
                .counters
                .iter_mut()
                .rev()
                .take_while(|x| x.depth == depth)
                .find(|x| x.name == c.name)
            {
                Some(x) => x.value = c.value,
                None if full => {}
                None => self.counters.push(Counter {
                    name: c.name.clone(),
                    value: c.value,
                    depth,
                }),
            }
        }
        for c in st.rare.counter_increment.iter() {
            let full = self.counters.len() >= MAX_COUNTERS;
            let inside = &mut self.counters[fence..];
            match inside.iter_mut().rev().find(|x| x.name == c.name) {
                Some(x) => x.value = x.value.saturating_add(c.value),
                None if full => {}
                None => self.counters.push(Counter {
                    name: c.name.clone(),
                    value: c.value,
                    depth,
                }),
            }
        }
        for c in st.rare.counter_set.iter() {
            let full = self.counters.len() >= MAX_COUNTERS;
            let inside = &mut self.counters[fence..];
            match inside.iter_mut().rev().find(|x| x.name == c.name) {
                Some(x) => x.value = c.value,
                None if full => {}
                None => self.counters.push(Counter {
                    name: c.name.clone(),
                    value: c.value,
                    depth,
                }),
            }
        }
    }

    /// Whether `among` counters may be looked at so many times more.
    fn look(&mut self, times: usize, among: usize) -> bool {
        // A list can add as many as it has.
        let all = (among + times).min(MAX_COUNTERS);
        self.looked = self.looked.saturating_add(times * all);
        self.looked <= MAX_LOOKED
    }

    fn counter(&mut self, name: &str) -> Option<i32> {
        if !self.look(1, self.counters.len()) {
            return None;
        }
        self.counters
            .iter()
            .rev()
            .find(|c| &*c.name == name)
            .map(|c| c.value)
    }

    fn list_start(&self, node: NodeId, ordered: bool) -> (i32, i32) {
        let doc = self.doc;
        let start = doc
            .attr(node, a::START)
            .and_then(|v| v.trim().parse::<i32>().ok());
        if ordered && doc.attr(node, a::REVERSED).is_some() {
            let n = || {
                if self.nodes.flat {
                    return self.items_in_flat_tree(node);
                }
                let li = |&c: &NodeId| doc.tag(c) == Some(a::LI);
                doc.children(node).filter(li).count() as i32
            };
            return (start.unwrap_or_else(n), -1);
        }
        (start.unwrap_or(1), 1)
    }

    /// The items of a list, also those in slots.
    fn items_in_flat_tree(&self, list: NodeId) -> i32 {
        let (mut n, mut open) = (0, vec![self.doc.flat_children(list)]);
        while let Some(kids) = open.last_mut() {
            match kids.next() {
                None => drop(open.pop()),
                Some(k) if self.doc.tag(k) == Some(a::LI) => n += 1,
                Some(k) if self.doc.is_slot(k) => open.push(self.doc.flat_children(k)),
                Some(_) => {}
            }
        }
        n
    }

    /// The open element that counts an item: the list, or if it is further out
    /// the parent.
    fn list_of_item(&self) -> Option<usize> {
        let mut n = self.frames.len();
        if n > 0 && self.frames[n - 1].raised {
            // The item itself is in the top layer.
            n -= 1;
        }
        let near = (n.saturating_sub(8)..n).rev();
        near.take_while(|&i| !self.frames[i].raised)
            .find(|&i| self.frames[i].list.is_some())
            .or(n.checked_sub(1))
    }

    /// The number of an item that the frame `i` counts.
    fn number(&mut self, node: NodeId, i: usize) -> i32 {
        let (next, step) = self.frames[i].list.unwrap_or((1, 1));
        let given = self.numbers.and_then(|n| n.get(&(node.index() as u32)));
        let value = given.copied().unwrap_or_else(|| {
            self.doc
                .attr(node, a::VALUE)
                .filter(|_| self.doc.tag(node) == Some(a::LI))
                .and_then(|v| v.trim().parse().ok())
                .unwrap_or(next)
        });
        self.frames[i].list = Some((value.saturating_add(step), step));
        value
    }

    /// The marker of a list item; `own` is the style of its `::marker`.
    fn marker(&mut self, node: NodeId, own: Option<&Rc<ComputedStyle>>, style: u32, deco: u32) {
        // It is not the first letter.
        let letters = std::mem::take(&mut self.letters);
        self.marker_box(node, own, style, deco);
        self.letters = letters;
    }

    fn marker_box(&mut self, node: NodeId, own: Option<&Rc<ComputedStyle>>, style: u32, deco: u32) {
        let owner = self.list_of_item();
        let mut value = 1;
        let t = self.styles[style as usize].text.clone();
        if let Some(i) = owner {
            let given = self.numbers.and_then(|n| n.get(&(node.index() as u32)));
            // The list may be further out than what is built.
            self.entangled |=
                self.part && given.is_none() && self.frames[i].list.is_none() && numbered(&t);
            value = self.number(node, i);
        }
        let inside = t.list_style_position == ListStylePosition::Inside;
        let id = self.top().id;
        let image = t
            .list_style_image
            .as_ref()
            .and_then(|u| self.images.url_image(u).map(|i| (i, u.density())));
        let content = own.map(|st| st.rare.content.clone());
        let ink = match own {
            Some(st) => {
                let ink = self.intern(st);
                self.adapt(ink, false)
            }
            None => style,
        };
        let mut text = None;
        let variant = match &t.list_style_type {
            ListStyleType::DisclosureOpen => Some(OPENED),
            ListStyleType::DisclosureClosed => Some(CLOSED),
            ListStyleType::Disc => Some(DISC),
            ListStyleType::Circle => Some(CIRCLE),
            ListStyleType::Square => Some(SQUARE),
            _ => None,
        };
        let plain = !matches!(content, Some(Content::None | Content::Items(_)));
        if let (Some(variant), true, true) = (variant, inside && image.is_none(), plain) {
            let style = self.derive(ink, variant);
            self.open(Kind::Block, Class::Inline, style, None, BFC);
            self.close_ctx();
            return;
        }
        let kind = if let Some(Content::None) = content {
            return;
        } else if let Some(Content::Items(items)) = content {
            let mut s = String::new();
            self.place = (place_of(node, 2), 0);
            for item in items.iter() {
                let t = self.content_text(node, ink, item);
                s.push_str(&t[..self.take(&t)]);
            }
            text = Some(s);
            MarkerKind::Disc
        } else if let Some((i, density)) = image {
            let scale = |v: f32| (v / density).clamp(0.0, 100000.0);
            let (w, h) = (scale(i.size.width), scale(i.size.height));
            if inside {
                let mut picture = self.picture(i);
                picture.w = Some(w);
                picture.h = Some(h);
                self.inline_picture(ink, picture);
                return;
            }
            match Turn::of(self.flow()) {
                Turn::None => MarkerKind::Image(i.id, w, h),
                _ => MarkerKind::Image(i.id, h, w),
            }
        } else {
            match &t.list_style_type {
                ListStyleType::None => return,
                ListStyleType::Disc if !inside => MarkerKind::Disc,
                ListStyleType::Circle if !inside => MarkerKind::Circle,
                ListStyleType::Square if !inside => MarkerKind::Square,
                kind => {
                    if inside && !self.part && numbered(&t) {
                        self.shown.inside.push((node.index() as u32, value));
                    }
                    let full = self.made == MAX_MADE;
                    let mut s = match full {
                        true => String::new(),
                        false => ordinal(value, kind, self.map),
                    };
                    match kind {
                        _ if full => {}
                        ListStyleType::Disc
                        | ListStyleType::Circle
                        | ListStyleType::Square
                        | ListStyleType::DisclosureOpen
                        | ListStyleType::DisclosureClosed => s.push(' '),
                        ListStyleType::String(_) => {}
                        ListStyleType::Named(n) => match custom(self.map, n) {
                            Some(_) => {
                                let (before, after) = affixes(self.map, n);
                                s = format!("{before}{s}{after}");
                            }
                            None => s.push_str(crate::counters::suffix(n)),
                        },
                        _ => s.push_str(". "),
                    }
                    s.truncate(self.take(&s));
                    text = Some(s);
                    MarkerKind::Disc
                }
            }
        };
        let kind = match text {
            Some(s) if inside => {
                // A box of its own makes the line as high as its font needs.
                if own.is_some() {
                    self.open(Kind::Inline, Class::Inline, ink, None, 0);
                    self.text(&s, ink, deco, None);
                    self.close_ctx();
                } else {
                    self.text(&s, ink, deco, None);
                }
                return;
            }
            Some(s) => {
                let (start, len) = self.keep_text(&s);
                MarkerKind::Text(start, len)
            }
            None => kind,
        };
        self.tree.m(id).flags |= MARKER;
        self.tree.markers.push(Marker {
            id,
            value,
            kind,
            style: if own.is_some() { ink } else { NONE },
            baseline: 0.0,
        });
    }
}

/// Elements without a box for their children.
fn leaf_tag(tag: lean_dom::Atom, html: bool) -> bool {
    !html && tag == a::SVG
        || html
            && matches!(
                tag,
                a::IMG
                    | a::BR
                    | a::WBR
                    | a::INPUT
                    | a::SELECT
                    | a::TEXTAREA
                    | a::CANVAS
                    | a::VIDEO
                    | a::AUDIO
                    | a::IFRAME
                    | a::EMBED
                    | a::PROGRESS
                    | a::METER
            )
}

/// Finds the pictures of backgrounds and masks.
pub fn style_images(
    styles: &[Rc<ComputedStyle>],
    images: &dyn ImageResolver,
    out: &mut HashMap<Rc<str>, (ResolvedImage, IntrinsicSize)>,
) {
    for st in styles {
        let layers = st.visual.background_image.iter();
        let border = st.rare.extra.as_deref().map(|x| &x.border_image_source);
        for layer in layers.chain(st.rare.mask_image.iter()).chain(border) {
            if let BackgroundImage::Url(u, _) = layer {
                if !out.contains_key(u) {
                    if let Some(i) = images.url_image(u) {
                        let (w, h) = (i.size.width, i.size.height);
                        let known = images.intrinsic_size(i.id).unwrap_or(IntrinsicSize {
                            width: Some(w),
                            height: Some(h),
                            ratio: Some(w / h),
                        });
                        out.insert(u.clone(), (i, known));
                    }
                }
            }
        }
    }
}

/// Decorations of ancestors do not apply inside.
fn apart(st: &ComputedStyle) -> bool {
    let l = &*st.layout;
    l.float != Float::None
        || matches!(l.position, Position::Absolute | Position::Fixed)
        || (l.display.is_inline_level() && l.display != Display::Inline)
}

/// Whether the element draws a line at its text.
pub fn decorates(st: &ComputedStyle) -> bool {
    let d = &st.rare.text_decoration_line;
    d.underline || d.overline || d.line_through
}

/// Whether the marker of a list item shows its number.
pub fn numbered(t: &TextStyle) -> bool {
    !matches!(
        t.list_style_type,
        ListStyleType::None
            | ListStyleType::Disc
            | ListStyleType::Circle
            | ListStyleType::Square
            | ListStyleType::DisclosureOpen
            | ListStyleType::DisclosureClosed
            | ListStyleType::String(_)
    )
}

const BLOCK: u8 = 0;
const TABLE: u8 = 1;
const ROW: u8 = 2;
const CELL: u8 = 3;
const INLINE: u8 = 4;
/// What is in a control with a `::placeholder`, by the style of that.
const HINT: u8 = 5;
/// The triangle of a closed and of an open `<summary>`.
const CLOSED: u8 = 6;
const OPENED: u8 = 7;
/// See `turn::inner_style`: the box with turned content, and one around it.
const INNER_BOX: u8 = 8;
const LEAD: u8 = 9;
/// Markers that are a part of the line.
const DISC: u8 = 10;
const CIRCLE: u8 = 11;
const SQUARE: u8 = 12;
/// For what is nested too deep, see `plain`.
const PLAIN: u8 = 13;
const PLAIN_INLINE: u8 = 14;
/// No variant: the entry of a style that is one of these two, see `is_plain`.
const IS_PLAIN: u8 = 15;
/// The style itself, see `turn::map_style`; plus 8 times the space around it
/// and the number of its mode.
const MAPPED: u8 = 16;
const MODES: [WritingMode; 5] = [
    WritingMode::HorizontalTb,
    WritingMode::VerticalRl,
    WritingMode::VerticalLr,
    WritingMode::SidewaysRl,
    WritingMode::SidewaysLr,
];

/// The box around one whose lines run in another direction; see `turn`.
#[inline]
pub fn turned_content(b: &BoxRec, styles: &[Rc<ComputedStyle>]) -> bool {
    b.kind == Kind::Flex && {
        let st = &styles[b.style as usize];
        (st.text.writing_mode != WritingMode::HorizontalTb || st.layout.turn != 0)
            && !is_inner(st)
            && Turn::inside(st) != Turn::around(st)
    }
}

/// Whether a box has other things to do than to turn its content.
fn is_odd(st: &ComputedStyle) -> bool {
    matches!(
        st.layout.display,
        Display::ListItem | Display::TableCell | Display::TableCaption
    )
}

pub fn box_kind(st: &ComputedStyle) -> Kind {
    match st.layout.display {
        Display::Inline => Kind::Inline,
        Display::Flex | Display::InlineFlex | Display::WebkitBox | Display::WebkitInlineBox => {
            Kind::Flex
        }
        Display::Grid | Display::InlineGrid | Display::GridLanes | Display::InlineGridLanes => {
            Kind::Grid
        }
        Display::Table | Display::InlineTable => Kind::Table,
        Display::TableRowGroup | Display::TableHeaderGroup | Display::TableFooterGroup => {
            Kind::RowGroup
        }
        Display::TableRow => Kind::Row,
        Display::TableCell => Kind::Cell,
        Display::TableColumn => Kind::Column,
        Display::TableColumnGroup => Kind::ColumnGroup,
        _ => Kind::Block,
    }
}

/// What role an element with a box of its own has.
pub fn class_of(st: &ComputedStyle) -> Class {
    let l = &*st.layout;
    if matches!(l.position, Position::Absolute | Position::Fixed) {
        return Class::Oof;
    }
    if l.float != Float::None {
        return Class::Float;
    }
    if l.display.is_inline_level() {
        return Class::Inline;
    }
    match l.display {
        Display::TableCaption => Class::Caption,
        _ => match box_kind(st) {
            k @ (Kind::RowGroup | Kind::Row | Kind::Cell | Kind::Column | Kind::ColumnGroup) => {
                Class::Part(k)
            }
            _ => Class::Block,
        },
    }
}

/// The role of something without a box for its children: it cannot be a part of a table.
fn whole(class: Class) -> Class {
    match class {
        Class::Part(_) | Class::Caption => Class::Inline,
        _ => class,
    }
}

/// [`class_of`] for this element.
pub fn role_of(doc: &Document, node: NodeId, st: &ComputedStyle) -> Class {
    let class = class_of(st);
    match leaf_tag(doc.tag(node).unwrap_or(a::DIV), doc.is_html_element(node)) {
        true => whole(class),
        false => class,
    }
}

/// Whether a box is a formatting context of its own for other reasons than
/// `overflow` and its position.
pub fn keeps_inside(kind: Kind, st: &ComputedStyle) -> bool {
    let d = st.layout.display;
    !matches!(kind, Kind::Block | Kind::RowGroup | Kind::Row)
        || matches!(d, Display::FlowRoot | Display::TableCaption)
        || (d.is_inline_level() && d != Display::Inline)
        || st.rare.column_count.is_some()
        || st.rare.column_width.is_some()
        || st.contains().has(Contain::LAYOUT)
        || (kind == Kind::Block && content_shift(st).is_some())
        || st.contains().has(Contain::PAINT)
        || st.rare.container_type != ContainerType::Normal
        || (kind == Kind::Block && crate::clamp::clamps(st))
}

/// The flags of a box that come from its own style.
pub fn flags_of(kind: Kind, st: &ComputedStyle) -> u16 {
    let l = &*st.layout;
    let mut flags = 0;
    if kind == Kind::Inline || kind == Kind::Text || kind == Kind::Break {
        return flags;
    }
    match l.position {
        Position::Absolute | Position::Fixed => flags |= ABS | BFC,
        _ if l.float != Float::None => flags |= FLOAT | BFC,
        _ => {}
    }
    let clip = clips(st)
        && !matches!(
            kind,
            Kind::RowGroup | Kind::Row | Kind::Column | Kind::ColumnGroup
        );
    if clip {
        flags |= CLIP;
        let scrolls = |o| matches!(o, Overflow::Hidden | Overflow::Scroll | Overflow::Auto);
        if scrolls(l.overflow_x) || scrolls(l.overflow_y) {
            flags |= BFC;
        }
    }
    if keeps_inside(kind, st) {
        flags |= BFC;
    }
    if l.position != Position::Static || st.is_isolated() {
        flags |= LAYER;
    }
    flags
}

/// Whether an element with style `b` gets the same boxes, apart from flags, as
/// one with style `a`: only then a new style can be put into place. Styles of
/// generated content are not looked at.
pub fn same_boxes(a: &ComputedStyle, b: &ComputedStyle) -> bool {
    let (x, y) = (&*a.layout, &*b.layout);
    let (s, t) = (&*a.text, &*b.text);
    let (v, w) = (&*a.rare, &*b.rare);
    x.display == y.display
        && class_of(a) == class_of(b)
        && percent_height(a) == percent_height(b)
        && has_side_edges(a) == has_side_edges(b)
        && decorates(a) == decorates(b)
        && s.white_space == t.white_space
        && s.text_transform == t.text_transform
        && (s.lang == t.lang || s.text_transform == TextTransform::None)
        && letters::mask(a) == letters::mask(b)
        && s.quotes == t.quotes
        && s.writing_mode == t.writing_mode
        && s.border_collapse == t.border_collapse
        && s.list_style_type == t.list_style_type
        && s.list_style_position == t.list_style_position
        && s.list_style_image == t.list_style_image
        && v.counter_reset == w.counter_reset
        && v.counter_increment == w.counter_increment
        && v.counter_set == w.counter_set
        && v.content == w.content
        && v.content_visibility == w.content_visibility
        && crate::update::has_columns(a) == crate::update::has_columns(b)
}

/// The length of the start of a text that has `most` bytes, or less if that is
/// inside of a character.
pub fn cut(text: &str, most: usize) -> usize {
    let ends = |n: &usize| text.is_char_boundary(*n);
    match text.len() <= most {
        true => text.len(),
        false => (0..=most).rev().find(ends).unwrap_or(0),
    }
}

/// Appends text with its white space processed.
#[inline(always)]
fn append(buf: &mut Buf, text: &str, ws: WhiteSpace) {
    let out = &mut buf.text;
    if !collapses(ws) {
        if text.contains('\r') {
            out.push_str(&text.replace("\r\n", "\n").replace('\r', "\n"));
        } else {
            out.push_str(text);
        }
        if !text.is_empty() {
            buf.space = text.ends_with('\n');
        }
        return;
    }
    let own = out.len();
    let bytes = text.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if is_space(bytes[i]) {
            let mut lines = 0;
            while i < bytes.len() && is_space(bytes[i]) {
                lines += usize::from(bytes[i] == b'\n');
                i += 1;
            }
            if ws == WhiteSpace::PreLine && lines > 0 {
                if out.len() > own && out.ends_with(' ') {
                    out.pop();
                }
                out.extend(std::iter::repeat_n('\n', lines));
                buf.space = true;
            } else if lines > 0 && !buf.space && vanishes(out, &text[i..]) {
                // Nothing separates these characters.
            } else if !buf.space {
                out.push(' ');
                buf.space = true;
            }
            continue;
        }
        let start = i;
        while i < bytes.len() && !is_space(bytes[i]) {
            i += 1;
        }
        // Splits next to ASCII, so on character boundaries.
        out.push_str(text.get(start..i).unwrap_or(""));
        buf.space = false;
    }
}

/// Whether the end of a line in the source between two texts is not a space.
#[inline]
fn vanishes(before: &str, after: &str) -> bool {
    #[cold]
    fn look(before: &str, after: &str) -> bool {
        let (a, b) = (before.chars().next_back(), after.chars().next());
        let (Some(a), Some(b)) = (a, b) else {
            return false;
        };
        a == '\u{200B}' || b == '\u{200B}' || letters::is_asian(a) && letters::is_asian(b)
    }
    let high = |b: Option<&u8>| b.is_some_and(|b| *b >= 0x80);
    (high(before.as_bytes().last()) || high(after.as_bytes().first())) && look(before, after)
}

/// The `@counter-style` rule of this name.
fn custom<'a>(map: &'a StyleMap, name: &str) -> Option<&'a CounterStyle> {
    map.counter_styles().iter().rev().find(|c| &*c.name == name)
}

/// The numbers of a style by its name, which may be that of a rule. `depth`
/// ends circles.
fn by_name(value: i32, name: &str, map: &StyleMap, depth: u32) -> String {
    let next = match custom(map, name) {
        _ if depth > 8 => return value.to_string(),
        None => {
            let kind = ListStyleType::from_name(name);
            return ordinal_of(value, &kind, map, depth);
        }
        Some(c) => {
            let other = |n: &str, v| Some(by_name(v, n, map, depth + 1));
            match c.text(value, other) {
                Some(text) => return text,
                None => c.fallback.as_deref().unwrap_or("decimal"),
            }
        }
    };
    by_name(value, next, map, depth + 1)
}

/// What a marker in a style of the page begins and ends with.
fn affixes(map: &StyleMap, name: &str) -> (Rc<str>, Rc<str>) {
    let (mut before, mut after, mut name) = (None, None, name);
    for _ in 0..8 {
        let Some(c) = custom(map, name) else { break };
        before = before.or(c.prefix.clone());
        after = after.or(c.suffix.clone());
        let CounterSystem::Extends(n) = &c.system else {
            return (before.unwrap_or_default(), after.unwrap_or(". ".into()));
        };
        name = n;
    }
    let own = || crate::counters::suffix(name).into();
    (before.unwrap_or_default(), after.unwrap_or_else(own))
}

/// A counter value in a counter style, without its suffix.
pub fn ordinal(value: i32, kind: &ListStyleType, map: &StyleMap) -> String {
    ordinal_of(value, kind, map, 0)
}

fn ordinal_of(value: i32, kind: &ListStyleType, map: &StyleMap, depth: u32) -> String {
    fn alphabetic(value: i32, first: u32, count: u32) -> Option<String> {
        let mut n = u32::try_from(value).ok().filter(|n| *n > 0)?;
        let mut out = Vec::new();
        while n > 0 {
            n -= 1;
            out.push(char::from_u32(first + n % count)?);
            n /= count;
        }
        Some(out.iter().rev().collect())
    }
    fn roman(value: i32) -> Option<String> {
        const DIGITS: [(i32, &str); 13] = [
            (1000, "m"),
            (900, "cm"),
            (500, "d"),
            (400, "cd"),
            (100, "c"),
            (90, "xc"),
            (50, "l"),
            (40, "xl"),
            (10, "x"),
            (9, "ix"),
            (5, "v"),
            (4, "iv"),
            (1, "i"),
        ];
        let mut n = Some(value).filter(|v| (1..4000).contains(v))?;
        let mut out = String::new();
        for (v, s) in DIGITS {
            while n >= v {
                out.push_str(s);
                n -= v;
            }
        }
        Some(out)
    }
    let special = match kind {
        ListStyleType::None => Some(String::new()),
        ListStyleType::Disc => Some("\u{2022}".into()),
        ListStyleType::Circle => Some("\u{25E6}".into()),
        ListStyleType::Square => Some("\u{25AA}".into()),
        ListStyleType::DisclosureOpen => Some("\u{25BE}".into()),
        ListStyleType::DisclosureClosed => Some("\u{25B8}".into()),
        ListStyleType::String(s) => Some(s.to_string()),
        ListStyleType::DecimalLeadingZero => Some(match value {
            0..=9 => format!("0{value}"),
            -9..=-1 => format!("-0{}", -value),
            _ => value.to_string(),
        }),
        ListStyleType::LowerAlpha => alphabetic(value, 'a' as u32, 26),
        ListStyleType::UpperAlpha => alphabetic(value, 'A' as u32, 26),
        ListStyleType::LowerGreek => {
            // Skips the final sigma.
            alphabetic(value, 0x3B1, 24).map(|s| {
                s.chars()
                    .map(|c| match c {
                        '\u{3C2}'..='\u{3C8}' => char::from_u32(c as u32 + 1).unwrap_or(c),
                        c => c,
                    })
                    .collect()
            })
        }
        ListStyleType::LowerRoman => roman(value),
        ListStyleType::UpperRoman => roman(value).map(|s| s.to_uppercase()),
        ListStyleType::Named(n) if custom(map, n).is_some() => {
            return by_name(value, n, map, depth);
        }
        ListStyleType::Named(n) => crate::counters::number(value, n),
        ListStyleType::Decimal => None,
    };
    special.unwrap_or_else(|| value.to_string())
}

/// The shape in front of a list item, for a font with this ascent: how far
/// from the text its place begins (without a fixed part), its size, and how far
/// above the baseline its upper edge is.
pub fn bullet(ascent: f32) -> (f32, f32, f32) {
    let a = ascent.round().clamp(1.0, 1e4) as i32;
    let off = a * 2 / 3;
    (
        off as f32,
        ((off + 1) / 2) as f32,
        (a - 3 * (a - off) / 2) as f32,
    )
}

/// Makes such a shape from the background or border of an empty box.
fn inside_bullet(st: &mut ComputedStyle, variant: u8) {
    let em = st.text.font_size;
    // About what the ascent of most fonts is.
    let (_, mut d, mut up) = bullet(em * 0.905);
    let px = LengthPercentage::Px;
    let mut gap = em + 1.0;
    // The line of a circle is around it.
    let mut before = 0.0;
    if variant == CIRCLE {
        (d, up, gap, before) = (d + 2.0, up + 1.0, gap - 1.0, -1.0);
    }
    let [gap, before] = [gap, before].map(|v| LengthOrAuto::Length(px(v)));
    let l = Rc::make_mut(&mut st.layout);
    let v = Rc::make_mut(&mut st.visual);
    match st.text.direction {
        Direction::Rtl => (l.margin_left, l.margin_right) = (gap, before),
        Direction::Ltr => (l.margin_right, l.margin_left) = (gap, before),
    }
    (l.width, l.height) = (Size::Length(px(d)), Size::Length(px(d)));
    l.vertical_align = VerticalAlign::Length(px(up - d));
    let ink = lean_style::Color::Current;
    if variant == CIRCLE {
        (v.border_top_width, v.border_top_style) = (1.0, BorderStyle::Solid);
        (v.border_right_width, v.border_right_style) = (1.0, BorderStyle::Solid);
        (v.border_bottom_width, v.border_bottom_style) = (1.0, BorderStyle::Solid);
        (v.border_left_width, v.border_left_style) = (1.0, BorderStyle::Solid);
        l.box_sizing = lean_style::BoxSizing::BorderBox;
    } else {
        v.background_color = ink;
    }
    if variant != SQUARE {
        let half = lean_style::CornerRadius {
            x: LengthPercentage::Percent(0.5),
            y: LengthPercentage::Percent(0.5),
        };
        v.border_top_left_radius = half.clone();
        v.border_top_right_radius = half.clone();
        v.border_bottom_right_radius = half.clone();
        v.border_bottom_left_radius = half;
    }
}

/// Makes a triangle in the color of the text from the borders of an empty box.
fn triangle(st: &mut ComputedStyle, down: bool) {
    let em = st.text.font_size;
    let (long, half) = ((em * 0.56).round(), (em * 0.33).round());
    let rtl = st.text.direction == Direction::Rtl;
    let l = Rc::make_mut(&mut st.layout);
    let v = Rc::make_mut(&mut st.visual);
    let room = em * 1.0594 - if down { half * 2.0 } else { long };
    let room = LengthOrAuto::Length(LengthPercentage::Px(room));
    let clear = lean_style::Color::Rgba(Rgba::TRANSPARENT);
    match rtl {
        true => l.margin_left = room,
        false => l.margin_right = room,
    }
    // The line is not higher for it.
    let high = if down { long } else { half * 2.0 };
    let px = |v| LengthPercentage::Px(v);
    l.margin_top = LengthOrAuto::Length(px(1.0 - high));
    // On the baseline it would be below the text if that is higher than the
    // line.
    l.margin_bottom = LengthOrAuto::Length(px(-1.0));
    l.vertical_align = VerticalAlign::Length(px(1.0));
    let ink = lean_style::Color::Current;
    let sides = match (down, rtl) {
        (true, _) => [(long, ink), (half, clear), (0.0, clear), (half, clear)],
        (_, false) => [(half, clear), (0.0, clear), (half, clear), (long, ink)],
        (_, true) => [(half, clear), (long, ink), (half, clear), (0.0, clear)],
    };
    let [top, right, bottom, left] = sides;
    (v.border_top_width, v.border_top_color) = top;
    (v.border_right_width, v.border_right_color) = right;
    (v.border_bottom_width, v.border_bottom_color) = bottom;
    (v.border_left_width, v.border_left_color) = left;
    v.border_top_style = BorderStyle::Solid;
    v.border_right_style = BorderStyle::Solid;
    v.border_bottom_style = BorderStyle::Solid;
    v.border_left_style = BorderStyle::Solid;
}

/// The style for the box of an element that is nested very deep: it has its size, edges and
/// background, but it stays in the flow, and nothing in it asks for more than a walk through
/// the blocks around it.
fn plain(of: &ComputedStyle, display: Display) -> ComputedStyle {
    let mut st = of.anonymous_child(display);
    st.visual = of.visual.clone();
    let (from, to) = (&*of.layout, Rc::make_mut(&mut st.layout));
    let size = |s: &Size, other: Size| match s {
        Size::Length(LengthPercentage::Px(_)) => s.clone(),
        _ => other,
    };
    to.width = size(&from.width, Size::Auto);
    to.height = size(&from.height, Size::Auto);
    to.min_width = size(&from.min_width, Size::Auto);
    to.min_height = size(&from.min_height, Size::Auto);
    to.max_width = size(&from.max_width, Size::None);
    to.max_height = size(&from.max_height, Size::None);
    to.box_sizing = from.box_sizing;
    to.margin_top = from.margin_top.clone();
    to.margin_right = from.margin_right.clone();
    to.margin_bottom = from.margin_bottom.clone();
    to.margin_left = from.margin_left.clone();
    to.padding_top = from.padding_top.clone();
    to.padding_right = from.padding_right.clone();
    to.padding_bottom = from.padding_bottom.clone();
    to.padding_left = from.padding_left.clone();
    to.turn = from.turn;
    st
}

/// Whether a style is one of those.
pub fn is_plain(derived: &Derived, style: u32) -> bool {
    derived.contains_key(&(style, IS_PLAIN))
}

/// The style of an anonymous box, or of what is in a control.
pub fn derive(
    styles: &mut Vec<Rc<ComputedStyle>>,
    derived: &mut Derived,
    style: u32,
    variant: u8,
) -> u32 {
    if let Some(&i) = derived.get(&(style, variant)) {
        return i;
    }
    let parent = &styles[style as usize];
    let special = match variant {
        INNER_BOX => Some(inner_style(parent, false)),
        LEAD => Some(inner_style(parent, true)),
        PLAIN => Some(plain(parent, Display::Block)),
        PLAIN_INLINE => Some(plain(parent, Display::Inline)),
        MAPPED.. => Some(map_style(
            parent,
            Turn::from_bits((variant - MAPPED) / 8),
            MODES[usize::from(variant % 8).min(4)],
        )),
        _ => None,
    };
    if let Some(st) = special {
        let i = push_style(styles, Rc::new(st));
        derived.insert((style, variant), i);
        if matches!(variant, PLAIN | PLAIN_INLINE) {
            // Who looks for a style in the values finds none there.
            derived.insert((i, IS_PLAIN), u32::MAX);
        }
        return i;
    }
    let inside = Turn::inside(parent);
    let opacity = parent.rare.opacity.clamp(0.0, 1.0);
    let mut st = parent.anonymous_child(match variant {
        CLOSED | OPENED | DISC | CIRCLE | SQUARE => Display::InlineBlock,
        TABLE => Display::Table,
        ROW => Display::TableRow,
        CELL => Display::TableCell,
        INLINE => Display::Inline,
        _ => Display::Block,
    });
    // It is only text, so it can fade without a layer.
    if variant == HINT && opacity < 1.0 {
        let text = Rc::make_mut(&mut st.text);
        text.color.a = (f32::from(text.color.a) * opacity).round() as u8;
        if text.color.a == 0 {
            // Neither lines nor shadows, whatever their colours are.
            text.visibility = lean_style::Visibility::Hidden;
        }
    }
    if inside != Turn::None {
        Rc::make_mut(&mut st.layout).turn = inside as u8;
    }
    if matches!(variant, CLOSED | OPENED) {
        triangle(&mut st, variant == OPENED);
    }
    if matches!(variant, DISC | CIRCLE | SQUARE) {
        inside_bullet(&mut st, variant);
    }
    let i = push_style(styles, Rc::new(st));
    derived.insert((style, variant), i);
    i
}
