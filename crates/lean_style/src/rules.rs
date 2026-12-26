//! The rules that apply to a document, indexed for matching. Nothing here
//! refers to declarations other than by number, so that threads can share it.

use std::collections::{HashMap, HashSet};
use std::hash::{BuildHasher, BuildHasherDefault, Hasher, RandomState};
use std::mem::size_of;
use std::sync::OnceLock;

use lean_dom::{Atom, Document, NodeId};
use lean_sys::PageVec;
use selectors::bloom::BLOOM_HASH_MASK;
use selectors::context::QuirksMode;
use selectors::parser::{AncestorHashes, Combinator, Component, Selector};

use crate::selector::{
    hash_str, never_matches, uses, uses_has, PseudoClass, PseudoElement, Selectors, Tree,
};
use crate::state::ElementState;

/// Where a declaration comes from, weakest first.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) enum Origin {
    UserAgent,
    Hint,
    Author,
    Inline,
}

/// Orders matched blocks; the last one wins. From the top: the [`Origin`], the
/// tree the rule is from (see [`crate::scope`]; 0 in a [`Rule`]), the layer,
/// the specificity, how near the scoping root is, the order and the block; packed, since they are compared
/// for every element.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) struct Rank {
    place: u64,
    strength: u64,
    block: u32,
}

/// Where the parts of a strength start. Rules beyond the largest order are in
/// the order of their blocks.
const NEARNESS: u32 = 22;
const SPECIFICITY: u32 = 34;
const ORDER: u64 = (1 << NEARNESS) - 1;
const NEAREST: u64 = (1 << (SPECIFICITY - NEARNESS)) - 1;

/// A place at or above this is of an author.
const AUTHOR: u64 = (Origin::Author as u64) << 48;

impl Rank {
    pub fn new(origin: Origin, layer: u32, specificity: u32, order: u32, block: u32) -> Self {
        Rank {
            place: (origin as u64) << 48 | layer as u64,
            strength: (specificity as u64) << SPECIFICITY | (order as u64).min(ORDER),
            block,
        }
    }

    /// The same for a rule in an `@scope` whose root is so far away.
    #[inline]
    pub fn near(self, hops: u32) -> Self {
        let nearness = NEAREST - (hops as u64).min(NEAREST - 1);
        Rank {
            strength: self.strength | nearness << NEARNESS,
            ..self
        }
    }

    /// The same in another context, if it is of an author.
    #[inline]
    pub fn within(self, context: u16) -> Self {
        let context = if self.place >= AUTHOR { context } else { 0 };
        Rank {
            place: self.place | (context as u64) << 32,
            ..self
        }
    }

    /// The context of a rule of an author, `None` for built-in ones.
    pub fn context(&self) -> Option<u16> {
        (self.place >= AUTHOR).then_some((self.place >> 32) as u16)
    }

    #[inline]
    pub fn block(&self) -> u32 {
        self.block
    }
}

#[derive(Clone)]
pub(crate) struct Rule {
    pub selector: Selector<Selectors>,
    pub hashes: AncestorHashes,
    pub pseudo: Option<PseudoElement>,
    /// Position of its `@media` condition in [`crate::engine::Engine`]; 0 if
    /// it always applies.
    pub condition: u32,
    /// Position of its `@scope` in [`crate::within::Scopes`]; 0 is none.
    pub scope: u32,
    /// The selector asks for the root of that.
    pub by_root: bool,
    /// The attributes an element must have; see [`needs`].
    pub needs: u32,
    pub rank: Rank,
}

/// Rules by the rightmost id, class or tag of their selector.
pub(crate) struct RuleSet {
    /// Bucket 0 holds the rules without any of those.
    pub buckets: Vec<Vec<Rule>>,
    /// Those from here on in bucket 0 need one of the attributes in `asked`.
    any: usize,
    asked: u32,
    /// Those for `::backdrop` and `::placeholder`, which few elements have.
    pub backdrop: Vec<Rule>,
    ids: PageMap<Box<str>, u32>,
    classes: PageMap<Box<str>, u32>,
    tags: PageMap<Box<str>, u32>,
    /// Ids and classes ignore case in quirks mode.
    pub mode: QuirksMode,
    pub has_has: bool,
    /// `:defined` occurs.
    pub has_defined: bool,
}

/// What the rules know about a name of the document.
#[derive(Clone, Copy, Default)]
pub(crate) struct AtomInfo {
    pub hash: u32,
    id: u32,
    class: u32,
    tag: u32,
}

/// Per atom index: its hash and buckets, filled on first use.
#[derive(Default)]
pub(crate) struct AtomCache {
    /// For a few names of a document only: takes the place of `atoms`.
    sparse: Option<FastMap<u32, AtomInfo>>,
    /// Those for the rules of shadow trees, by [`crate::scope::Shadows`].
    pub inner: Vec<AtomCache>,
    /// 0 is unknown. Most names of a large document are ids no rule asks for;
    /// their hash is stored right here, with [`PLAIN`] set. The rest are
    /// indices into `named`, from 1.
    atoms: PageVec<u32>,
    named: Vec<AtomInfo>,
}

const PLAIN: u32 = 1 << 31;
const _: () = assert!(BLOOM_HASH_MASK < PLAIN);

pub(crate) enum Key<'s> {
    Id(&'s str),
    Class(&'s str),
    Tag(&'s str),
}

/// Nested `:is()` looked into for a key.
const MAX_KEY_DEPTH: usize = 8;
/// Buckets one selector may be put in.
const MAX_KEYS: usize = 8;

/// The most selective names of the compound that describes the element itself:
/// an element that matches has at least one of them. Empty if there is none.
pub(crate) fn subject_keys(s: &Selector<Selectors>) -> Vec<Key<'_>> {
    keys_from(s, 0)
}

fn keys_from(s: &Selector<Selectors>, depth: usize) -> Vec<Key<'_>> {
    let mut iter = s.iter();
    let mut keys = Vec::new();
    loop {
        for c in iter.by_ref() {
            compound_keys(c, depth, &mut keys);
        }
        // For `x::before` the element's compound follows the pseudo-element.
        match iter.next_sequence() {
            Some(Combinator::PseudoElement) => {}
            _ => return keys,
        }
    }
}

/// Attributes without which an element cannot match, as bits by the hashes of
/// their names. Most elements lack most of them, and this is found out much
/// faster than by looking at the selector.
pub(crate) fn needs(s: &Selector<Selectors>) -> u32 {
    let mut iter = s.iter();
    let mut all = 0;
    loop {
        for c in iter.by_ref() {
            let name = match c {
                Component::AttributeInNoNamespaceExists {
                    local_name,
                    local_name_lower,
                } if local_name == local_name_lower => local_name.as_str(),
                Component::AttributeInNoNamespace { local_name, .. } => local_name.as_str(),
                Component::NonTSPseudoClass(PseudoClass::Link) => "href",
                Component::NonTSPseudoClass(PseudoClass::Is(ElementState::FULLSCREEN)) => {
                    all |= FULLSCREEN;
                    continue;
                }
                _ => continue,
            };
            all |= attr_bit(hash_str(name) & BLOOM_HASH_MASK);
        }
        // As in `keys_from`.
        match iter.next_sequence() {
            Some(Combinator::PseudoElement) => {}
            _ => return all,
        }
    }
}

/// Stands for `:fullscreen` among the attributes, as every page has a rule for
/// it and next to no element is in that state. No attribute has this bit.
const FULLSCREEN: u32 = 1 << 31;

/// The bits of the states of an element in [`needs`].
pub(crate) fn state_bits(states: ElementState) -> u32 {
    match states.contains(ElementState::FULLSCREEN) {
        true => FULLSCREEN,
        false => 0,
    }
}

/// The bit of an attribute in [`needs`].
#[inline]
pub(crate) fn attr_bit(hash: u32) -> u32 {
    1 << ((hash ^ hash >> 11) % 31)
}

/// Improves the keys of a compound with one more of its parts.
pub(crate) fn compound_keys<'s>(
    c: &'s Component<Selectors>,
    depth: usize,
    keys: &mut Vec<Key<'s>>,
) {
    let score = |k: &[Key]| match k {
        [] => 0,
        [Key::Id(_)] => 5,
        [Key::Class(_)] => 4,
        k if k.iter().any(|k| matches!(k, Key::Tag(_))) => 1 + (k.len() == 1) as u32,
        _ => 3,
    };
    let found = match c {
        Component::ID(n) => vec![Key::Id(n.as_str())],
        Component::Class(n) => vec![Key::Class(n.as_str())],
        Component::LocalName(n) => vec![Key::Tag(n.lower_name.as_str())],
        Component::Is(l) | Component::Where(l) if depth < MAX_KEY_DEPTH => {
            let mut all = Vec::new();
            for s in l.slice() {
                let some = keys_from(s, depth + 1);
                if some.is_empty() || all.len() + some.len() > MAX_KEYS {
                    return;
                }
                all.extend(some);
            }
            all
        }
        _ => return,
    };
    if score(&found) > score(keys) {
        *keys = found;
    }
}

/// Whether the document lacks a name that the selector needs somewhere.
pub(crate) fn cannot_match(s: &Selector<Selectors>, tree: &Tree) -> bool {
    let quirks = tree.quirks();
    s.iter_raw_match_order().any(|c| match c {
        Component::ID(n) | Component::Class(n) => !quirks && !tree.knows(n),
        Component::LocalName(n) => !tree.knows(&n.name) && !tree.knows(&n.lower_name),
        _ => false,
    })
}

impl RuleSet {
    pub fn new(tree: &Tree) -> Self {
        RuleSet {
            buckets: vec![Vec::new()],
            any: 0,
            asked: 0,
            backdrop: Vec::new(),
            ids: PageMap::default(),
            classes: PageMap::default(),
            tags: PageMap::default(),
            mode: match tree.doc.quirks_mode() {
                lean_dom::QuirksMode::Quirks => QuirksMode::Quirks,
                lean_dom::QuirksMode::LimitedQuirks => QuirksMode::LimitedQuirks,
                lean_dom::QuirksMode::NoQuirks => QuirksMode::NoQuirks,
            },
            has_has: false,
            has_defined: false,
        }
    }

    fn quirks(&self) -> bool {
        self.mode == QuirksMode::Quirks
    }

    /// The form in which ids and classes are compared.
    pub fn fold(&self, s: &str) -> Box<str> {
        if self.quirks() {
            s.to_ascii_lowercase().into()
        } else {
            s.into()
        }
    }

    /// The bucket for a name, made if needed.
    pub fn bucket(&mut self, key: &Key) -> u32 {
        let next = self.buckets.len() as u32;
        let (map, name) = match key {
            Key::Id(n) => (&mut self.ids, *n),
            Key::Class(n) => (&mut self.classes, *n),
            Key::Tag(n) => (&mut self.tags, *n),
        };
        let fold = self.mode == QuirksMode::Quirks && !matches!(key, Key::Tag(_));
        let name: Box<str> = if fold {
            name.to_ascii_lowercase().into()
        } else {
            name.into()
        };
        let bucket = *map.entry(name).or_insert(next);
        if bucket == next {
            self.buckets.push(Vec::new());
        }
        bucket
    }

    /// Adds a rule. With a tree, drops it if that document cannot match it.
    /// Returns whether it was added.
    pub fn insert(&mut self, rule: Rule, only: Option<&Tree>) -> bool {
        if never_matches(&rule.selector, false)
            || only.is_some_and(|t| cannot_match(&rule.selector, t))
        {
            return false;
        }
        self.add(rule);
        true
    }

    pub fn is_empty(&self) -> bool {
        self.backdrop.is_empty() && self.buckets.iter().all(|b| b.is_empty())
    }

    /// Notes what a rule needs that is kept elsewhere or added next.
    pub fn note(&mut self, s: &Selector<Selectors>) {
        let (has, defined) = uses(s);
        self.has_has |= has;
        self.has_defined |= defined;
    }

    /// Adds a rule that may match.
    pub fn add(&mut self, rule: Rule) {
        self.note(&rule.selector);
        if matches!(rule.pseudo, Some(PseudoElement::Backdrop | PseudoElement::Placeholder)) {
            self.backdrop.push(rule);
            return;
        }
        let mut buckets: Vec<u32> = Vec::new();
        for k in subject_keys(&rule.selector) {
            let b = self.bucket(&k);
            if !buckets.contains(&b) {
                buckets.push(b);
            }
        }
        match buckets.split_last() {
            None => self.add_any(rule),
            Some((&last, rest)) => {
                for &b in rest {
                    self.buckets[b as usize].push(rule.clone());
                }
                self.buckets[last as usize].push(rule);
            }
        }
    }

    /// Adds a rule to bucket 0.
    fn add_any(&mut self, rule: Rule) {
        let all = &mut self.buckets[0];
        self.asked |= rule.needs;
        let first = rule.needs == 0;
        all.push(rule);
        if first {
            let last = all.len() - 1;
            all.swap(self.any, last);
            self.any += 1;
        }
    }

    /// The rules in bucket 0 for an element with these attributes, see
    /// [`needs`].
    #[inline]
    pub fn for_any(&self, attrs: u32) -> &[Rule] {
        let all = &self.buckets[0];
        match attrs & self.asked {
            0 => &all[..self.any],
            _ => all,
        }
    }

    /// Drops the rules that use `:has()`.
    pub fn drop_has(&mut self) {
        for b in self.buckets.iter_mut().chain([&mut self.backdrop]) {
            b.retain(|r| !uses_has(&r.selector));
        }
        self.any = self.buckets[0].iter().filter(|r| r.needs == 0).count();
        self.has_has = false;
    }

    /// Approximate bytes held, without the selectors shared with the sheets.
    pub fn bytes(&self) -> usize {
        let names = |m: &PageMap<Box<str>, u32>| {
            m.capacity() * 25 + m.keys().map(|k| k.len()).sum::<usize>()
        };
        self.buckets.capacity() * size_of::<Vec<Rule>>()
            + self.backdrop.capacity() * size_of::<Rule>()
            + self.buckets.iter().map(Vec::capacity).sum::<usize>() * size_of::<Rule>()
            + names(&self.ids)
            + names(&self.classes)
            + names(&self.tags)
    }
}

impl AtomCache {
    /// For rules that few elements are matched with.
    pub fn sparse() -> Self {
        AtomCache {
            sparse: Some(FastMap::default()),
            ..Default::default()
        }
    }

    #[inline]
    pub fn get(&mut self, rules: &RuleSet, doc: &Document, atom: Atom) -> AtomInfo {
        let known = self.atoms.get(atom.index() as usize).copied().unwrap_or(0);
        if known & PLAIN != 0 {
            return AtomInfo {
                hash: known & !PLAIN,
                ..Default::default()
            };
        }
        match self.named.get((known as usize).wrapping_sub(1)) {
            Some(i) => *i,
            None => self.fill(rules, doc, atom),
        }
    }

    #[cold]
    fn fill(&mut self, rules: &RuleSet, doc: &Document, atom: Atom) -> AtomInfo {
        let i = atom.index() as usize;
        if let Some(info) = self.sparse.as_ref().and_then(|m| m.get(&(i as u32))) {
            return *info;
        }
        let s = doc.atom_str(atom);
        let lower = s.to_ascii_lowercase();
        let name = if rules.quirks() { &*lower } else { s };
        let find = |m: &PageMap<Box<str>, u32>, k: &str| m.get(k).copied().unwrap_or(0);
        let info = AtomInfo {
            hash: hash_str(s) & BLOOM_HASH_MASK,
            id: find(&rules.ids, name),
            class: find(&rules.classes, name),
            tag: find(&rules.tags, &lower),
        };
        if let Some(m) = &mut self.sparse {
            m.insert(i as u32, info);
            return info;
        }
        if i >= self.atoms.len() {
            self.atoms.resize(i + 1, 0);
        }
        self.atoms[i] = if (info.id, info.class, info.tag) == (0, 0, 0) {
            info.hash | PLAIN
        } else {
            self.named.push(info);
            self.named.len() as u32
        };
        info
    }

    /// Calls `f` with every bucket an element belongs to, except 0.
    #[inline]
    pub fn buckets(&mut self, rules: &RuleSet, doc: &Document, id: NodeId, mut f: impl FnMut(u32)) {
        let mut add = |b: u32| {
            if b != 0 {
                f(b)
            }
        };
        if let Some(t) = doc.tag(id) {
            add(self.get(rules, doc, t).tag);
        }
        if let Some(i) = doc.id(id) {
            add(self.get(rules, doc, i).id);
        }
        for &c in doc.classes(id) {
            add(self.get(rules, doc, c).class);
        }
    }

    pub fn bytes(&self) -> usize {
        self.atoms.bytes()
            + self.named.capacity() * size_of::<AtomInfo>()
            + self.sparse.as_ref().map_or(0, |m| m.capacity() * 21)
            + self.inner.iter().map(Self::bytes).sum::<usize>()
            + self.inner.capacity() * size_of::<AtomCache>()
    }
}

/// A fast hash for small keys made of our own numbers.
#[derive(Default)]
pub(crate) struct Mix(u64);

impl Hasher for Mix {
    fn finish(&self) -> u64 {
        // The table uses the top and the bottom bits.
        self.0 ^ (self.0 >> 29)
    }
    fn write(&mut self, bytes: &[u8]) {
        for c in bytes.chunks(8) {
            let mut word = [0; 8];
            word[..c.len()].copy_from_slice(c);
            self.write_u64(u64::from_le_bytes(word));
        }
    }
    fn write_u8(&mut self, v: u8) {
        self.write_u64(v as u64)
    }
    fn write_u32(&mut self, v: u32) {
        self.write_u64(v as u64)
    }
    fn write_u64(&mut self, v: u64) {
        self.0 = (self.0.rotate_left(23) ^ v).wrapping_mul(0x9e37_79b9_7f4a_7c15);
    }
    fn write_usize(&mut self, v: usize) {
        self.write_u64(v as u64)
    }
}

pub(crate) type FastMap<K, V> = HashMap<K, V, BuildHasherDefault<Mix>>;

/// A fast hash for what comes from the page: names, values, whole styles. Its
/// key is random for each process, so that no page can be made of names that
/// all end up in one place.
#[derive(Clone, Copy)]
pub(crate) struct Keyed {
    state: u64,
    key: u64,
}

/// Both halves of a product: every bit depends on all those of both factors.
#[inline]
fn fold(a: u64, b: u64) -> u64 {
    let all = a as u128 * b as u128;
    all as u64 ^ (all >> 64) as u64
}

impl Default for Keyed {
    #[inline]
    fn default() -> Self {
        static KEYS: OnceLock<Keyed> = OnceLock::new();
        *KEYS.get_or_init(|| {
            let random = RandomState::new();
            Keyed {
                state: random.hash_one(1),
                key: random.hash_one(2) | 1,
            }
        })
    }
}

impl Hasher for Keyed {
    #[inline]
    fn finish(&self) -> u64 {
        fold(self.state, self.key.rotate_left(32))
    }
    #[inline]
    fn write(&mut self, bytes: &[u8]) {
        let (words, rest) = bytes.as_chunks::<8>();
        for w in words {
            self.write_u64(u64::from_le_bytes(*w));
        }
        let mut last = [0; 8];
        last[..rest.len()].copy_from_slice(rest);
        // The length keeps apart what differs in zeros at the end only.
        self.state = self.state.wrapping_add(bytes.len() as u64);
        self.write_u64(u64::from_le_bytes(last));
    }
    #[inline]
    fn write_u8(&mut self, v: u8) {
        self.write_u64(v as u64)
    }
    #[inline]
    fn write_u32(&mut self, v: u32) {
        self.write_u64(v as u64)
    }
    #[inline]
    fn write_u64(&mut self, v: u64) {
        self.state = fold(self.state ^ v, self.key);
    }
    #[inline]
    fn write_usize(&mut self, v: usize) {
        self.write_u64(v as u64)
    }
}

/// A map with keys from the page.
pub(crate) type PageMap<K, V> = HashMap<K, V, BuildHasherDefault<Keyed>>;
pub(crate) type PageSet<K> = HashSet<K, BuildHasherDefault<Keyed>>;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hashes_differ() {
        let hash = |parts: &[&[u8]]| {
            let mut h = Keyed::default();
            parts.iter().for_each(|p| h.write(p));
            h.finish()
        };
        let mut seen = HashSet::new();
        for n in 0..40 {
            assert!(seen.insert(hash(&[&vec![0; n]])), "{n} zeros");
            assert!(seen.insert(hash(&[&vec![b'a'; n], b"b"])), "{n} letters");
        }
        // Spread over both ends, which is what a table looks at.
        let all: Vec<u64> = (0..4096u32).map(|n| hash(&[&n.to_le_bytes()])).collect();
        for shift in [0, 57] {
            let mut places = [0; 128];
            all.iter()
                .for_each(|h| places[(h >> shift) as usize % 128] += 1);
            assert!(places.iter().all(|&n| n < 80), "{places:?}");
        }
    }
}
