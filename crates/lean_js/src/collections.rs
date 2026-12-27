//! `NodeList` and `HTMLCollection`.
//!
//! A collection object only carries a key in its internal fields: the root
//! node, what is collected and an argument. The matching node ids live in a
//! small cache on the Rust side, validated by the tree version, so indexed
//! loops cost O(1) per access. Static lists (`querySelectorAll`) own their ids
//! and create wrappers only for the entries script looks at.

use std::cell::Cell;
use std::collections::{HashMap, HashSet};
use std::rc::Rc;

use crate::fastmap::FastMap;

use lean_dom::{atoms, Atom, Document, Namespace, NodeId};

use crate::ffi::{self, Slot};
use crate::limits::NAME_COST;
use crate::names::{Name, Seen};
use crate::node::TreeIndex;
use crate::selector;
use crate::state::State;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u32)]
pub(crate) enum Kind {
    /// All child nodes.
    ChildNodes,
    /// Element children.
    Children,
    /// Descendants by qualified name; the argument comes from [`arg`].
    Tag,
    /// Descendants by class; the argument comes from [`arg`].
    Class,
    /// A static list; the argument is its number.
    Static,
    /// Descendants by namespace and local name; the argument comes from
    /// [`ns_arg`].
    TagNs,
    /// Descendants that a type selector fits; as [`Kind::Tag`], but without
    /// prefixes. No object has this kind.
    Type,
    /// What a property of the document collects; the argument is a [`SETS`]
    /// index.
    Set,
    /// HTML descendants with this `name`.
    Name,
    /// All elements of a document, including foreign elements.
    All,
    /// Live HTMLCollection returned for multiple matches on document.all.
    AllNamed,
}

/// HTML elements by their names and an attribute that they need.
type Set = (&'static [Atom], Option<Atom>);
/// `images`, `forms`, `links`, `scripts`, `embeds`, `anchors` and `applets`,
/// by the numbers in `prelude_dom.js`.
const SETS: [Set; 7] = [
    (&[atoms::IMG], None),
    (&[atoms::FORM], None),
    (&[atoms::A, atoms::AREA], Some(atoms::HREF)),
    (&[atoms::SCRIPT], None),
    (&[atoms::EMBED], None),
    (&[atoms::A], Some(atoms::NAME)),
    (&[], None),
];

impl Kind {
    fn from_u32(v: u32) -> Kind {
        match v {
            0 => Kind::ChildNodes,
            1 => Kind::Children,
            2 => Kind::Tag,
            3 => Kind::Class,
            5 => Kind::TagNs,
            6 => Kind::Type,
            7 => Kind::Set,
            8 => Kind::Name,
            9 => Kind::All,
            10 => Kind::AllNamed,
            _ => Kind::Static,
        }
    }
}

/// What a collection object stands for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Key {
    pub root: NodeId,
    pub kind: Kind,
    pub arg: u32,
}

/// Internal fields: root, kind, argument, and the root's wrapper (which keeps
/// the root alive).
pub(crate) const FIELDS: usize = 4;

impl Key {
    pub fn store(self, scope: &v8::PinScope, object: v8::Local<v8::Object>) {
        ffi::set_field(scope, object, 0, self.root.index() as u32);
        ffi::set_field(scope, object, 1, self.kind as u32);
        ffi::set_field(scope, object, 2, self.arg);
    }

    /// Reads the key of an object made from a collection template.
    #[inline]
    pub fn load(object: v8::Local<v8::Object>) -> Option<Key> {
        Key::from_fields(|i| ffi::field(object, i))
    }

    #[inline(always)]
    pub fn from_fields(field: impl Fn(i32) -> u32) -> Option<Key> {
        Some(Key {
            root: NodeId::from_index(field(0) as usize)?,
            kind: Kind::from_u32(field(1)),
            arg: field(2),
        })
    }
}

/// The ids of a list. Taking the first ones out costs nothing, which loops of
/// the kind `while (list.length) list[0].remove()` count on.
#[derive(Default)]
struct Ids {
    all: Vec<NodeId>,
    skip: usize,
}

impl std::ops::Deref for Ids {
    type Target = [NodeId];
    #[inline]
    fn deref(&self) -> &[NodeId] {
        &self.all[self.skip..]
    }
}

impl Ids {
    fn new(all: Vec<NodeId>) -> Ids {
        Ids { all, skip: 0 }
    }

    /// Where a node is, looking at the ends first.
    fn place(&self, node: NodeId) -> Option<usize> {
        match self.last() {
            Some(&last) if last == node => Some(self.len() - 1),
            _ => position(self, node),
        }
    }

    fn remove(&mut self, at: usize, count: usize) {
        if at == 0 {
            self.skip += count;
        } else {
            let at = self.skip + at;
            self.all.drain(at..at + count);
        }
    }

    fn insert(&mut self, at: usize, new: &[NodeId]) {
        if at == self.len() {
            self.all.extend_from_slice(new);
        } else if self.skip >= new.len() && at == 0 {
            self.skip -= new.len();
            self.all[self.skip..self.skip + new.len()].copy_from_slice(new);
        } else {
            let at = self.skip + at;
            self.all.splice(at..at, new.iter().copied());
        }
    }
}

/// What a collection by name is about.
enum Wanted {
    /// The name as written, and lowercased for HTML elements; whether a prefix
    /// counts.
    Tag(Name, Name, bool),
    /// A namespace and a local name, `None` for any.
    TagNs(Option<Space>, Option<Name>),
    Set(&'static Set),
    Name(Rc<str>),
    AllNamed(Rc<str>),
    Everything,
    Classes(Box<[Name]>),
    Nothing,
}

/// A namespace that elements are looked for in.
enum Space {
    Known(Namespace),
    Other(Box<str>),
}

/// Stands between the namespace and the name in an argument. Neither has it.
const BETWEEN: char = '\0';

/// Whether this is the qualified name of an element with a prefix.
fn is_qualified(doc: &Document, n: NodeId, prefix: &str, name: &str) -> bool {
    let local = doc.tag_name(n).unwrap_or_default();
    name.split_once(':') == Some((prefix, local))
}

/// HTML's "all-named elements". Every element also participates by id.
pub(crate) fn admits_name(doc: &Document, n: NodeId, kind: Kind) -> bool {
    doc.is_html_element(n)
        && (kind != Kind::All
            || matches!(
                doc.tag_name(n),
                Some(
                    "a" | "button"
                        | "embed"
                        | "form"
                        | "frame"
                        | "frameset"
                        | "iframe"
                        | "img"
                        | "input"
                        | "map"
                        | "meta"
                        | "object"
                        | "select"
                        | "textarea"
                )
            ))
}

pub(crate) fn matches_name(doc: &Document, n: NodeId, kind: Kind, name: &str) -> bool {
    doc.attr(n, atoms::ID) == Some(name)
        || doc.attr(n, atoms::NAME) == Some(name) && admits_name(doc, n, kind)
}

impl Wanted {
    /// Its names are still to be looked up.
    fn of(args: &[Rc<str>], key: Key) -> Wanted {
        if key.kind == Kind::All {
            return Wanted::Everything;
        }
        if key.kind == Kind::Set {
            let set = SETS.get(key.arg as usize);
            return Wanted::Set(set.unwrap_or(&SETS[SETS.len() - 1]));
        }
        let Some(text) = args.get(key.arg as usize) else {
            return Wanted::Nothing;
        };
        match key.kind {
            Kind::Tag if &**text == "*" => Wanted::Everything,
            Kind::Tag | Kind::Type => {
                let lower = Name::new(&text.to_ascii_lowercase());
                Wanted::Tag(Name::new(text), lower, key.kind == Kind::Tag)
            }
            Kind::Name => Wanted::Name(text.clone()),
            Kind::AllNamed => Wanted::AllNamed(text.clone()),
            Kind::TagNs => {
                let (space, name) = text.split_once(BETWEEN).unwrap_or_default();
                let space = (space != "*").then(|| match Namespace::from_url(space) {
                    Some(known) if known != Namespace::None => Space::Known(known),
                    _ => Space::Other(space.into()),
                });
                Wanted::TagNs(space, (name != "*").then(|| Name::new(name)))
            }
            Kind::Class => {
                let all: Box<[Name]> = text.split_ascii_whitespace().map(Name::new).collect();
                if all.is_empty() {
                    Wanted::Nothing
                } else {
                    Wanted::Classes(all)
                }
            }
            _ => Wanted::Nothing,
        }
    }

    fn each_name(&self, f: &mut dyn FnMut(&Name)) {
        match self {
            Wanted::Tag(exact, lower, _) => {
                f(exact);
                f(lower);
            }
            Wanted::TagNs(_, Some(name)) => f(name),
            Wanted::Classes(all) => all.iter().for_each(f),
            _ => {}
        }
    }

    /// Whether an element is one of these. The names have to be looked up, see
    /// [`Snapshot::look_up`].
    #[inline]
    fn fits(&self, doc: &Document, n: NodeId) -> bool {
        match self {
            Wanted::Tag(exact, lower, qualified) => doc.tag(n).is_some_and(|t| {
                let name = if doc.is_html_element(n) { lower } else { exact };
                match doc.prefix(n).filter(|_| *qualified) {
                    Some(prefix) => is_qualified(doc, n, prefix, name.text()),
                    None => name.is(Some(t)),
                }
            }),
            Wanted::TagNs(space, name) => {
                doc.is_element(n)
                    && name.as_ref().is_none_or(|name| name.is(doc.tag(n)))
                    && match space {
                        None => true,
                        Some(Space::Known(known)) => doc.namespace(n) == Some(*known),
                        Some(Space::Other(uri)) => {
                            doc.namespace(n) == Some(Namespace::None)
                                && doc.namespace_uri(n).unwrap_or_default() == &**uri
                        }
                    }
            }
            Wanted::AllNamed(name) => doc.is_element(n) && matches_name(doc, n, Kind::All, name),
            Wanted::Name(name) => {
                doc.is_html_element(n) && doc.attr(n, atoms::NAME) == Some(&**name)
            }
            Wanted::Set((names, attribute)) => {
                doc.tag(n).is_some_and(|t| names.contains(&t))
                    && doc.is_html_element(n)
                    && attribute.is_none_or(|a| doc.attr(n, a).is_some())
            }
            Wanted::Everything => doc.is_element(n),
            Wanted::Classes(all) => {
                doc.is_element(n) && all.iter().all(|c| selector::has_class(doc, n, c))
            }
            Wanted::Nothing => false,
        }
    }
}

struct Snapshot {
    key: Key,
    tree_version: u64,
    class_version: u64,
    name_version: u64,
    nodes: Ids,
    wanted: Wanted,
    seen: Seen,
    /// Nodes that were looked at to make it.
    cost: usize,
    /// Nodes that were looked at since script last read it, to keep it right.
    /// More than `cost` is not worth it.
    work: Cell<usize>,
}

impl Snapshot {
    fn new(
        doc: &Document,
        args: &[Rc<str>],
        key: Key,
        index: &TreeIndex,
        name_version: u64,
    ) -> Snapshot {
        let seen = Seen::default();
        let mut wanted = Wanted::Nothing;
        let mut cost = 0;
        let nodes = match key.kind {
            Kind::ChildNodes => doc.children(key.root).collect(),
            Kind::Children => {
                let children = doc.children(key.root);
                children.filter(|&n| doc.is_element(n)).collect()
            }
            Kind::Tag
            | Kind::Class
            | Kind::TagNs
            | Kind::Type
            | Kind::Set
            | Kind::Name
            | Kind::All
            | Kind::AllNamed => {
                wanted = Wanted::of(args, key);
                seen.look_up(doc, |f| wanted.each_name(f));
                let all = doc.descendants(key.root).inspect(|_| cost += 1);
                all.filter(|&n| wanted.fits(doc, n)).collect()
            }
            Kind::Static => Vec::new(),
        };
        Snapshot {
            key,
            tree_version: index.tree_version,
            class_version: index.class_version,
            name_version,
            nodes: Ids::new(nodes),
            wanted,
            seen,
            cost: cost.max(64),
            work: Cell::new(0),
        }
    }

    /// Finds the atoms of the names, if they may be others by now: the change
    /// to follow can have brought them. What is in the list stays right.
    #[inline]
    fn look_up(&self, doc: &Document) {
        if !self.seen.is_current(doc) {
            self.seen.look_up(doc, |f| self.wanted.each_name(f));
        }
    }

    /// The attribute that elements are in this collection for.
    fn decided_by(&self) -> Option<Atom> {
        match self.key.kind {
            Kind::Class => Some(atoms::CLASS),
            Kind::Name => Some(atoms::NAME),
            Kind::Set => SETS.get(self.key.arg as usize)?.1,
            _ => None,
        }
    }

    #[inline]
    fn is_fresh(&self, key: Key, index: &TreeIndex, name_version: u64) -> bool {
        self.key == key
            && self.tree_version == index.tree_version
            && (key.kind != Kind::AllNamed || self.name_version == name_version)
            && (key.kind != Kind::Class || self.class_version == index.class_version)
    }

    /// Notes work; false if there was too much.
    #[inline]
    fn may_work(&self, steps: usize) -> bool {
        self.work.set(self.work.get() + steps);
        self.work.get() <= self.cost
    }

    /// For collections by name: applies the move of one node, if that
    /// is cheaper than to look at everything again.
    fn follow_named(
        &mut self,
        doc: &Document,
        child: NodeId,
        from: Option<NodeId>,
        to: Option<NodeId>,
    ) -> bool {
        self.look_up(doc);
        let mut found = Vec::new();
        for n in std::iter::once(child).chain(doc.descendants(child)) {
            if !self.may_work(1) {
                return false;
            }
            if self.wanted.fits(doc, n) {
                found.push(n);
            }
        }
        let Some(&first) = found.first() else {
            return true;
        };
        let inside = |n: Option<NodeId>| n.is_some_and(|n| selector::contains(doc, self.key.root, n));
        let (was, is) = (inside(from), inside(to));
        if was {
            let Some(at) = self.nodes.place(first) else {
                return false;
            };
            if self.nodes.get(at..at + found.len()) != Some(&found[..]) {
                return false;
            }
            self.nodes.remove(at, found.len());
        }
        if is {
            let Some(at) = self.gap(doc, child, false) else {
                return false;
            };
            self.nodes.insert(at, &found);
        }
        self.may_work(usize::from(was || is) * self.nodes.len() / 32)
    }

    /// The same for an element that now has other classes; `was` tells whether
    /// it was in the collection.
    fn follow_class(&mut self, doc: &Document, element: NodeId, was: bool) -> bool {
        self.look_up(doc);
        let is = self.wanted.fits(doc, element);
        if was == is || !selector::contains(doc, self.key.root, element) || element == self.key.root {
            return true;
        }
        let at = if was {
            self.nodes.place(element)
        } else {
            self.gap(doc, element, true)
        };
        match at {
            Some(at) if was => self.nodes.remove(at, 1),
            Some(at) => self.nodes.insert(at, &[element]),
            None => return false,
        }
        self.may_work(self.nodes.len() / 32)
    }

    /// Where the matches in the subtree of `top` belong, or only `top` itself:
    /// looks for the nearest entry in both directions.
    fn gap(&self, doc: &Document, top: NodeId, only: bool) -> Option<usize> {
        let root = self.key.root;
        let mut before = Some(top);
        let mut below = doc.first_child(top).filter(|_| only);
        let mut after = top;
        loop {
            if let Some(n) = before {
                let n = match doc.prev_sibling(n) {
                    Some(mut n) => {
                        while let Some(last) = doc.last_child(n) {
                            n = last;
                        }
                        n
                    }
                    None => doc.parent(n)?,
                };
                if n == root {
                    return Some(0);
                }
                if self.wanted.fits(doc, n) {
                    if let Some(at) = self.nodes.place(n) {
                        return Some(at + 1);
                    }
                    // One that comes with this one and is not in the list yet.
                    before = None;
                } else {
                    before = Some(n);
                }
            }
            let next = below.or_else(|| {
                let mut at = after;
                while at != root {
                    if let next @ Some(_) = doc.next_sibling(at) {
                        return next;
                    }
                    at = doc.parent(at)?;
                }
                None
            });
            match next {
                None => return Some(self.nodes.len()),
                Some(n) if self.wanted.fits(doc, n) => return self.nodes.place(n),
                Some(n) => (after, below) = (n, doc.first_child(n)),
            }
            if !self.may_work(2) {
                return None;
            }
        }
    }
}

/// `nodes.iter().position(..)`, sixteen at a time: without an exit in between,
/// the compiler compares them all at once.
fn position(nodes: &[NodeId], node: NodeId) -> Option<usize> {
    let (chunks, rest) = nodes.as_chunks::<16>();
    let hit = chunks
        .iter()
        .position(|chunk| chunk.iter().fold(false, |hit, &x| hit | (x == node)));
    let (start, few) = match hit {
        Some(i) => (i * 16, &chunks[i][..]),
        None => (chunks.len() * 16, rest),
    };
    few.iter().position(|&x| x == node).map(|i| start + i)
}

/// Child lists up to this length are kept in step with changes in the middle.
const MAX_FOLLOWED: usize = 4096;

impl Snapshot {
    /// Script reads the list.
    #[inline]
    fn read(&self) -> &[NodeId] {
        self.work.set(0);
        &self.nodes
    }

    /// Applies the move of one node, if that is cheap.
    fn follow(
        &mut self,
        doc: &Document,
        child: NodeId,
        from: Option<NodeId>,
        to: Option<NodeId>,
    ) -> bool {
        let elements = match self.key.kind {
            Kind::ChildNodes => false,
            Kind::Children => true,
            _ => return self.follow_named(doc, child, from, to),
        };
        let root = Some(self.key.root);
        if (from != root && to != root) || (elements && !doc.is_element(child)) {
            return true;
        }
        let nodes = &mut self.nodes;
        let small = nodes.len() <= MAX_FOLLOWED;
        let place = |nodes: &[NodeId], n: NodeId| match nodes {
            [.., last] if *last == n => Some(nodes.len() - 1),
            _ if small => position(nodes, n),
            _ => None,
        };
        if from == root {
            let Some(at) = place(nodes, child) else {
                return false;
            };
            nodes.remove(at, 1);
        }
        if to == root {
            let next = if elements {
                doc.next_element_sibling(child)
            } else {
                doc.next_sibling(child)
            };
            match next {
                None => nodes.insert(nodes.len(), &[child]),
                Some(next) => {
                    let Some(at) = place(nodes, next) else {
                        return false;
                    };
                    nodes.insert(at, &[child]);
                }
            }
        }
        true
    }
}

/// A position in a child list: the node at `index`, valid for one tree version.
#[derive(Clone, Copy)]
struct Cursor {
    key: Key,
    tree_version: u64,
    index: u32,
    node: NodeId,
}

struct StaticList {
    object: v8::Weak<v8::Object>,
    nodes: Rc<[NodeId]>,
}

const SNAPSHOTS: usize = 8;
const OBJECTS: usize = 32;

#[derive(Default)]
pub(crate) struct Collections {
    snapshots: Vec<Snapshot>,
    next_snapshot: usize,
    lists: FastMap<u32, StaticList>,
    next_list: u32,
    /// Number of lists at which dead ones are looked for.
    sweep_at: usize,
    /// Bytes of ids in `lists`, and the amount at which dead ones are looked
    /// for.
    list_bytes: usize,
    sweep_bytes: usize,
    /// Recently made live collection objects, so that `el.childNodes` in a
    /// loop does not allocate.
    objects: Vec<Option<(Key, Slot<v8::Object>)>>,
    /// Where the last walk over a child list ended, for `list[i]; list[i + 1]`
    /// loops that change the tree in between.
    cursor: Option<Cursor>,
    /// The last counted length of a child list.
    length: Option<(Key, u64, u32)>,
    /// Nodes passed on walks since the last snapshot made instead of one, and
    /// what that one cost.
    walked: usize,
    walk_budget: usize,
    /// Names used by tag and class collections; keys hold an index into this.
    /// As text: they are not to stay in the document, see `names.rs`.
    args: Vec<Rc<str>>,
    arg_index: HashMap<Rc<str>, u32>,
    arg_bytes: usize,
}

impl Collections {
    pub fn has_static_lists(&self) -> bool {
        !self.lists.is_empty()
    }

    /// Forgets everything that depends on the current document.
    pub fn clear(&mut self, isolate: &mut v8::Isolate) {
        self.drop_caches(isolate);
        *self = Collections {
            next_list: self.next_list,
            ..Default::default()
        };
    }

    /// The size of the arguments. Keys have their numbers, so they stay.
    pub fn arg_bytes(&self) -> usize {
        self.arg_bytes
    }

    /// Many attributes may be new, not only classes.
    pub fn attributes_came(&mut self) {
        self.snapshots
            .retain(|s| matches!(s.decided_by(), None | Some(atoms::CLASS)));
    }

    /// Drops the cached objects and snapshots, which would keep nodes alive.
    pub fn drop_caches(&mut self, isolate: &mut v8::Isolate) {
        for (_, object) in self.objects.drain(..).flatten() {
            object.release(isolate);
        }
        self.snapshots.clear();
        self.cursor = None;
        self.length = None;
    }

    /// Keeps what is known about child lists when one node has moved, which
    /// took the tree from version `before` to the next: loops that sort or
    /// append rows look at the list after every step.
    #[inline]
    pub fn child_moved(
        &mut self,
        doc: &Document,
        before: u64,
        child: NodeId,
        from: Option<NodeId>,
        to: Option<NodeId>,
    ) {
        let after = before + 1;
        for s in &mut self.snapshots {
            if s.tree_version == before && s.follow(doc, child, from, to) {
                s.tree_version = after;
            }
        }
        if let Some((key, version, n)) = &mut self.length {
            if *version == before && *n > 0 {
                *version = after;
                if key.kind == Kind::ChildNodes || doc.is_element(child) {
                    *n -= u32::from(from == Some(key.root));
                    *n += u32::from(to == Some(key.root));
                }
            }
        }
        if let Some(cursor) = &mut self.cursor {
            let root = Some(cursor.key.root);
            if cursor.tree_version == before && from != root && to != root {
                cursor.tree_version = after;
            }
        }
    }

    /// A bit for each collection that has the element and that the attribute
    /// decides about.
    pub fn with_attribute(&self, doc: &Document, element: NodeId, name: Atom) -> u32 {
        let mut bits = 0;
        for (i, s) in self.snapshots.iter().enumerate() {
            if s.decided_by() == Some(name) && s.wanted.fits(doc, element) {
                bits |= 1 << i;
            }
        }
        bits
    }

    /// Keeps collections by class name in step when an element got other
    /// classes, which took them from version `before` to the next. `lists` is
    /// what [`Collections::with_attribute`] said before.
    pub fn class_changed(&mut self, doc: &Document, before: u64, element: NodeId, lists: u32) {
        for (i, s) in self.snapshots.iter_mut().enumerate() {
            if s.key.kind == Kind::Class
                && s.class_version == before
                && s.follow_class(doc, element, lists >> i & 1 != 0)
            {
                s.class_version = before + 1;
            }
        }
    }

    /// The same for `href` and `name`, for which there are no versions.
    pub fn attribute_changed(&mut self, doc: &Document, name: Atom, element: NodeId, lists: u32) {
        let mut i = 0;
        self.snapshots.retain_mut(|s| {
            let was = lists >> i & 1 != 0;
            i += 1;
            s.decided_by() != Some(name) || s.follow_class(doc, element, was)
        });
    }

    /// Nodes are about to be freed; others may get their ids.
    #[inline]
    pub fn freed(&mut self, nodes: &[NodeId]) {
        let gone = |n: NodeId| match nodes {
            [only] => *only == n,
            _ => nodes.contains(&n),
        };
        if self.snapshots.iter().any(|s| gone(s.key.root)) {
            self.snapshots.retain(|s| !gone(s.key.root));
        }
        if self.length.is_some_and(|l| gone(l.0.root)) {
            self.length = None;
        }
        if self.cursor.is_some_and(|c| gone(c.key.root) || gone(c.node)) {
            self.cursor = None;
        }
    }

    fn object_slot(key: Key) -> usize {
        (key.root.index().wrapping_mul(5) + key.kind as usize + (key.arg as usize) * 7) % OBJECTS
    }

    pub fn cached_object(&self, key: Key) -> Option<&Slot<v8::Object>> {
        let (cached, object) = self.objects.get(Self::object_slot(key))?.as_ref()?;
        (*cached == key).then_some(object)
    }

    /// Returns the object that had to make room.
    #[must_use]
    pub fn cache_object(&mut self, key: Key, object: Slot<v8::Object>) -> Option<Slot<v8::Object>> {
        if self.objects.is_empty() {
            self.objects.resize_with(OBJECTS, || None);
        }
        self.objects[Self::object_slot(key)]
            .replace((key, object))
            .map(|(_, old)| old)
    }

    /// Registers the ids of a static list and returns its number. The caller
    /// then attaches the object with [`Collections::attach`].
    pub fn next_list_id(&mut self) -> u32 {
        self.next_list = self.next_list.wrapping_add(1) & 0x3FFF_FFFF;
        self.next_list
    }

    /// Takes over the ids of a new list. Returns by how much the memory held
    /// for lists changed, for V8's accounting.
    pub fn attach(&mut self, id: u32, object: v8::Weak<v8::Object>, nodes: Rc<[NodeId]>) -> i64 {
        let mut change = std::mem::size_of_val(&*nodes) as i64;
        if self.lists.len() >= self.sweep_at.max(64) || self.list_bytes >= self.sweep_bytes {
            change -= self.sweep();
            self.sweep_at = self.lists.len() * 2;
            self.sweep_bytes = self.list_bytes * 2 + (4 << 20);
        }
        self.list_bytes += std::mem::size_of_val(&*nodes);
        self.lists.insert(
            id,
            StaticList { object, nodes },
        );
        change
    }

    /// Drops lists whose object was collected. Returns the bytes freed.
    pub fn sweep(&mut self) -> i64 {
        let before = self.list_bytes;
        let bytes = &mut self.list_bytes;
        self.lists.retain(|_, l| {
            let alive = !l.object.is_empty();
            if !alive {
                *bytes -= std::mem::size_of_val(&*l.nodes);
            }
            alive
        });
        if self.lists.is_empty() {
            self.lists = FastMap::default();
        }
        (before - self.list_bytes) as i64
    }

    /// Nodes that static lists still refer to.
    pub fn listed(&self) -> HashSet<NodeId> {
        self.lists
            .values()
            .flat_map(|l| l.nodes.iter().copied())
            .collect()
    }

    pub fn bytes(&self) -> usize {
        let ids = |n: usize| n * std::mem::size_of::<NodeId>();
        self.snapshots
            .iter()
            .map(|s| ids(s.nodes.all.capacity()))
            .sum::<usize>()
            + self.list_bytes
            + self.lists.capacity() * (std::mem::size_of::<(u32, StaticList)>() + 1)
    }
}

/// The number for a tag name or class string; `None` if the page has too many
/// names.
pub(crate) fn arg(state: &mut State, name: &str) -> Option<u32> {
    if let Some(&known) = state.collections.arg_index.get(name) {
        return Some(known);
    }
    // It is in there twice, and once as text.
    let bytes = name.len() + 4 * NAME_COST;
    if !state.has_room_for(bytes) {
        return None;
    }
    let c = &mut state.collections;
    let (name, number) = (Rc::<str>::from(name), c.args.len() as u32);
    c.arg_bytes += bytes;
    c.args.push(name.clone());
    c.arg_index.insert(name, number);
    Some(number)
}

/// The number for a namespace (empty for none, `*` for any) and a local name.
pub(crate) fn ns_arg(state: &mut State, namespace: &str, name: &str) -> Option<u32> {
    let name = name.replace(BETWEEN, " ");
    arg(state, &format!("{namespace}{BETWEEN}{name}"))
}

/// Runs `f` on the ids of a collection.
pub(crate) fn with_nodes<R>(state: &mut State, key: Key, f: impl FnOnce(&[NodeId]) -> R) -> R {
    with_document_nodes(state, key, |_, nodes| f(nodes))
}

/// Look up names without copying the entire collection for every property.
pub(crate) fn with_document_nodes<R>(
    state: &mut State,
    key: Key,
    f: impl FnOnce(&Document, &[NodeId]) -> R,
) -> R {
    let State {
        doc,
        index,
        collections: c,
        name_version,
        ..
    } = state;
    if key.kind == Kind::Static {
        return f(doc, c.lists.get(&key.arg).map_or(&[], |l| &l.nodes));
    }
    if let Some(hit) = c
        .snapshots
        .iter()
        .find(|s| s.is_fresh(key, index, *name_version))
    {
        return f(doc, hit.read());
    }
    // Reuse the slot of an outdated snapshot of the same collection.
    let slot = match c.snapshots.iter().position(|s| s.key == key) {
        Some(i) => i,
        None => {
            c.next_snapshot = (c.next_snapshot + 1) % SNAPSHOTS;
            c.next_snapshot.min(c.snapshots.len())
        }
    };
    let snapshot = Snapshot::new(doc, &c.args, key, index, *name_version);
    if slot == c.snapshots.len() {
        c.snapshots.push(snapshot);
    } else {
        c.snapshots[slot] = snapshot;
    }
    f(doc, &c.snapshots[slot].nodes)
}

/// Walks this far before a snapshot of the whole list is made instead.
const WALK: u32 = 256;

/// The node at `index`.
///
/// Child lists are not snapshotted for each change of the tree: a loop that
/// changes nodes and looks at `list[i]` in between would copy the list for
/// every step. Instead a fresh snapshot is used if there is one (they follow
/// moves of single nodes), else the position is found by walking from the start
/// or from the last position. Repeated reads of a far index make a snapshot,
/// at the latest when the walks have cost as much as the last one.
pub(crate) fn item(state: &mut State, key: Key, index: u32) -> Option<NodeId> {
    let direct = matches!(key.kind, Kind::ChildNodes | Kind::Children);
    if !direct {
        return with_nodes(state, key, |n| n.get(index as usize).copied());
    }
    let elements = key.kind == Kind::Children;
    let first = |doc: &Document| {
        if elements {
            doc.first_element_child(key.root)
        } else {
            doc.first_child(key.root)
        }
    };
    if index == 0 {
        return first(&state.doc);
    }
    let version = state.index.tree_version;
    let c = &state.collections;
    if let Some(hit) = c
        .snapshots
        .iter()
        .find(|s| s.key == key && s.tree_version == version)
    {
        return hit.nodes.get(index as usize).copied();
    }
    let next = |doc: &Document, n: NodeId| {
        if elements {
            doc.next_element_sibling(n)
        } else {
            doc.next_sibling(n)
        }
    };
    let cursor = c.cursor.filter(|cur| cur.key == key);
    let (mut at, mut node) = match cursor {
        Some(cur) if cur.tree_version == version && cur.index <= index => {
            if index - cur.index > WALK {
                return with_nodes(state, key, |n| n.get(index as usize).copied());
            }
            (cur.index, cur.node)
        }
        // The cursor is behind, or from before a change: start over.
        Some(cur) if cur.tree_version == version => {
            return with_nodes(state, key, |n| n.get(index as usize).copied());
        }
        outdated => {
            let c = &mut state.collections;
            if outdated.is_some() && index > 8 {
                c.walked += index as usize;
                if c.walked > c.walk_budget {
                    let (found, len) =
                        with_nodes(state, key, |n| (n.get(index as usize).copied(), n.len()));
                    (state.collections.walked, state.collections.walk_budget) = (0, len);
                    return found;
                }
            }
            (0, first(&state.doc)?)
        }
    };
    while at < index {
        node = next(&state.doc, node)?;
        at += 1;
    }
    state.collections.cursor = Some(Cursor {
        key,
        tree_version: version,
        index,
        node,
    });
    Some(node)
}

/// The number of entries.
pub(crate) fn length(state: &mut State, key: Key) -> usize {
    if !matches!(key.kind, Kind::ChildNodes | Kind::Children) {
        return with_nodes(state, key, |n| n.len());
    }
    let version = state.index.tree_version;
    if let Some((k, v, n)) = state.collections.length {
        if k == key && v == version {
            return n as usize;
        }
    }
    let doc = &state.doc;
    let n = if key.kind == Kind::Children {
        doc.children(key.root)
            .filter(|&c| doc.is_element(c))
            .count()
    } else {
        doc.children(key.root).count()
    };
    state.collections.length = Some((key, version, n as u32));
    n
}

/// The number of entries, if it needs no counting.
#[inline(always)]
pub(crate) fn known_length(state: &State, key: Key) -> Option<usize> {
    let c = &state.collections;
    match key.kind {
        Kind::Static => Some(c.lists.get(&key.arg)?.nodes.len()),
        Kind::ChildNodes | Kind::Children => {
            let (known, version, n) = c.length?;
            (known == key && version == state.index.tree_version).then_some(n as usize)
        }
        _ => c
            .snapshots
            .iter()
            .find(|s| s.is_fresh(key, &state.index, state.name_version))
            .map(|s| s.read().len()),
    }
}
