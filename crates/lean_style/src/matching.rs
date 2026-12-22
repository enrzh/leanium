//! Finding the rules that match each element, on one thread or several.
//!
//! The result per element is the number of a list of declaration blocks.
//! Elements with the same rules get the same number, so everything after this
//! step works on small integers. No `Rc` is touched here, which is what lets
//! several threads match while the cascade stays on one.

use std::mem::size_of;
use std::sync::atomic::{AtomicIsize, AtomicU32, Ordering};
use std::sync::{Arc, Condvar, Mutex, PoisonError};

use lean_dom::{Document, NodeId};
use selectors::bloom::BloomFilter;
use selectors::context::{
    MatchingContext, MatchingForInvalidation, MatchingMode, NeedsSelectorFlags, SelectorCaches,
};
use selectors::matching::matches_selector;

use crate::hints::hint_key;
use crate::rules::{AtomCache, FastMap, Rank, RuleSet};
use crate::selector::{PseudoElement, Tree};

/// Numbered lists of blocks in cascade order. Number 0 is the empty list.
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
    /// For `::before`, `::after` and `::marker`.
    pub pseudo: [u32; 3],
    /// The element has a `style` attribute or presentational hints.
    pub attrs: bool,
}

/// Matches elements against the rules, given their ancestors.
pub(crate) struct Matcher<'a> {
    tree: &'a Tree<'a>,
    rules: &'a RuleSet,
    /// Whether links have a hint, from `<body link>`.
    link: bool,
    pub atoms: AtomCache,
    pub lists: Lists,
    caches: SelectorCaches,
    /// Names of the open ancestors.
    bloom: Box<BloomFilter>,
    hashes: Vec<u32>,
    // Scratch space.
    ranks: [Vec<Rank>; 4],
    buckets: Vec<u32>,
    blocks: Vec<u32>,
    key: String,
}

impl<'a> Matcher<'a> {
    pub fn new(
        tree: &'a Tree<'a>,
        rules: &'a RuleSet,
        link: bool,
        atoms: AtomCache,
        lists: Lists,
    ) -> Self {
        Matcher {
            tree,
            rules,
            link,
            atoms,
            lists,
            caches: SelectorCaches::default(),
            bloom: Box::new(BloomFilter::new()),
            hashes: Vec::new(),
            ranks: Default::default(),
            buckets: Vec::new(),
            blocks: Vec::new(),
            key: String::new(),
        }
    }

    /// Enters an element. Returns a mark for [`close`](Self::close).
    #[inline]
    pub fn open(&mut self, id: NodeId) -> usize {
        let doc = self.tree.doc;
        let mark = self.hashes.len();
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
        mark
    }

    #[inline]
    pub fn close(&mut self, mark: usize) {
        for h in self.hashes.drain(mark..) {
            self.bloom.remove_hash(h);
        }
    }

    /// Enters all ancestors of an element.
    fn open_ancestors(&mut self, id: NodeId) {
        let mut next = self.tree.doc.parent_element(id);
        while let Some(p) = next {
            self.open(p);
            next = self.tree.doc.parent_element(p);
        }
    }

    /// Finds the blocks that apply to an element whose ancestors are open.
    pub fn find(&mut self, id: NodeId) -> Found {
        let doc = self.tree.doc;
        self.ranks.iter_mut().for_each(Vec::clear);
        self.buckets.clear();
        self.buckets.push(0);
        let buckets = &mut self.buckets;
        self.atoms.buckets(self.rules, doc, id, |b| buckets.push(b));
        // Classes that differ only in case share a bucket in quirks mode.
        if self.tree.quirks() {
            self.buckets.sort_unstable();
            self.buckets.dedup();
        }

        let element = self.tree.element(id);
        for pseudo in [false, true] {
            let mode = if pseudo {
                MatchingMode::ForStatelessPseudoElement
            } else {
                MatchingMode::Normal
            };
            let mut cx = MatchingContext::new(
                mode,
                Some(&*self.bloom),
                &mut self.caches,
                self.rules.mode,
                NeedsSelectorFlags::No,
                MatchingForInvalidation::No,
            );
            let mut any_pseudo = false;
            for &b in &self.buckets {
                for rule in &self.rules.buckets[b as usize] {
                    if rule.pseudo.is_some() != pseudo {
                        any_pseudo = true;
                        continue;
                    }
                    if matches_selector(&rule.selector, 0, Some(&rule.hashes), element, &mut cx) {
                        let list = match rule.pseudo {
                            None => 0,
                            Some(PseudoElement::Before) => 1,
                            Some(PseudoElement::After) => 2,
                            Some(_) => 3,
                        };
                        self.ranks[list].push(rule.rank);
                    }
                }
            }
            if !any_pseudo {
                break;
            }
        }
        Found {
            element: self.number(0),
            pseudo: [self.number(1), self.number(2), self.number(3)],
            attrs: doc.attr(id, lean_dom::atoms::STYLE).is_some()
                || hint_key(self.link, doc, id, &mut self.key),
        }
    }

    fn number(&mut self, list: usize) -> u32 {
        let ranks = &mut self.ranks[list];
        if ranks.is_empty() {
            return 0;
        }
        ranks.sort_unstable();
        self.blocks.clear();
        self.blocks.extend(ranks.iter().map(|r| r.block));
        // Several selectors of one rule may match; the strongest counts.
        // They are usually adjacent; a leftover duplicate is harmless.
        self.blocks.dedup();
        self.lists.number(&self.blocks)
    }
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
    codes: Vec<u32>,
    lists: Vec<Vec<u32>>,
    /// Sorted by node index.
    pseudo: Vec<(u32, [u32; 3])>,
}

impl Matched {
    pub fn get(&self, id: NodeId) -> Found {
        let code = self.codes[id.index()];
        let list = &self.lists[((code & !(PSEUDO | ATTRS)) >> WORKER_SHIFT) as usize];
        let pseudo = if code & PSEUDO != 0 {
            let i = self
                .pseudo
                .binary_search_by_key(&(id.index() as u32), |p| p.0);
            i.map_or([0; 3], |i| self.pseudo[i].1)
        } else {
            [0; 3]
        };
        Found {
            element: list[(code & LIST) as usize],
            pseudo,
            attrs: code & ATTRS != 0,
        }
    }
}

/// A run of siblings with everything below them.
struct Task {
    first: NodeId,
    end: Option<NodeId>,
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
    codes: Vec<AtomicU32>,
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
    number: u32,
    pseudo: Vec<(u32, [u32; 3])>,
    since: u32,
}

impl Worker<'_> {
    fn work(mut self) -> (Lists, Vec<(u32, [u32; 3])>) {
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
        if f.pseudo != [0; 3] {
            code |= PSEUDO;
            self.pseudo.push((id.index() as u32, f.pseudo));
        }
        self.shared.codes[id.index()].store(code, Ordering::Relaxed);
    }

    fn run(&mut self, task: Task) {
        let doc = self.matcher.tree.doc;
        self.matcher.close(0);
        self.matcher.open_ancestors(task.first);
        // Open elements with their marks and where their siblings end.
        let mut open: Vec<(NodeId, usize, Option<NodeId>)> = Vec::new();
        let mut cur = task.first;
        let mut end = task.end;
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
                return self.shared.give(Task { first, end: stop });
            }
        }
    }
}

/// Matches every element from the root on. Numbers refer to `lists`. `None` if
/// a larger stack is needed and no thread can be started.
pub(crate) fn match_all(
    tree: &Tree,
    rules: &RuleSet,
    link: bool,
    root: NodeId,
    plan: Plan,
    lists: &mut Lists,
) -> Option<Matched> {
    let threads = plan.threads.clamp(1, MAX_THREADS);
    let shared = Shared {
        queue: Mutex::new(Queue {
            tasks: vec![Task {
                first: root,
                end: None,
            }],
            busy: 0,
        }),
        wake: Condvar::new(),
        wanted: AtomicIsize::new(-1),
        codes: std::iter::repeat_with(|| AtomicU32::new(0))
            .take(tree.doc.node_capacity() + 1)
            .collect(),
    };
    let worker = |number: usize| Worker {
        matcher: Matcher::new(tree, rules, link, AtomCache::default(), Lists::default()),
        shared: &shared,
        number: number as u32,
        pseudo: Vec::new(),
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
                b.spawn_scoped(scope, move || worker(i).work())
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
        codes: shared
            .codes
            .into_iter()
            .map(AtomicU32::into_inner)
            .collect(),
        lists: vec![Vec::new(); threads],
        pseudo: Vec::new(),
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
        self.codes.capacity() * 4
            + self.pseudo.capacity() * size_of::<(u32, [u32; 3])>()
            + self.lists.iter().map(|l| l.capacity() * 4).sum::<usize>()
    }
}
