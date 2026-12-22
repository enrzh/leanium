//! `NodeList` and `HTMLCollection`.
//!
//! A collection object only carries a key in its internal fields: the root
//! node, what is collected and an argument. The matching node ids live in a
//! small cache on the Rust side, validated by the tree version, so indexed
//! loops cost O(1) per access. Static lists (`querySelectorAll`) own their ids
//! and create wrappers only for the entries script looks at.

use std::collections::{HashMap, HashSet};

use lean_dom::{Atom, Document, NodeId};

use crate::ffi;
use crate::state::State;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u32)]
pub(crate) enum Kind {
    /// All child nodes.
    ChildNodes,
    /// Element children.
    Children,
    /// Descendants by qualified name; the argument comes from [`Collections::arg`].
    Tag,
    /// Descendants by class; the argument comes from [`Collections::arg`].
    Class,
    /// A static list; the argument is its number.
    Static,
}

impl Kind {
    fn from_u32(v: u32) -> Kind {
        match v {
            0 => Kind::ChildNodes,
            1 => Kind::Children,
            2 => Kind::Tag,
            3 => Kind::Class,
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
    pub fn store(self, object: v8::Local<v8::Object>) {
        ffi::set_field(object, 0, self.root.index() as u32);
        ffi::set_field(object, 1, self.kind as u32);
        ffi::set_field(object, 2, self.arg);
    }

    /// Reads the key of an object made from a collection template.
    #[inline]
    pub fn load(object: v8::Local<v8::Object>) -> Option<Key> {
        Some(Key {
            root: NodeId::from_index(ffi::field(object, 0) as usize)?,
            kind: Kind::from_u32(ffi::field(object, 1)),
            arg: ffi::field(object, 2),
        })
    }
}

struct Snapshot {
    key: Key,
    tree_version: u64,
    class_version: u64,
    nodes: Vec<NodeId>,
}

struct StaticList {
    object: v8::Weak<v8::Object>,
    nodes: Box<[NodeId]>,
}

const SNAPSHOTS: usize = 8;
const OBJECTS: usize = 32;

#[derive(Default)]
pub(crate) struct Collections {
    snapshots: Vec<Snapshot>,
    next_snapshot: usize,
    lists: HashMap<u32, StaticList>,
    next_list: u32,
    /// Number of lists at which dead ones are looked for.
    sweep_at: usize,
    /// Bytes of ids in `lists`, and the amount at which dead ones are looked
    /// for.
    list_bytes: usize,
    sweep_bytes: usize,
    /// Recently made live collection objects, so that `el.childNodes` in a
    /// loop does not allocate.
    objects: Vec<Option<(Key, v8::Global<v8::Object>)>>,
    /// Names used by tag and class collections; keys hold an index into this.
    args: Vec<Atom>,
    arg_index: HashMap<Atom, u32>,
}

impl Collections {
    pub fn has_static_lists(&self) -> bool {
        !self.lists.is_empty()
    }

    /// Forgets everything that depends on the current document.
    pub fn clear(&mut self) {
        *self = Collections {
            next_list: self.next_list,
            ..Default::default()
        };
    }

    /// The number for a tag name or class string.
    pub fn arg(&mut self, doc: &mut Document, name: &str) -> u32 {
        let atom = doc.intern(name);
        let Collections {
            args, arg_index, ..
        } = self;
        *arg_index.entry(atom).or_insert_with(|| {
            // Lookups while collecting only have `&Document`.
            doc.intern(&name.to_ascii_lowercase());
            for class in name.split_ascii_whitespace() {
                doc.intern(class);
            }
            args.push(atom);
            args.len() as u32 - 1
        })
    }

    /// Drops the cached objects and snapshots, which would keep nodes alive.
    pub fn drop_caches(&mut self) {
        self.objects.clear();
        self.snapshots.clear();
    }

    fn object_slot(key: Key) -> usize {
        (key.root.index().wrapping_mul(5) + key.kind as usize + (key.arg as usize) * 7) % OBJECTS
    }

    pub fn cached_object(&self, key: Key) -> Option<&v8::Global<v8::Object>> {
        let (cached, object) = self.objects.get(Self::object_slot(key))?.as_ref()?;
        (*cached == key).then_some(object)
    }

    pub fn cache_object(&mut self, key: Key, object: v8::Global<v8::Object>) {
        if self.objects.is_empty() {
            self.objects.resize_with(OBJECTS, || None);
        }
        self.objects[Self::object_slot(key)] = Some((key, object));
    }

    /// Registers the ids of a static list and returns its number. The caller
    /// then attaches the object with [`Collections::attach`].
    pub fn next_list_id(&mut self) -> u32 {
        self.next_list = self.next_list.wrapping_add(1) & 0x3FFF_FFFF;
        self.next_list
    }

    /// Takes over the ids of a new list. Returns by how much the memory held
    /// for lists changed, for V8's accounting.
    pub fn attach(&mut self, id: u32, object: v8::Weak<v8::Object>, nodes: Vec<NodeId>) -> i64 {
        let mut change = std::mem::size_of_val(nodes.as_slice()) as i64;
        if self.lists.len() >= self.sweep_at.max(64) || self.list_bytes >= self.sweep_bytes {
            change -= self.sweep();
            self.sweep_at = self.lists.len() * 2;
            self.sweep_bytes = self.list_bytes * 2 + (4 << 20);
        }
        self.list_bytes += std::mem::size_of_val(nodes.as_slice());
        self.lists.insert(
            id,
            StaticList {
                object,
                nodes: nodes.into_boxed_slice(),
            },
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
            self.lists = HashMap::new();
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
            .map(|s| ids(s.nodes.capacity()))
            .sum::<usize>()
            + self.list_bytes
            + self.lists.capacity() * (std::mem::size_of::<(u32, StaticList)>() + 1)
    }
}

/// Runs `f` on the ids of a collection.
pub(crate) fn with_nodes<R>(state: &mut State, key: Key, f: impl FnOnce(&[NodeId]) -> R) -> R {
    let State {
        doc,
        index,
        collections: c,
        ..
    } = state;
    if key.kind == Kind::Static {
        return f(c.lists.get(&key.arg).map_or(&[], |l| &l.nodes));
    }
    let fresh = |s: &Snapshot| {
        s.key == key
            && s.tree_version == index.tree_version
            && (key.kind != Kind::Class || s.class_version == index.class_version)
    };
    if let Some(hit) = c.snapshots.iter().find(|s| fresh(s)) {
        return f(&hit.nodes);
    }
    // Reuse the slot of an outdated snapshot of the same collection.
    let slot = match c.snapshots.iter().position(|s| s.key == key) {
        Some(i) => i,
        None => {
            c.next_snapshot = (c.next_snapshot + 1) % SNAPSHOTS;
            c.next_snapshot.min(c.snapshots.len())
        }
    };
    let snapshot = Snapshot {
        key,
        tree_version: index.tree_version,
        class_version: index.class_version,
        nodes: compute(doc, &c.args, key),
    };
    if slot == c.snapshots.len() {
        c.snapshots.push(snapshot);
    } else {
        c.snapshots[slot] = snapshot;
    }
    f(&c.snapshots[slot].nodes)
}

/// The node at `index`. Access to the first child skips the snapshot, so
/// `while (list[0]) remove(list[0])` is linear.
pub(crate) fn item(state: &mut State, key: Key, index: u32) -> Option<NodeId> {
    if index == 0 && key.kind == Kind::ChildNodes {
        return state.doc.first_child(key.root);
    }
    if index == 0 && key.kind == Kind::Children {
        return state.doc.first_element_child(key.root);
    }
    with_nodes(state, key, |n| n.get(index as usize).copied())
}

fn compute(doc: &Document, args: &[Atom], key: Key) -> Vec<NodeId> {
    let arg = || args.get(key.arg as usize).copied();
    match key.kind {
        Kind::ChildNodes => doc.children(key.root).collect(),
        Kind::Children => doc
            .children(key.root)
            .filter(|&n| doc.is_element(n))
            .collect(),
        Kind::Tag => arg().map_or_else(Vec::new, |a| by_tag(doc, key.root, a)),
        Kind::Class => arg().map_or_else(Vec::new, |a| by_class(doc, key.root, a)),
        Kind::Static => Vec::new(),
    }
}

fn by_tag(doc: &Document, root: NodeId, exact: Atom) -> Vec<NodeId> {
    let name = doc.atom_str(exact);
    let all = name == "*";
    let lower = doc.atom(&name.to_ascii_lowercase());
    doc.descendants(root)
        .filter(|&n| {
            doc.tag(n).is_some_and(|t| {
                all || if doc.is_html_element(n) {
                    Some(t) == lower
                } else {
                    t == exact
                }
            })
        })
        .collect()
}

fn by_class(doc: &Document, root: NodeId, names: Atom) -> Vec<NodeId> {
    // `Collections::arg` interned every name.
    let wanted: Vec<Atom> = doc
        .atom_str(names)
        .split_ascii_whitespace()
        .filter_map(|name| doc.atom(name))
        .collect();
    if wanted.is_empty() {
        return Vec::new();
    }
    doc.descendants(root)
        .filter(|&n| {
            doc.is_element(n)
                && wanted
                    .iter()
                    .all(|&c| crate::selector::has_class(doc, n, c))
        })
        .collect()
}
