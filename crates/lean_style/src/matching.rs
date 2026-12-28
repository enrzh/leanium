//! Finding the rules that match each element, on one thread or several.
//!
//! The result per element is the number of a list of declaration blocks.
//! Elements with the same rules get the same number, so everything after this
//! step works on small integers. No `Rc` is touched here, which is what lets
//! several threads match while the cascade stays on one.

use std::sync::atomic::{AtomicIsize, AtomicU32, Ordering};
use std::sync::{Arc, Condvar, Mutex, PoisonError};

use lean_dom::{atoms, Document, NodeId};
use lean_sys::PageVec;
use selectors::bloom::BloomFilter;
use selectors::context::{
    MatchingContext, MatchingForInvalidation, MatchingMode, NeedsSelectorFlags, SelectorCaches,
};
use selectors::matching::matches_selector;
use selectors::{Element, OpaqueElement};

use crate::hints::hint_key;
use crate::map::PSEUDOS;
use crate::rules::{AtomCache, FastMap, Rank, Rule, RuleSet};
use crate::scope::{Shadows, CONTEXT, MAX_CONTEXTS, OWN, OWN_CONTEXT};
use crate::selector::{is_text_control, namespace_hash, ElementRef, Kids, PseudoElement, Selectors, Tree};
use crate::within::{self, RootCache, Scopes, Within};

/// Numbered lists of blocks in cascade order. Number 0 is the empty list.
/// If rules of several trees apply, [`CONTEXT`] or [`OWN_CONTEXT`] stands
/// before those of each.
pub(crate) struct Lists {
    numbers: FastMap<Arc<[u32]>, u32>,
    pub lists: Vec<Arc<[u32]>>,
    heap: usize,
}

impl Default for Lists {
    fn default() -> Self {
        let mut l = Lists {
            numbers: FastMap::default(),
            lists: Vec::new(),
            heap: 0,
        };
        l.number(&[]);
        l
    }
}

impl Lists {
    pub fn number(&mut self, blocks: &[u32]) -> u32 {
        if let Some(&n) = self.numbers.get(blocks) {
            return n;
        }
        self.add(blocks.into())
    }

    /// The number of a list made elsewhere.
    pub fn adopt(&mut self, list: &Arc<[u32]>) -> u32 {
        match self.numbers.get(list) {
            Some(&n) => n,
            None => self.add(list.clone()),
        }
    }

    fn add(&mut self, list: Arc<[u32]>) -> u32 {
        let n = self.lists.len() as u32;
        self.heap += 16 + list.len() * 4;
        self.numbers.insert(list.clone(), n);
        self.lists.push(list);
        n
    }

    pub fn bytes(&self) -> usize {
        self.heap + self.lists.capacity() * 16 + self.numbers.capacity() * 25
    }
}

/// What matched an element: numbers of block lists.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct Found {
    pub element: u32,
    /// For `::before`, `::after`, `::marker`, `::backdrop`, `::first-letter`
    /// and `::first-line`.
    pub pseudo: [u32; PSEUDOS],
    /// The element has a `style` attribute or presentational hints.
    pub attrs: bool,
}

/// Matches elements against the rules, given their ancestors.
pub(crate) struct Matcher<'a> {
    tree: &'a Tree<'a>,
    rules: &'a RuleSet,
    /// Only for a flat tree.
    shadows: Option<&'a Shadows>,
    /// Open elements of a flat tree, with their marks and shadow roots.
    open: Vec<(NodeId, usize, Option<NodeId>)>,
    /// Whether links have a hint, from `<body link>`.
    link: bool,
    /// Which conditions of rules are met. Not needed if all rules apply.
    pub conditions: &'a [bool],
    scopes: Scopes,
    scope_roots: RootCache,
    pub atoms: AtomCache,
    pub lists: Lists,
    caches: SelectorCaches,
    /// Names of the open ancestors.
    bloom: Box<BloomFilter>,
    hashes: Vec<u32>,
    // Scratch space.
    ranks: [Vec<Rank>; 1 + PSEUDOS],
    buckets: Vec<u32>,
    blocks: Vec<u32>,
    /// The attributes of the element, as in [`crate::rules::needs`].
    attrs: u32,
    key: String,
}

impl<'a> Matcher<'a> {
    pub fn new(
        tree: &'a Tree<'a>,
        rules: &'a RuleSet,
        shadows: Option<&'a Shadows>,
        link: bool,
        scopes: Scopes,
        mut atoms: AtomCache,
        lists: Lists,
    ) -> Self {
        let shadows = shadows.filter(|_| tree.flat);
        if let Some(s) = shadows {
            s.caches(&mut atoms);
        }
        // AncestorHashes includes namespace URLs. Keep HTML in the filter
        // throughout so the common case needs no extra work on the stack.
        let mut bloom = Box::new(BloomFilter::new());
        bloom.insert_hash(namespace_hash(lean_dom::Namespace::Html.url()));
        Matcher {
            tree,
            rules,
            shadows,
            open: Vec::new(),
            link,
            conditions: &[],
            scopes,
            scope_roots: RootCache::default(),
            atoms,
            lists,
            caches: SelectorCaches::default(),
            bloom,
            hashes: Vec::new(),
            ranks: Default::default(),
            buckets: Vec::new(),
            blocks: Vec::new(),
            attrs: 0,
            key: String::new(),
        }
    }

    /// Enters an element. Returns a mark for [`close`](Self::close).
    #[inline]
    pub fn open(&mut self, id: NodeId) -> usize {
        let doc = self.tree.doc;
        let mark = self.hashes.len();
        if !doc.is_html_element(id) {
            let hash = namespace_hash(doc.namespace_uri(id).unwrap_or(""));
            self.bloom.insert_hash(hash);
            self.hashes.push(hash);
        }
        let names = doc
            .tag(id)
            .into_iter()
            .chain(doc.id(id))
            .chain(doc.classes(id).iter().copied());
        for name in names {
            let h = self.atoms.get(self.rules, doc, name).hash;
            self.bloom.insert_hash(h);
            self.hashes.push(h);
        }
        if self.tree.flat {
            self.open_in_flat_tree(id, mark);
        }
        mark
    }

    #[cold]
    fn open_in_flat_tree(&mut self, id: NodeId, mark: usize) {
        let root = self.root_of(id);
        self.open.push((id, mark, root));
    }

    /// The shadow root whose tree an element is in, if its ancestors in the
    /// flat tree are open.
    fn root_of(&self, id: NodeId) -> Option<NodeId> {
        let doc = self.tree.doc;
        let parent = doc.parent(id)?;
        if doc.is_shadow_root(parent) {
            return Some(parent);
        }
        match self.open.last() {
            Some(&(last, _, root)) if last == parent => root,
            // In a slot.
            _ => doc.containing_shadow_root(parent),
        }
    }

    #[inline]
    pub fn close(&mut self, mark: usize) {
        for h in self.hashes.drain(mark..) {
            self.bloom.remove_hash(h);
        }
        if self.tree.flat {
            while self.open.last().is_some_and(|o| o.1 >= mark) {
                self.open.pop();
            }
        }
    }

    /// Enters all ancestors of an element.
    fn open_ancestors(&mut self, id: NodeId) {
        let up = std::iter::successors(self.tree.parent(id), |&p| self.tree.parent(p));
        let path: Vec<NodeId> = up.collect();
        for p in path.iter().rev() {
            self.open(*p);
        }
    }

    /// Finds the blocks that apply to an element whose ancestors are open.
    pub fn find(&mut self, id: NodeId) -> Found {
        let doc = self.tree.doc;
        self.ranks.iter_mut().for_each(Vec::clear);
        self.attrs = crate::rules::state_bits(self.tree.states_of(id));
        // Cells also have what the table says.
        let mut others = matches!(doc.tag(id), Some(atoms::TD | atoms::TH));
        for a in doc.attrs(id) {
            let hash = self.atoms.get(self.rules, doc, a.name).hash;
            self.attrs |= crate::rules::attr_bit(hash);
            others |= !matches!(a.name, atoms::CLASS | atoms::ID);
        }
        match self.shadows {
            None => self.find_indexed::<false>(id, self.rules, None, None),
            Some(s) => self.find_in_flat_tree(id, s),
        }
        Found {
            element: self.number(0),
            pseudo: match self.ranks[1..].iter().all(Vec::is_empty) {
                true => [0; PSEUDOS],
                false => std::array::from_fn(|i| self.number(i + 1)),
            },
            attrs: others
                && (doc.attr(id, atoms::STYLE).is_some()
                    || hint_key(self.link, doc, id, &mut self.key)),
        }
    }

    /// Matches an element with the rules for the tree it is in. `inner` is
    /// the number of the cache of names for the rules of shadow trees.
    #[inline(always)]
    fn find_indexed<const FLAT: bool>(
        &mut self,
        id: NodeId,
        rules: &RuleSet,
        inner: Option<usize>,
        host: Option<NodeId>,
    ) {
        self.buckets.clear();
        let buckets = &mut self.buckets;
        let atoms = match inner {
            None => &mut self.atoms,
            Some(i) => &mut self.atoms.inner[i],
        };
        atoms.buckets(rules, self.tree.doc, id, |b| buckets.push(b));
        // Classes that differ only in case share a bucket in quirks mode.
        if self.tree.quirks() {
            self.buckets.sort_unstable();
            self.buckets.dedup();
        }
        let mut search = Search::<FLAT> {
            element: self.tree.element(id),
            bloom: &self.bloom,
            caches: &mut self.caches,
            mode: rules.mode,
            host: host.map(|h| self.tree.element::<true>(h).opaque()),
            is_host: false,
            attrs: self.attrs,
            context: if self.shadows.is_some() { OWN } else { 0 },
            conditions: self.conditions,
            scopes: &self.scopes,
            roots: &mut self.scope_roots,
            ranks: &mut self.ranks,
        };
        search.run(rules.for_any(self.attrs), &self.buckets, &rules.buckets);
        if !rules.backdrop.is_empty() && (self.tree.is_on_top(id) || is_text_control(self.tree.doc, id)) {
            search.run(&rules.backdrop, &[], &[]);
        }
    }

    /// Matches an element with rules of another tree, or as a part.
    fn find_apart(&mut self, id: NodeId, rules: &Vec<Rule>, host: Option<NodeId>, context: u16) {
        if rules.is_empty() {
            return;
        }
        let mut search = Search::<true> {
            element: self.tree.element(id),
            bloom: &self.bloom,
            caches: &mut self.caches,
            mode: self.rules.mode,
            host: host.map(|h| self.tree.element::<true>(h).opaque()),
            is_host: host == Some(id),
            attrs: self.attrs,
            context,
            conditions: self.conditions,
            scopes: &self.scopes,
            roots: &mut self.scope_roots,
            ranks: &mut self.ranks,
        };
        search.run(rules, &[], &[]);
    }

    #[inline(never)]
    fn find_in_flat_tree(&mut self, id: NodeId, shadows: &Shadows) {
        let doc = self.tree.doc;
        // The tree it is in.
        let root = self.root_of(id);
        let host = root.and_then(|r| doc.shadow_host(r));
        match root {
            None => self.find_indexed::<true>(id, self.rules, None, None),
            Some(root) => {
                self.find_indexed::<true>(id, &shadows.ua, Some(0), None);
                if let Some((slot, scope)) = shadows.scope(root) {
                    self.find_indexed::<true>(id, &scope.rules, Some(slot + 1), host);
                }
            }
        }
        // Its own shadow tree.
        let scope_of = |host: NodeId| shadows.scope(doc.shadow_root(host)?);
        if let Some((_, scope)) = scope_of(id) {
            self.find_apart(id, &scope.host, Some(id), 0);
        }
        // Those with the slots that show it.
        let mut shown = id;
        for i in 1..MAX_CONTEXTS {
            let Some(slot) = doc.assigned_slot(shown) else {
                break;
            };
            let Some(host) = doc.parent(shown) else { break };
            if let Some((_, scope)) = scope_of(host) {
                self.find_apart(id, &scope.slotted, Some(host), OWN - i);
            }
            shown = slot;
        }
        // Those that can see it as a part.
        let (Some(root), Some(mut at)) = (root, host) else {
            return;
        };
        if doc.part_names(id).next().is_none() {
            return;
        }
        if let Some((_, scope)) = shadows.scope(root) {
            self.find_apart(id, &scope.own_parts, host, OWN);
        }
        for i in 1..MAX_CONTEXTS {
            // `at` is a host in the tree whose turn it is.
            match doc.containing_shadow_root(at) {
                None => {
                    self.find_apart(id, &shadows.parts, None, OWN + i);
                    break;
                }
                Some(root) => {
                    let Some(host) = doc.shadow_host(root) else {
                        break;
                    };
                    if let Some((_, scope)) = shadows.scope(root) {
                        self.find_apart(id, &scope.parts, Some(host), OWN + i);
                    }
                    if doc.exported_parts(at).next().is_none() {
                        break;
                    }
                    at = host;
                }
            }
        }
    }

    fn number(&mut self, list: usize) -> u32 {
        let ranks = &mut self.ranks[list];
        if ranks.is_empty() {
            return 0;
        }
        ranks.sort_unstable();
        self.blocks.clear();
        let is_foreign = |r: &Rank| r.context().is_some_and(|c| c != OWN);
        if self.shadows.is_some() && ranks.iter().any(is_foreign) {
            let mut last = None;
            let mut own = false;
            for r in ranks.iter() {
                if let Some(context) = r.context().filter(|c| last != Some(*c)) {
                    if context >= OWN && !own {
                        self.blocks.push(OWN_CONTEXT);
                        own = true;
                    }
                    if context != OWN {
                        self.blocks.push(CONTEXT);
                    }
                    last = Some(context);
                }
                self.blocks.push(r.block());
            }
            if !own {
                self.blocks.push(OWN_CONTEXT);
            }
        } else {
            self.blocks.extend(ranks.iter().map(|r| r.block()));
        }
        // Several selectors of one rule may match; the strongest counts.
        // They are usually adjacent; a leftover duplicate is harmless.
        self.blocks.dedup();
        self.lists.number(&self.blocks)
    }
}

/// One element, and rules of one tree to match it with.
struct Search<'m, 'a, const FLAT: bool> {
    element: ElementRef<'a, FLAT>,
    bloom: &'m BloomFilter,
    caches: &'m mut SelectorCaches,
    mode: selectors::context::QuirksMode,
    /// The host of the tree the rules are from.
    host: Option<OpaqueElement>,
    /// The element is that host.
    is_host: bool,
    /// The attributes it has, as in [`crate::rules::needs`].
    attrs: u32,
    context: u16,
    conditions: &'m [bool],
    scopes: &'m [Within],
    roots: &'m mut RootCache,
    ranks: &'m mut [Vec<Rank>; 1 + PSEUDOS],
}

impl<const FLAT: bool> Search<'_, '_, FLAT> {
    /// Adds the ranks of those rules that match, of `first` and in some
    /// buckets. There is one copy of this, so that what it calls can be
    /// inlined.
    fn run(&mut self, first: &[Rule], buckets: &[u32], all: &[Vec<Rule>]) {
        for pseudo in [false, true] {
            let mode = if pseudo {
                MatchingMode::ForStatelessPseudoElement
            } else {
                MatchingMode::Normal
            };
            let mut cx = MatchingContext::new(
                mode,
                Some(self.bloom),
                self.caches,
                self.mode,
                NeedsSelectorFlags::No,
                MatchingForInvalidation::No,
            );
            cx.current_host = self.host;
            cx.featureless = self.is_host;
            let mut any_pseudo = false;
            let others = buckets.iter().map(|b| &all[*b as usize][..]);
            for rules in std::iter::once(first).chain(others) {
                for rule in rules {
                    if rule.pseudo.is_some() != pseudo {
                        any_pseudo = true;
                        continue;
                    }
                    if rule.needs & !self.attrs != 0 {
                        continue;
                    }
                    let mut rank = rule.rank;
                    let is_match = if rule.condition | rule.scope == 0 {
                        let hashes = Some(&rule.hashes);
                        matches_selector(&rule.selector, 0, hashes, self.element, &mut cx)
                    } else {
                        let all = (self.conditions, self.scopes, &mut *self.roots);
                        matches_if(all, rule, self.element, &mut rank, &mut cx)
                    };
                    if is_match {
                        // They have the same list.
                        if let Some(p @ (PseudoElement::Marker | PseudoElement::Placeholder)) =
                            &rule.pseudo
                        {
                            let ElementRef { tree, id } = self.element;
                            if is_text_control(tree.doc, id) != (*p == PseudoElement::Placeholder) {
                                continue;
                            }
                        }
                        let list = match &rule.pseudo {
                            None => 0,
                            Some(PseudoElement::Before) => 1,
                            Some(PseudoElement::After) => 2,
                            Some(PseudoElement::Backdrop) => 4,
                            Some(PseudoElement::FirstLetter) => 5,
                            Some(PseudoElement::FirstLine) => 6,
                            Some(PseudoElement::Scrollbar) => 7,
                            Some(PseudoElement::ScrollbarThumb) => 10,
                            Some(PseudoElement::ScrollbarTrack) => 11,
                            Some(PseudoElement::Marker | PseudoElement::Placeholder) => 3,
                            Some(p) if p.is_kept() => {
                                let ElementRef { tree, id } = self.element;
                                let Some(slot) = p.control_slot(tree.doc, id) else {
                                    continue;
                                };
                                8 + slot
                            }
                            Some(_) => 3,
                        };
                        self.ranks[list].push(match FLAT {
                            true => rank.within(self.context),
                            false => rank,
                        });
                    }
                }
            }
            if !any_pseudo {
                break;
            }
        }
    }
}

/// Matches a rule in an `@media` or `@scope`.
#[inline(never)]
fn matches_if<const FLAT: bool>(
    (conditions, scopes, roots): (&[bool], &[Within], &mut RootCache),
    rule: &Rule,
    element: ElementRef<FLAT>,
    rank: &mut Rank,
    cx: &mut MatchingContext<Selectors>,
) -> bool {
    if rule.condition != 0 && !conditions[rule.condition as usize] {
        return false;
    }
    if rule.scope == 0 {
        return matches_selector(&rule.selector, 0, Some(&rule.hashes), element, cx);
    }
    let hops = within::match_rule(scopes, roots, rule, element, cx);
    *rank = rank.near(hops.unwrap_or(0));
    hops.is_some()
}

// ----- several threads -----

/// Below this many nodes, starting threads costs more than it saves.
pub(crate) const MIN_NODES: usize = 12_000;
/// More threads gain little, because the cascade is sequential.
const MAX_THREADS: usize = 8;
/// Elements a thread matches before it gives work away again.
const DONATE_EVERY: u32 = 64;
/// Siblings kept when giving away the rest of a long list.
const KEEP: usize = 256;

/// `:has()` recurses once per tree level in `selectors`. Up to this depth any
/// thread's stack is enough.
pub(crate) const SAFE_HAS_DEPTH: usize = 512;
/// Up to this depth matching runs on threads with a larger stack; rules with
/// `:has()` do not apply in deeper trees.
pub(crate) const MAX_HAS_DEPTH: usize = 4096;
const LARGE_STACK: usize = 64 << 20;

/// The fields of a code in [`Matched::codes`].
const PSEUDO: u32 = 1 << 31;
const ATTRS: u32 = 1 << 30;
const WORKER_SHIFT: u32 = 27;
const LIST: u32 = (1 << WORKER_SHIFT) - 1;

/// How to match a document.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Plan {
    pub threads: usize,
    pub stack: Option<usize>,
}

impl Plan {
    /// `limit` is the number of threads; 0 chooses it.
    pub fn new(nodes: usize, limit: usize, has: bool, depth: impl FnOnce() -> usize) -> Plan {
        let threads = match limit {
            0 if nodes < MIN_NODES => 1,
            0 => std::thread::available_parallelism()
                .map_or(1, |n| n.get())
                .min(MAX_THREADS)
                .min(nodes / (MIN_NODES / 4)),
            n => n.min(MAX_THREADS),
        };
        Plan {
            threads,
            stack: (has && depth() > SAFE_HAS_DEPTH).then_some(LARGE_STACK),
        }
    }

    pub fn is_direct(&self) -> bool {
        self.threads <= 1 && self.stack.is_none()
    }
}

/// The outcome of matching a whole document.
pub(crate) struct Matched {
    /// By node index.
    codes: PageVec<u32>,
    lists: Vec<Vec<u32>>,
    /// Sorted by node index.
    pseudo: PageVec<(u32, [u32; PSEUDOS])>,
}

impl Matched {
    pub fn get(&self, id: NodeId) -> Found {
        let code = self.codes[id.index()];
        let list = &self.lists[((code & !(PSEUDO | ATTRS)) >> WORKER_SHIFT) as usize];
        let pseudo = if code & PSEUDO != 0 {
            let i = self
                .pseudo
                .binary_search_by_key(&(id.index() as u32), |p| p.0);
            i.map_or([0; PSEUDOS], |i| self.pseudo[i].1)
        } else {
            [0; PSEUDOS]
        };
        Found {
            element: list[(code & LIST) as usize],
            pseudo,
            attrs: code & ATTRS != 0,
        }
    }
}

/// A run of siblings with everything below them.
enum Task {
    /// From the first on and before the second.
    Light(NodeId, Option<NodeId>),
    /// In a flat tree.
    Some(Vec<NodeId>),
}

#[derive(Default)]
struct Queue {
    tasks: Vec<Task>,
    busy: usize,
}

struct Shared {
    queue: Mutex<Queue>,
    wake: Condvar,
    /// Idle threads minus queued tasks.
    wanted: AtomicIsize,
}

impl Shared {
    fn lock(&self) -> std::sync::MutexGuard<'_, Queue> {
        // A panic elsewhere is passed on when the threads are joined.
        self.queue.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn give(&self, task: Task) {
        self.lock().tasks.push(task);
        self.wanted.fetch_sub(1, Ordering::Relaxed);
        self.wake.notify_one();
    }

    /// Waits for work. `None` when everything is done.
    fn take(&self) -> Option<Task> {
        let mut q = self.lock();
        loop {
            if let Some(t) = q.tasks.pop() {
                self.wanted.fetch_add(1, Ordering::Relaxed);
                q.busy += 1;
                return Some(t);
            }
            if q.busy == 0 {
                self.wake.notify_all();
                return None;
            }
            self.wanted.fetch_add(1, Ordering::Relaxed);
            q = self.wake.wait(q).unwrap_or_else(PoisonError::into_inner);
            self.wanted.fetch_sub(1, Ordering::Relaxed);
        }
    }
}

/// Marks a task as finished, also if its thread panics.
struct Finish<'a>(&'a Shared);

impl Drop for Finish<'_> {
    fn drop(&mut self) {
        let mut q = self.0.lock();
        q.busy -= 1;
        if q.busy == 0 && q.tasks.is_empty() {
            self.0.wake.notify_all();
        }
    }
}

struct Worker<'a> {
    matcher: Matcher<'a>,
    shared: &'a Shared,
    /// Not in `shared`, whose cache lines change hands.
    codes: &'a [AtomicU32],
    number: u32,
    pseudo: PageVec<(u32, [u32; PSEUDOS])>,
    since: u32,
}

impl Worker<'_> {
    fn work(mut self) -> (Lists, PageVec<(u32, [u32; PSEUDOS])>) {
        while let Some(task) = self.shared.take() {
            let _finish = Finish(self.shared);
            self.run(task);
        }
        (self.matcher.lists, self.pseudo)
    }

    fn visit(&mut self, id: NodeId) {
        let f = self.matcher.find(id);
        let mut code = f.element | self.number << WORKER_SHIFT;
        if f.attrs {
            code |= ATTRS;
        }
        if f.pseudo != [0; PSEUDOS] {
            code |= PSEUDO;
            self.pseudo.push((id.index() as u32, f.pseudo));
        }
        self.codes[id.index()].store(code, Ordering::Relaxed);
    }

    fn run(&mut self, task: Task) {
        match task {
            Task::Light(first, end) => self.run_light(first, end),
            Task::Some(all) => self.run_flat(all),
        }
    }

    fn run_flat(&mut self, all: Vec<NodeId>) {
        let tree = self.matcher.tree;
        self.matcher.close(0);
        if let Some(&n) = all.first() {
            self.matcher.open_ancestors(n);
        }
        // What is left on each level, and the mark of the element it is in.
        let mut open = vec![(Kids::Some(all.into_iter()), 0)];
        while let Some((kids, mark)) = open.last_mut() {
            let Some(n) = kids.next(tree.doc) else {
                let mark = *mark;
                open.pop();
                if !open.is_empty() {
                    self.matcher.close(mark);
                }
                continue;
            };
            self.visit(n);
            self.since += 1;
            if self.since >= DONATE_EVERY && self.shared.wanted.load(Ordering::Relaxed) > 0 {
                self.since = 0;
                self.donate_flat(tree.doc, &mut open);
            }
            let mark = self.matcher.open(n);
            open.push((tree.kids(n), mark));
        }
    }

    /// Like [`donate`](Self::donate).
    fn donate_flat(&mut self, doc: &Document, open: &mut [(Kids, usize)]) {
        for (kids, _) in open {
            let mut rest = kids.clone();
            let some: Vec<NodeId> = std::iter::from_fn(|| rest.next(doc))
                .take(2 * KEEP)
                .collect();
            if some.is_empty() {
                continue;
            }
            // What comes after those looked at goes as well.
            let mut give = some[some.len() / 2..].to_vec();
            give.extend(std::iter::from_fn(|| rest.next(doc)));
            *kids = Kids::Some(some[..some.len() / 2].to_vec().into_iter());
            return self.shared.give(Task::Some(give));
        }
    }

    fn run_light(&mut self, first: NodeId, mut end: Option<NodeId>) {
        let doc = self.matcher.tree.doc;
        self.matcher.close(0);
        self.matcher.open_ancestors(first);
        // Open elements with their marks and where their siblings end.
        let mut open: Vec<(NodeId, usize, Option<NodeId>)> = Vec::new();
        let mut cur = first;
        loop {
            self.visit(cur);
            self.since += 1;
            if self.since >= DONATE_EVERY && self.shared.wanted.load(Ordering::Relaxed) > 0 {
                self.donate(doc, &mut open, cur, &mut end);
            }
            if let Some(child) = doc.first_element_child(cur) {
                let mark = self.matcher.open(cur);
                open.push((cur, mark, end));
                (cur, end) = (child, None);
                continue;
            }
            loop {
                if let Some(next) = doc.next_element_sibling(cur).filter(|n| Some(*n) != end) {
                    cur = next;
                    break;
                }
                let Some((node, mark, its_end)) = open.pop() else {
                    return;
                };
                self.matcher.close(mark);
                (cur, end) = (node, its_end);
            }
        }
    }

    /// Gives siblings that are still to do to an idle thread, preferably from
    /// high up in the tree.
    fn donate(
        &mut self,
        doc: &Document,
        open: &mut [(NodeId, usize, Option<NodeId>)],
        cur: NodeId,
        end: &mut Option<NodeId>,
    ) {
        self.since = 0;
        let levels = open.iter_mut().map(|(n, _, e)| (*n, e));
        for (node, end) in levels.chain([(cur, end)]) {
            let stop = *end;
            let rest = || {
                std::iter::successors(doc.next_element_sibling(node), |&n| {
                    doc.next_element_sibling(n)
                })
                .take_while(|n| Some(*n) != stop)
            };
            let count = rest().take(2 * KEEP).count();
            if let Some(first) = rest().nth(count / 2) {
                *end = Some(first);
                return self.shared.give(Task::Light(first, stop));
            }
        }
    }
}

/// Matches every element from the root on. Numbers refer to `lists`. `None` if
/// a larger stack is needed and no thread can be started.
#[allow(clippy::too_many_arguments)]
pub(crate) fn match_all(
    tree: &Tree,
    rules: &RuleSet,
    shadows: Option<&Shadows>,
    link: bool,
    scopes: &Scopes,
    root: NodeId,
    plan: Plan,
    lists: &mut Lists,
) -> Option<Matched> {
    let threads = plan.threads.clamp(1, MAX_THREADS);
    let mut codes = PageVec::<u32>::zeroed(tree.doc.node_capacity() + 1);
    let shared = Shared {
        queue: Mutex::new(Queue {
            tasks: vec![match tree.flat {
                false => Task::Light(root, None),
                true => Task::Some(vec![root]),
            }],
            busy: 0,
        }),
        wake: Condvar::new(),
        wanted: AtomicIsize::new(-1),
    };
    let shared_codes = codes.as_atomic();
    let worker = |number: usize| Worker {
        matcher: Matcher::new(
            tree,
            rules,
            shadows,
            link,
            scopes.clone(),
            AtomCache::default(),
            Lists::default(),
        ),
        shared: &shared,
        codes: shared_codes,
        number: number as u32,
        pseudo: PageVec::new(),
        since: 0,
    };
    let done = std::thread::scope(|scope| {
        // The caller's thread helps, unless its stack may be too small.
        let own = plan.stack.is_none();
        let handles: Vec<_> = (own as usize..threads)
            .map(|i| {
                let mut b = std::thread::Builder::new().name("style".into());
                if let Some(s) = plan.stack {
                    b = b.stack_size(s);
                }
                b.spawn_scoped(scope, lean_sys::same_job(move || worker(i).work()))
            })
            .collect();
        let started = handles.iter().any(Result::is_ok);
        let mut done = Vec::with_capacity(threads);
        if own {
            done.push((0, worker(0).work()));
        } else if !started {
            return None;
        }
        for (i, h) in handles.into_iter().enumerate() {
            // A thread that could not be started just does not help.
            if let Ok(h) = h {
                match h.join() {
                    Ok(r) => done.push((i + own as usize, r)),
                    Err(panic) => std::panic::resume_unwind(panic),
                }
            }
        }
        Some(done)
    })?;

    let mut out = Matched {
        codes,
        lists: vec![Vec::new(); threads],
        pseudo: PageVec::new(),
    };
    for (i, (own, pseudo)) in done {
        let numbers: Vec<u32> = own.lists.iter().map(|l| lists.adopt(l)).collect();
        out.pseudo.extend(
            pseudo
                .iter()
                .map(|&(n, p)| (n, p.map(|l| numbers[l as usize]))),
        );
        out.lists[i] = numbers;
    }
    out.pseudo.sort_unstable();
    Some(out)
}

impl Matched {
    /// Bytes held until the cascade is done.
    #[allow(dead_code)] // for measurements
    pub fn bytes(&self) -> usize {
        self.codes.bytes()
            + self.pseudo.bytes()
            + self.lists.iter().map(|l| l.capacity() * 4).sum::<usize>()
    }
}
