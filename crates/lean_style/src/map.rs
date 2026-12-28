//! The result of styling: a style per element.

use std::collections::HashSet;
use std::fmt;
use std::mem::{size_of, size_of_val};
use std::rc::Rc;

use lean_dom::{Document, NodeId};
use lean_sys::PageVec;

use crate::animate::Animations;
use crate::containers::Containers;
use crate::counter_style::CounterStyle;
use crate::dropped::{Counter, DroppedCss};
use crate::engine::{Answers, Basis, Engine};
use crate::properties::{ComputedStyle, IdSet};
use crate::scope::Roots;
use crate::stylesheet::FontFace;
use crate::values::List;
use crate::values::{Field, Rgba};
use crate::vars::NamesUsed;

pub(crate) const NONE: u32 = u32::MAX;

/// Computed styles for a document's elements.
#[derive(Default)]
pub struct StyleMap {
    /// Per node index: an index into `styles`, or `NONE`.
    pub(crate) index: PageVec<u32>,
    pub(crate) styles: Vec<Rc<ComputedStyle>>,
    /// By style index: whether a declaration inherited something that does
    /// not inherit by itself.
    pub(crate) explicit: Bits,
    /// The properties this was ever about.
    pub(crate) explicit_ids: IdSet,
    /// By style index: whether a length refers to the viewport.
    pub(crate) sized: Bits,
    pub(crate) names: NamesUsed,
    /// Whether a style may refer to the place among the siblings.
    pub(crate) has_siblings: bool,
    /// Sorted by node index.
    pub(crate) pseudo: PageVec<PseudoStyles>,
    /// See [`top_layer`](StyleMap::top_layer).
    pub(crate) top: Box<[NodeId]>,
    /// See [`StyleContext::scrollbar_room`](crate::StyleContext).
    pub(crate) scrollbar_room: f32,
    pub(crate) font_faces: Rc<Vec<FontFace>>,
    pub(crate) counter_styles: List<CounterStyle>,
    pub(crate) elements: usize,
    pub(crate) root: Option<NodeId>,
    /// What the styles were computed from.
    pub(crate) basis: Basis,
    /// The link colour from `<body link>`.
    pub(crate) link: Option<Rgba>,
    /// Rules and caches for restyling; made by the first restyle.
    pub(crate) engine: Option<Box<Engine>>,
    /// Hidden elements styled on request, by node index.
    pub(crate) revealed: Vec<u32>,
    /// Nodes that lost their style, or that of a pseudo-element, since the
    /// last restyle, whose animations end with it. By index.
    pub(crate) lost: Vec<u32>,
    pub(crate) dropped: Counter,
    /// The shadow roots and their scopes, if the flat tree was styled.
    pub(crate) roots: Option<Roots>,
    /// The custom elements that are not defined, if a rule asks.
    pub(crate) undefined: Option<Box<HashSet<NodeId>>>,
    /// In the engine while styles are computed.
    pub(crate) containers: Containers,
    /// `None` until something moves. In the engine while styles are computed.
    pub(crate) animations: Option<Box<Animations>>,
    /// The styles of pseudo-elements that scripts asked for.
    pub(crate) answers: Answers,
}

impl fmt::Debug for StyleMap {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("StyleMap")
            .field("elements", &self.elements)
            .field("styles", &self.styles)
            .field("font_faces", &self.font_faces)
            .finish()
    }
}

/// How many pseudo-elements have a style.
pub(crate) const PSEUDOS: usize = 11;
const PARTS: u32 = 1 << 30;
const BARS: u32 = 1 << 31;

/// Both bits are set in the node of an entry for `::backdrop`, `::first-letter` and
/// `::first-line`, which so few elements have that the others do not keep room
/// for them.
const SELDOM: u32 = BARS | PARTS;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct PseudoStyles {
    /// The index of the node, tagged with the kind of entry in its top two bits.
    node: u32,
    /// `::before`, `::after` and `::marker`, or `::backdrop`,
    /// `::first-letter` and `::first-line`, scrollbar and two control parts,
    /// or the scrollbar thumb and track.
    pub styles: [u32; 3],
}

impl PseudoStyles {
    /// The sparse entries for the pseudo-elements of a node.
    pub fn of(id: NodeId, all: [u32; PSEUDOS]) -> [Self; 4] {
        let node = id.index() as u32;
        let [before, after, marker, backdrop, letter, line, bar, track, thumb, front, back] = all;
        [
            PseudoStyles {
                node,
                styles: [before, after, marker],
            },
            PseudoStyles {
                node: node | SELDOM,
                styles: [backdrop, letter, line],
            },
            PseudoStyles {
                node: node | PARTS,
                styles: [bar, track, thumb],
            },
            PseudoStyles {
                node: node | BARS,
                styles: [front, back, NONE],
            },
        ]
    }

    /// Whether there is nothing in it.
    pub fn is_empty(&self) -> bool {
        self.styles == [NONE; 3]
    }

    /// The index of the node.
    pub fn index(&self) -> usize {
        (self.node & !SELDOM) as usize
    }

    /// What entries are sorted by.
    pub fn key(&self) -> u32 {
        self.node
    }
}

/// A growing set of small numbers.
#[derive(Clone, Default)]
pub(crate) struct Bits(PageVec<u64>);

impl Bits {
    #[inline]
    pub fn get(&self, i: usize) -> bool {
        self.0.get(i / 64).is_some_and(|w| w >> (i % 64) & 1 != 0)
    }
    /// Adds a number; returns whether it is new.
    #[inline]
    pub fn set(&mut self, i: usize) -> bool {
        if i / 64 >= self.0.len() {
            self.0.resize(i / 64 + 1, 0);
        }
        let word = &mut self.0[i / 64];
        let new = *word >> (i % 64) & 1 == 0;
        *word |= 1 << (i % 64);
        new
    }
    pub fn with_capacity(n: usize) -> Self {
        let mut words = PageVec::new();
        words.resize(n.div_ceil(64), 0);
        Bits(words)
    }
    pub fn bytes(&self) -> usize {
        self.0.bytes()
    }
}

/// Bytes held by a [`StyleMap`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct StyleMemory {
    /// Elements with a style.
    pub elements: usize,
    /// Different styles among them (including pseudo-elements).
    pub distinct_styles: usize,
    /// Different groups those styles are made of.
    pub distinct_groups: usize,
    /// The per-node table.
    pub index_bytes: usize,
    /// Style records and their table.
    pub style_bytes: usize,
    /// Groups and what they point to.
    pub group_bytes: usize,
    /// Custom properties.
    pub custom_bytes: usize,
    /// The pseudo-element table and the font faces.
    pub other_bytes: usize,
    /// Rule index and caches kept for [`StyleMap::restyle`]; an estimate. 0
    /// before the first restyle and after [`StyleMap::release_caches`].
    pub cache_bytes: usize,
}

impl StyleMemory {
    /// Sum of all bytes.
    pub fn total(&self) -> usize {
        self.index_bytes
            + self.style_bytes
            + self.group_bytes
            + self.custom_bytes
            + self.other_bytes
            + self.cache_bytes
    }
}

impl StyleMap {
    fn at(&self, index: u32) -> Option<&Rc<ComputedStyle>> {
        self.styles.get(index as usize)
    }

    /// The style of an element. `None` for other nodes, and for elements that
    /// were not in the document tree or were skipped as hidden (see
    /// [`StyleContext::skip_hidden`](crate::StyleContext::skip_hidden)).
    pub fn get(&self, id: NodeId) -> Option<&Rc<ComputedStyle>> {
        self.at(self.style_index(id)?)
    }

    /// The position of the element's style in [`styles`](Self::styles). Equal
    /// indices mean equal styles. Valid until the map is changed.
    pub fn style_index(&self, id: NodeId) -> Option<u32> {
        self.index.get(id.index()).copied().filter(|&i| i != NONE)
    }

    fn entry(&self, key: u32) -> Option<&PseudoStyles> {
        let i = self.pseudo.binary_search_by_key(&key, |p| p.node).ok()?;
        self.pseudo.get(i)
    }

    fn pseudo(&self, id: NodeId) -> Option<&PseudoStyles> {
        self.entry(id.index() as u32)
    }

    /// Whether any element has a `::backdrop`, a `::first-letter` or a
    /// `::first-line`; they come last.
    pub(crate) fn has_seldom(&self) -> bool {
        self.pseudo
            .last()
            .is_some_and(|p| p.node & SELDOM == SELDOM)
    }

    /// Whether any element has a style for `::first-letter`.
    pub fn has_first_letters(&self) -> bool {
        self.has_some(1)
    }

    /// Whether any element has a style for `::first-line`.
    pub fn has_first_lines(&self) -> bool {
        self.has_some(2)
    }

    fn has_some(&self, seldom: usize) -> bool {
        let all = self.pseudo.iter().rev();
        let mut all = all.take_while(|p| p.node & SELDOM == SELDOM);
        all.any(|p| p.styles[seldom] != NONE)
    }

    /// The styles of the pseudo-elements of an element.
    pub(crate) fn pseudos(&self, id: NodeId) -> [u32; PSEUDOS] {
        let [before, after, marker] = self.pseudo(id).map_or([NONE; 3], |p| p.styles);
        let seldom = match self.has_seldom() {
            true => self.entry(id.index() as u32 | SELDOM),
            false => None,
        };
        let [backdrop, letter, line] = seldom.map_or([NONE; 3], |p| p.styles);
        let [bar, track, thumb] = self
            .entry(id.index() as u32 | PARTS)
            .map_or([NONE; 3], |p| p.styles);
        let [front, back, _] = self
            .entry(id.index() as u32 | BARS)
            .map_or([NONE; 3], |p| p.styles);
        [
            before, after, marker, backdrop, letter, line, bar, track, thumb, front, back,
        ]
    }

    /// The WebKit scrollbar pseudo-element of a box.
    pub fn scrollbar(&self, id: NodeId) -> Option<&Rc<ComputedStyle>> {
        self.at(self.entry(id.index() as u32 | PARTS)?.styles[0])
    }

    /// WebKit scrollbar thumb and track, independent of form control parts.
    pub fn scrollbar_parts(&self, id: NodeId) -> [Option<&Rc<ComputedStyle>>; 2] {
        let Some(p) = self.entry(id.index() as u32 | BARS) else {
            return [None; 2];
        };
        [self.at(p.styles[0]), self.at(p.styles[1])]
    }

    /// Track and thumb, progress bar and value, or file button and nothing.
    pub fn control_parts(&self, id: NodeId) -> [Option<&Rc<ComputedStyle>>; 2] {
        let Some(p) = self.entry(id.index() as u32 | PARTS) else {
            return [None; 2];
        };
        [self.at(p.styles[1]), self.at(p.styles[2])]
    }

    /// The style of `::before`, if it generates content.
    pub fn before(&self, id: NodeId) -> Option<&Rc<ComputedStyle>> {
        self.at(self.pseudo(id)?.styles[0])
    }

    /// The style of `::after`, if it generates content.
    pub fn after(&self, id: NodeId) -> Option<&Rc<ComputedStyle>> {
        self.at(self.pseudo(id)?.styles[1])
    }

    /// The style of `::marker` of a list item, if a rule applies to it.
    /// Otherwise markers inherit from the element.
    pub fn marker(&self, id: NodeId) -> Option<&Rc<ComputedStyle>> {
        self.at(self.pseudo(id)?.styles[2])
    }

    /// The style of the `::placeholder` of an `<input>` or a `<textarea>`,
    /// whether it is shown or not.
    pub fn placeholder(&self, doc: &Document, id: NodeId) -> Option<&Rc<ComputedStyle>> {
        // Where others have that of `::marker`.
        self.marker(id).filter(|_| crate::selector::is_text_control(doc, id))
    }

    /// The style of the `::backdrop` of an element in the top layer.
    pub fn backdrop(&self, id: NodeId) -> Option<&Rc<ComputedStyle>> {
        match self.has_seldom() {
            true => self.at(self.pseudos(id)[3]),
            false => None,
        }
    }

    /// The style of `::first-letter`, if a rule applies to it. It inherits
    /// from the element, which need not be a block container. Its `display`
    /// is `inline`, or `block` with a `float`.
    pub fn first_letter(&self, id: NodeId) -> Option<&Rc<ComputedStyle>> {
        match self.has_seldom() {
            true => self.at(self.pseudos(id)[4]),
            false => None,
        }
    }

    /// The style of `::first-line`, if a rule applies to it. It inherits from
    /// the element, which need not be a block container.
    pub fn first_line(&self, id: NodeId) -> Option<&Rc<ComputedStyle>> {
        match self.has_seldom() {
            true => self.at(self.pseudos(id)[5]),
            false => None,
        }
    }

    /// The elements of the top layer when the styles were computed, the
    /// topmost last; see
    /// [`ElementStates::set_top_layer`](crate::ElementStates::set_top_layer).
    pub fn top_layer(&self) -> &[NodeId] {
        &self.top
    }

    /// Every distinct style. After a [`restyle`](Self::restyle) this may
    /// include some that no element uses any more.
    pub fn styles(&self) -> &[Rc<ComputedStyle>] {
        &self.styles
    }

    /// The `@font-face` rules in effect.
    pub fn font_faces(&self) -> &[FontFace] {
        &self.font_faces
    }

    /// The active rules, shared with layout until a sheet or condition changes.
    pub fn font_face_snapshot(&self) -> Rc<Vec<FontFace>> {
        self.font_faces.clone()
    }

    /// The `@counter-style` rules in effect; the last one with a name counts.
    /// Those of shadow trees come last. After a change, update the layout even
    /// if no style is different.
    pub fn counter_styles(&self) -> &List<CounterStyle> {
        &self.counter_styles
    }

    /// Whether shadow trees were styled as well: then styles are inherited
    /// along the flat tree, and only elements in that have one.
    pub fn is_flat(&self) -> bool {
        self.roots.is_some()
    }

    /// How much room scrollbars take, from
    /// [`StyleContext::scrollbar_room`](crate::StyleContext). After a change,
    /// update the layout even if no style is different.
    pub fn scrollbar_room(&self) -> f32 {
        self.scrollbar_room
    }

    /// Number of elements with a style.
    pub fn element_count(&self) -> usize {
        self.elements
    }

    /// The CSS of the document's sheets that was dropped because it is
    /// invalid or not supported; `style` attributes are not looked at. For
    /// finding out why a page looks different.
    pub fn dropped_css(&self) -> DroppedCss {
        self.dropped.list()
    }

    /// Drops what is kept for restyling. The next restyle builds it again,
    /// which takes time in proportion to the number of rules.
    pub fn release_caches(&mut self) {
        self.engine = None;
    }

    /// Measures the memory held. Shared groups count once.
    pub fn memory_usage(&self) -> StyleMemory {
        fn group<T: Field>(seen: &mut HashSet<usize>, rc: &Rc<T>) -> usize {
            if seen.insert(Rc::as_ptr(rc) as usize) {
                16 + size_of::<T>() + rc.heap()
            } else {
                0
            }
        }
        let mut seen = HashSet::new();
        let mut m = StyleMemory {
            elements: self.elements,
            distinct_styles: self.styles.len(),
            index_bytes: self.index.bytes(),
            style_bytes: self.styles.capacity() * 8
                + self.styles.len() * (16 + size_of::<ComputedStyle>())
                + self.explicit.bytes()
                + self.sized.bytes()
                + self.names.bytes(),
            other_bytes: self.pseudo.bytes()
                + size_of_val(&*self.top)
                + self.font_faces.capacity() * size_of::<FontFace>()
                + self.counter_styles.len() * size_of::<CounterStyle>()
                + self.revealed.capacity() * 4
                + self.basis.bytes()
                + self.containers.bytes()
                + self.animations.as_ref().map_or(0, |a| a.bytes())
                + self.dropped.bytes()
                + self.roots.as_ref().map_or(0, |r| 40 + r.capacity() * 12)
                + self.undefined.as_ref().map_or(0, |u| 48 + u.capacity() * 5),
            cache_bytes: self.engine.as_ref().map_or(0, |e| e.bytes()),
            ..Default::default()
        };
        let mut shared = 0;
        for s in &self.styles {
            // Many texts have the same one.
            if let Some(fine) = &s.text.fine {
                if !seen.insert(Rc::as_ptr(fine) as usize)
                    && !seen.contains(&(Rc::as_ptr(&s.text) as usize))
                {
                    shared += fine.heap();
                }
            }
            m.group_bytes += group(&mut seen, &s.text)
                + group(&mut seen, &s.layout)
                + group(&mut seen, &s.visual)
                + group(&mut seen, &s.rare);
        }
        m.group_bytes -= shared;
        m.distinct_groups = seen.len();
        for s in &self.styles {
            let mut set = s.custom.as_ref();
            while let Some(c) = set {
                m.custom_bytes += group(&mut seen, c);
                set = c.parent();
            }
        }
        m
    }
}
