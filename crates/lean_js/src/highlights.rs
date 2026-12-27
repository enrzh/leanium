//! `CSS.highlights`: ranges of the page that are painted as `::highlight()` says.
//!
//! The prelude has the objects, and says what is registered once after it was changed
//! (`prelude_highlights.js`). Where the ranges are is looked up when a frame is made, as they go
//! along with the document. Pages without highlights pay for none of this.

use lean_dom::{Boundary, Document, NodeId, StaticRange};

use crate::bindings::{add_native, node_arg, Args, Natives, Ret, Scope};
use crate::ffi;
use crate::runtime::JsRuntime;
use crate::strings::to_text;

/// Ranges of all highlights of a document.
const MAX_RANGES: usize = 200_000;

enum Place {
    /// A range that goes along with the document, by its number.
    Live(u32),
    Fixed(StaticRange),
}

struct Group {
    name: String,
    places: Vec<Place>,
}

/// What a document has registered, the one that is painted first at the front.
#[derive(Default)]
pub(crate) struct Highlights(Vec<Group>);

impl Highlights {
    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    fn count(&self) -> usize {
        self.0.iter().map(|g| g.places.len()).sum()
    }
}

/// One highlight of [`JsRuntime::highlights`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Highlight {
    /// In `::highlight()`.
    pub name: String,
    /// From one place to another, which can come before it: then there is no text in between. A
    /// place is a text node and bytes of its text.
    pub parts: Vec<[(NodeId, usize); 2]>,
}

impl JsRuntime {
    /// What `CSS.highlights` marks in the document as it is now, the lowest first. To be asked
    /// for with each frame after [`JsHost::highlights`](crate::JsHost::highlights) has said that
    /// there is something.
    pub fn highlights(&mut self) -> Vec<Highlight> {
        let shared = self.shared();
        let all = shared.highlights.borrow();
        if all.is_empty() {
            return Vec::new();
        }
        let state = shared.state.borrow();
        let mut finder = Finder { doc: &state.doc, last: None };
        let places = |finder: &mut Finder, group: &Group| {
            let at = |place: &Place| match place {
                Place::Live(id) => state.ranges.get(*id),
                Place::Fixed(at) => Some(*at),
            };
            group.places.iter().filter_map(at).filter_map(|at| finder.part(&at)).collect()
        };
        all.0.iter().map(|g| Highlight { name: g.name.clone(), parts: places(&mut finder, g) }).collect()
    }
}

struct Finder<'d> {
    doc: &'d Document,
    /// The last place that was looked for: the node, and how many UTF-16 units and bytes from its
    /// start. Most ranges come one after the other.
    last: Option<(NodeId, usize, usize)>,
}

impl Finder<'_> {
    fn part(&mut self, at: &StaticRange) -> Option<[(NodeId, usize); 2]> {
        if at.start == at.end || !self.doc.is_connected(at.start.node) || !self.doc.is_connected(at.end.node) {
            return None;
        }
        let start = self.place(at.start, false)?;
        Some([start, self.place(at.end, true)?])
    }

    /// The text at a point: what follows it, or with `back` what is before.
    fn place(&mut self, at: Boundary, back: bool) -> Option<(NodeId, usize)> {
        let doc = self.doc;
        if doc.is_text(at.node) {
            return Some((at.node, self.bytes(at.node, at.offset)?));
        }
        let mut near = if back {
            // The last node in what is before it, or the node itself.
            match at.offset.checked_sub(1).and_then(|i| doc.children(at.node).nth(i)) {
                Some(child) => deepest(doc, child),
                None => at.node,
            }
        } else {
            match doc.children(at.node).nth(at.offset) {
                Some(child) => child,
                None => after(doc, at.node)?,
            }
        };
        while !doc.is_text(near) {
            near = if back { before(doc, near)? } else { doc.first_child(near).or_else(|| after(doc, near))? };
        }
        Some((near, if back { doc.text(near)?.len() } else { 0 }))
    }

    /// Bytes for so many UTF-16 units.
    fn bytes(&mut self, node: NodeId, units: usize) -> Option<usize> {
        let text = self.doc.text(node)?;
        let (mut seen, mut bytes) = match self.last {
            Some((last, seen, bytes)) if last == node && seen <= units => (seen, bytes),
            _ => (0, 0),
        };
        for c in text.get(bytes..)?.chars() {
            if seen >= units {
                break;
            }
            seen += c.len_utf16();
            bytes += c.len_utf8();
        }
        self.last = Some((node, seen, bytes));
        Some(bytes)
    }
}

/// The next node after all that is in this one.
fn after(doc: &Document, node: NodeId) -> Option<NodeId> {
    std::iter::successors(Some(node), |n| doc.parent(*n)).find_map(|n| doc.next_sibling(n))
}

fn deepest(doc: &Document, node: NodeId) -> NodeId {
    std::iter::successors(Some(node), |n| doc.last_child(*n)).last().unwrap_or(node)
}

fn before(doc: &Document, node: NodeId) -> Option<NodeId> {
    doc.prev_sibling(node).map(|n| deepest(doc, n)).or_else(|| doc.parent(node))
}

/// `highlight(isFirst, name, ranges, points)`: one that is registered, after those that are
/// already there, or the first of a new list; without a name the list is empty. `ranges` are
/// numbers of live ranges, `points` the four parts of each other one.
fn highlight(scope: Scope, args: Args, _rv: Ret) {
    let shared = ffi::shared(scope);
    if args.get(0).is_true() {
        shared.highlights.borrow_mut().0.clear();
    }
    if args.get(1).is_string() {
        let Some(name) = to_text(scope, args.get(1)) else { return };
        let mut room = MAX_RANGES.saturating_sub(shared.highlights.borrow().count());
        let mut places: Vec<Place> = crate::idb::numbers(scope, args.get(2)).into_iter().take(room).map(Place::Live).collect();
        room -= places.len();
        if let Ok(points) = v8::Local::<v8::Array>::try_from(args.get(3)) {
            for i in 0..(points.length() / 4).min(room as u32) {
                let mut end = |at: u32| {
                    let node = points.get_index(scope, at)?;
                    let offset = points.get_index(scope, at + 1)?.uint32_value(scope)?;
                    Some(Boundary::new(node_arg(scope, node)?, offset as usize))
                };
                if let Some((start, end)) = end(i * 4).zip(end(i * 4 + 2)) {
                    places.push(Place::Fixed(StaticRange { start, end }));
                }
            }
        }
        shared.highlights.borrow_mut().0.push(Group { name, places });
    }
    let any = !shared.highlights.borrow().is_empty();
    shared.host.borrow_mut().highlights(any);
}

pub(crate) fn natives_into(s: &v8::PinScope<'_, '_, ()>, natives: Natives) {
    add_native(s, natives, "highlight", highlight);
}
