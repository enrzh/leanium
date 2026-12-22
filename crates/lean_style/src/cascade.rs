//! Matching, the cascade, and the resulting [`StyleMap`].
//!
//! The work per element is: look up candidate rules by id, class and tag,
//! match them, and look the list of matched declaration blocks up together
//! with the parent's style. Only a combination that was not seen before is
//! computed. Results are then reduced to shared groups and shared styles.

use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::hash::Hasher;
use std::mem::size_of;
use std::rc::Rc;

use lean_dom::{Atom, Document, NodeId};
use selectors::bloom::{BloomFilter, BLOOM_HASH_MASK};
use selectors::context::{
    MatchingContext, MatchingForInvalidation, MatchingMode, NeedsSelectorFlags, QuirksMode,
    SelectorCaches,
};
use selectors::matching::matches_selector;
use selectors::parser::{AncestorHashes, Combinator, Component, Selector};

use crate::collect::{collect_sheets, SheetSet};
use crate::declarations::{parse_style_attribute, Block, Decl, Late, Wide};
use crate::hints::HintContext;
use crate::parse::{is_monospace, Cx, Env};
use crate::properties::*;
use crate::selector::{hash_str, uses_has, PseudoElement, Selectors, Tree};
use crate::shorthands::{parse_property, Property, Shorthand};
use crate::stylesheet::{FontFace, Stylesheet};
use crate::values::*;
use crate::vars::{self, CustomProperties};
use crate::{ColorScheme, StyleContext};
use PropertyId as P;

/// Caches keyed by element data are dropped when they pass this many bytes.
const CACHE_BUDGET: usize = 4 << 20;
/// `:has()` is matched with one stack frame per level of the tree.
const MAX_HAS_DEPTH: usize = 512;
const NONE: u32 = u32::MAX;

// ----- output -----

/// Computed styles for a document's elements.
#[derive(Debug, Default)]
pub struct StyleMap {
    /// Per node index: an index into `styles`, or `NONE`.
    index: Vec<u32>,
    styles: Vec<Rc<ComputedStyle>>,
    /// Sorted by node index.
    pseudo: Vec<PseudoStyles>,
    font_faces: Vec<FontFace>,
    elements: usize,
}

#[derive(Clone, Copy, Debug)]
struct PseudoStyles {
    node: u32,
    before: u32,
    after: u32,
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
}

impl StyleMemory {
    /// Sum of all bytes.
    pub fn total(&self) -> usize {
        self.index_bytes
            + self.style_bytes
            + self.group_bytes
            + self.custom_bytes
            + self.other_bytes
    }
}

impl StyleMap {
    fn at(&self, index: u32) -> Option<&Rc<ComputedStyle>> {
        self.styles.get(index as usize)
    }

    /// The style of an element. `None` for other nodes, and for elements that
    /// were not in the document tree.
    pub fn get(&self, id: NodeId) -> Option<&Rc<ComputedStyle>> {
        self.at(self.style_index(id)?)
    }

    /// The position of the element's style in [`styles`](Self::styles). Equal
    /// indices mean equal styles.
    pub fn style_index(&self, id: NodeId) -> Option<u32> {
        self.index.get(id.index()).copied().filter(|&i| i != NONE)
    }

    fn pseudo(&self, id: NodeId) -> Option<&PseudoStyles> {
        let i = self
            .pseudo
            .binary_search_by_key(&(id.index() as u32), |p| p.node)
            .ok()?;
        self.pseudo.get(i)
    }

    /// The style of `::before`, if it generates content.
    pub fn before(&self, id: NodeId) -> Option<&Rc<ComputedStyle>> {
        self.at(self.pseudo(id)?.before)
    }

    /// The style of `::after`, if it generates content.
    pub fn after(&self, id: NodeId) -> Option<&Rc<ComputedStyle>> {
        self.at(self.pseudo(id)?.after)
    }

    /// Every distinct style.
    pub fn styles(&self) -> &[Rc<ComputedStyle>] {
        &self.styles
    }

    /// The `@font-face` rules in effect.
    pub fn font_faces(&self) -> &[FontFace] {
        &self.font_faces
    }

    /// Number of elements with a style.
    pub fn element_count(&self) -> usize {
        self.elements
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
            index_bytes: self.index.capacity() * 4,
            style_bytes: self.styles.capacity() * 8
                + self.styles.len() * (16 + size_of::<ComputedStyle>()),
            other_bytes: self.pseudo.capacity() * size_of::<PseudoStyles>()
                + self.font_faces.capacity() * size_of::<FontFace>(),
            ..Default::default()
        };
        for s in &self.styles {
            m.group_bytes += group(&mut seen, &s.text)
                + group(&mut seen, &s.layout)
                + group(&mut seen, &s.visual)
                + group(&mut seen, &s.rare);
        }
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

// ----- rules -----

/// Where a declaration comes from, weakest first.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
enum Origin {
    UserAgent,
    Hint,
    Author,
    Inline,
}

/// Orders matched blocks; the last one wins.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
struct Matched {
    origin: Origin,
    layer: u32,
    specificity: u32,
    order: u32,
    block: u32,
}

struct Rule {
    selector: Selector<Selectors>,
    hashes: AncestorHashes,
    pseudo: Option<PseudoElement>,
    rank: Matched,
}

/// Rules by the rightmost id, class or tag of their selector.
struct RuleIndex {
    /// Bucket 0 holds the rules without any of those.
    buckets: Vec<Vec<Rule>>,
    ids: HashMap<Box<str>, u32>,
    classes: HashMap<Box<str>, u32>,
    tags: HashMap<Box<str>, u32>,
    /// Ids and classes ignore case.
    quirks: bool,
    /// Per atom index: its hash and buckets, filled on first use.
    atoms: Vec<AtomInfo>,
}

#[derive(Clone, Copy, Default)]
struct AtomInfo {
    known: bool,
    hash: u32,
    id: u32,
    class: u32,
    tag: u32,
}

enum Key<'s> {
    Id(&'s str),
    Class(&'s str),
    Tag(&'s str),
    Any,
}

/// The most selective name in the compound that describes the element itself.
fn bucket_key(s: &Selector<Selectors>) -> Key<'_> {
    let mut iter = s.iter();
    let mut key = Key::Any;
    loop {
        for c in iter.by_ref() {
            key = match (c, key) {
                (Component::ID(n), _) => Key::Id(n.as_str()),
                (Component::Class(n), Key::Any | Key::Tag(_)) => Key::Class(n.as_str()),
                (Component::LocalName(n), Key::Any) => Key::Tag(n.lower_name.as_str()),
                (_, k) => k,
            };
        }
        // For `x::before` the element's compound follows the pseudo-element.
        match iter.next_sequence() {
            Some(Combinator::PseudoElement) => {}
            _ => return key,
        }
    }
}

/// Whether the document lacks a name that the selector needs somewhere.
fn cannot_match(s: &Selector<Selectors>, tree: &Tree) -> bool {
    let quirks = tree.quirks();
    s.iter_raw_match_order().any(|c| match c {
        Component::ID(n) | Component::Class(n) => !quirks && !tree.knows(n),
        Component::LocalName(n) => !tree.knows(&n.name) && !tree.knows(&n.lower_name),
        _ => false,
    })
}

impl RuleIndex {
    fn new(quirks: bool) -> Self {
        RuleIndex {
            buckets: vec![Vec::new()],
            ids: HashMap::new(),
            classes: HashMap::new(),
            tags: HashMap::new(),
            quirks,
            atoms: Vec::new(),
        }
    }

    fn insert(&mut self, rule: Rule) {
        let fold = |s: &str, fold: bool| -> Box<str> {
            if fold {
                s.to_ascii_lowercase().into()
            } else {
                s.into()
            }
        };
        let slot = match bucket_key(&rule.selector) {
            Key::Id(n) => self.ids.entry(fold(n, self.quirks)),
            Key::Class(n) => self.classes.entry(fold(n, self.quirks)),
            Key::Tag(n) => self.tags.entry(n.into()),
            Key::Any => return self.buckets[0].push(rule),
        };
        let next = self.buckets.len() as u32;
        let bucket = *slot.or_insert(next);
        if bucket == next {
            self.buckets.push(Vec::new());
        }
        self.buckets[bucket as usize].push(rule);
    }

    fn atom(&mut self, doc: &Document, atom: Atom) -> AtomInfo {
        let i = atom.index() as usize;
        if i >= self.atoms.len() {
            self.atoms.resize(i + 1, AtomInfo::default());
        }
        if !self.atoms[i].known {
            let s = doc.atom_str(atom);
            let lower = s.to_ascii_lowercase();
            let name = if self.quirks { &*lower } else { s };
            let find = |m: &HashMap<Box<str>, u32>, k: &str| m.get(k).copied().unwrap_or(0);
            self.atoms[i] = AtomInfo {
                known: true,
                hash: hash_str(s) & BLOOM_HASH_MASK,
                id: find(&self.ids, name),
                class: find(&self.classes, name),
                tag: find(&self.tags, &lower),
            };
        }
        self.atoms[i]
    }
}

// ----- entry points -----

/// Collects the document's style sheets and computes the style of every
/// element. Use [`collect_sheets`] and [`compute_styles_with`] to keep the
/// sheets for another run.
pub fn compute_styles(doc: &Document, cx: &StyleContext) -> StyleMap {
    compute_styles_with(doc, cx, &collect_sheets(doc, cx))
}

thread_local! {
    static UA_SHEETS: RefCell<Option<[Rc<Stylesheet>; 2]>> = const { RefCell::new(None) };
}

/// The built-in sheet and its quirks mode addition, parsed once per thread.
fn ua_sheets() -> [Rc<Stylesheet>; 2] {
    UA_SHEETS.with(|s| {
        s.borrow_mut()
            .get_or_insert_with(|| {
                [include_str!("ua.css"), include_str!("ua_quirks.css")].map(|css| {
                    Rc::new(Stylesheet::parse_env(
                        css,
                        Env {
                            base: None,
                            quirks: false,
                            ua: true,
                        },
                    ))
                })
            })
            .clone()
    })
}

/// Computes styles with sheets collected before.
pub fn compute_styles_with(doc: &Document, cx: &StyleContext, sheets: &SheetSet) -> StyleMap {
    let mut map = StyleMap {
        font_faces: sheets.font_faces(cx),
        ..Default::default()
    };
    let Some(root) = doc.document_element() else {
        return map;
    };
    let tree = Tree::new(doc);
    let mut styler = Styler::new(&tree, cx, sheets);
    styler.add_rules(sheets);
    map.index = vec![NONE; doc.node_capacity() + 1];
    styler.run(root, &mut map);
    let mut styles = styler.styles;
    styles.shrink_to_fit();
    map.styles = styles;
    map.pseudo.sort_unstable_by_key(|p| p.node);
    map.pseudo.shrink_to_fit();
    map
}

// ----- sharing -----

/// Finds an equal value that already exists.
struct Pool<T>(HashMap<u64, Vec<Rc<T>>>);

impl<T: Field + PartialEq> Pool<T> {
    fn intern(&mut self, rc: Rc<T>) -> Rc<T> {
        let mut h = std::collections::hash_map::DefaultHasher::new();
        rc.feed(&mut h);
        let same = self.0.entry(h.finish()).or_default();
        if let Some(old) = same.iter().find(|o| Rc::ptr_eq(o, &rc) || ***o == *rc) {
            return old.clone();
        }
        same.push(rc.clone());
        rc
    }
}

struct Pools {
    text: Pool<TextStyle>,
    layout: Pool<BoxStyle>,
    visual: Pool<VisualStyle>,
    rare: Pool<RareStyle>,
    custom: Pool<CustomProperties>,
    /// Group addresses to the style made of them.
    styles: HashMap<[usize; 5], u32>,
}

struct Styler<'a> {
    tree: &'a Tree<'a>,
    cx: &'a StyleContext<'a>,
    rules: RuleIndex,
    blocks: Vec<Rc<Block>>,
    /// `blocks` beyond this come from attributes and may be dropped.
    rule_blocks: usize,
    inline: HashMap<&'a str, u32>,
    hints: HashMap<Box<str>, u32>,
    hint_cx: HintContext,
    attr_env: Rc<Env>,
    /// Parent style and matched blocks to the resulting style.
    results: HashMap<Box<[u32]>, u32>,
    cache_bytes: usize,
    initial: ComputedStyle,
    root_font_size: f32,
    styles: Vec<Rc<ComputedStyle>>,
    pools: Pools,
}

impl<'a> Styler<'a> {
    fn new(tree: &'a Tree<'a>, cx: &'a StyleContext<'a>, sheets: &SheetSet) -> Self {
        let mut initial = ComputedStyle::default();
        let size = crate::parse::finite(cx.default_font_size).max(1.0);
        initial.set(&Value::FontSize(size));
        let attr_env = Rc::new(Env {
            base: sheets.base.clone(),
            quirks: tree.quirks(),
            ua: false,
        });
        let mut pools = Pools {
            text: Pool(HashMap::new()),
            layout: Pool(HashMap::new()),
            visual: Pool(HashMap::new()),
            rare: Pool(HashMap::new()),
            custom: Pool(HashMap::new()),
            styles: HashMap::new(),
        };
        pools.text.intern(initial.text.clone());
        pools.layout.intern(initial.layout.clone());
        pools.visual.intern(initial.visual.clone());
        pools.rare.intern(initial.rare.clone());
        Styler {
            tree,
            cx,
            rules: RuleIndex::new(tree.quirks()),
            blocks: Vec::new(),
            rule_blocks: 0,
            inline: HashMap::new(),
            hints: HashMap::new(),
            hint_cx: HintContext::new(tree.doc, attr_env.clone()),
            attr_env,
            results: HashMap::new(),
            cache_bytes: 0,
            root_font_size: size,
            initial,
            styles: Vec::new(),
            pools,
        }
    }

    fn add_rules(&mut self, sheets: &SheetSet) {
        let ua = ua_sheets();
        let ranks = sheets.layers.ranks();
        let top = ranks[0];
        let mut order = 0;
        self.add_sheet(&ua[0], Origin::UserAgent, &|_| top, &mut order);
        if self.tree.quirks() {
            self.add_sheet(&ua[1], Origin::UserAgent, &|_| top, &mut order);
        }
        for e in &sheets.entries {
            let layer = |l: u32| ranks[e.layers[l as usize] as usize];
            self.add_sheet(&e.sheet, Origin::Author, &layer, &mut order);
        }
        self.rule_blocks = self.blocks.len();
        if self
            .rules
            .buckets
            .iter()
            .flatten()
            .any(|r| uses_has(&r.selector))
            && tree_depth(self.tree.doc) > MAX_HAS_DEPTH
        {
            for b in &mut self.rules.buckets {
                b.retain(|r| !uses_has(&r.selector));
            }
        }
    }

    fn add_sheet(
        &mut self,
        sheet: &Stylesheet,
        origin: Origin,
        layer: &dyn Fn(u32) -> u32,
        order: &mut u32,
    ) {
        let active = sheet.active_conditions(self.cx);
        let quirks = self.quirks_mode();
        for rule in &sheet.rules {
            if !active[rule.condition as usize] {
                continue;
            }
            *order += 1;
            let mut block = NONE;
            for selector in rule.selectors.slice() {
                let pseudo = match selector.pseudo_element() {
                    Some(PseudoElement::Other) => continue,
                    p => p.copied(),
                };
                if cannot_match(selector, self.tree) {
                    continue;
                }
                if block == NONE {
                    block = self.blocks.len() as u32;
                    self.blocks.push(rule.block.clone());
                }
                self.rules.insert(Rule {
                    selector: selector.clone(),
                    hashes: AncestorHashes::new(selector, quirks),
                    pseudo,
                    rank: Matched {
                        origin,
                        layer: layer(rule.layer),
                        specificity: selector.specificity(),
                        order: *order,
                        block,
                    },
                });
            }
        }
    }

    fn quirks_mode(&self) -> QuirksMode {
        match self.tree.doc.quirks_mode() {
            lean_dom::QuirksMode::Quirks => QuirksMode::Quirks,
            lean_dom::QuirksMode::LimitedQuirks => QuirksMode::LimitedQuirks,
            lean_dom::QuirksMode::NoQuirks => QuirksMode::NoQuirks,
        }
    }

    /// Visits the tree in document order with an explicit stack.
    fn run(&mut self, root: NodeId, map: &mut StyleMap) {
        let doc = self.tree.doc;
        let mut bloom = Box::new(BloomFilter::new());
        let mut caches = SelectorCaches::default();
        // Open elements, their styles, and where their hashes start.
        let mut open: Vec<(NodeId, u32, usize)> = Vec::new();
        let mut hashes: Vec<u32> = Vec::new();
        let mut matched = Matches::default();
        let mut cur = root;
        loop {
            self.trim_caches();
            self.collect(cur, &bloom, &mut caches, &mut matched);
            let parent = open.last().map(|o| o.1);
            let style = self.style(parent, &matched.element, false);
            if parent.is_none() {
                self.root_font_size = self.styles[style as usize].text.font_size;
            }
            map.index[cur.index()] = style;
            map.elements += 1;
            if !(matched.before.is_empty() && matched.after.is_empty()) {
                let before = self.pseudo_style(style, &matched.before);
                let after = self.pseudo_style(style, &matched.after);
                if before != NONE || after != NONE {
                    map.pseudo.push(PseudoStyles {
                        node: cur.index() as u32,
                        before,
                        after,
                    });
                }
            }

            if let Some(child) = doc.first_element_child(cur) {
                open.push((cur, style, hashes.len()));
                let names = doc
                    .tag(cur)
                    .into_iter()
                    .chain(doc.id(cur))
                    .chain(doc.classes(cur).iter().copied());
                for name in names {
                    let h = self.rules.atom(doc, name).hash;
                    bloom.insert_hash(h);
                    hashes.push(h);
                }
                cur = child;
                continue;
            }
            loop {
                if open.is_empty() {
                    return;
                }
                if let Some(next) = doc.next_element_sibling(cur) {
                    cur = next;
                    break;
                }
                let Some((node, _, start)) = open.pop() else {
                    return;
                };
                for h in hashes.drain(start..) {
                    bloom.remove_hash(h);
                }
                cur = node;
            }
        }
    }

    fn trim_caches(&mut self) {
        if self.cache_bytes > CACHE_BUDGET {
            self.results = HashMap::new();
            self.inline = HashMap::new();
            self.hints = HashMap::new();
            self.blocks.truncate(self.rule_blocks);
            self.cache_bytes = 0;
        }
    }

    /// Finds the blocks that apply to an element, in cascade order.
    fn collect(
        &mut self,
        id: NodeId,
        bloom: &BloomFilter,
        caches: &mut SelectorCaches,
        out: &mut Matches,
    ) {
        let doc = self.tree.doc;
        out.element.clear();
        out.before.clear();
        out.after.clear();
        out.buckets.clear();
        out.buckets.push(0);
        let mut bucket = |b: u32| {
            if b != 0 {
                out.buckets.push(b)
            }
        };
        if let Some(t) = doc.tag(id) {
            bucket(self.rules.atom(doc, t).tag);
        }
        if let Some(i) = doc.id(id) {
            bucket(self.rules.atom(doc, i).id);
        }
        for &c in doc.classes(id) {
            bucket(self.rules.atom(doc, c).class);
        }
        // Classes that differ only in case share a bucket in quirks mode.
        if self.rules.quirks {
            out.buckets.sort_unstable();
            out.buckets.dedup();
        }

        let quirks = self.quirks_mode();
        let element = self.tree.element(id);
        for pseudo in [false, true] {
            let mode = if pseudo {
                MatchingMode::ForStatelessPseudoElement
            } else {
                MatchingMode::Normal
            };
            let mut cx = MatchingContext::new(
                mode,
                Some(bloom),
                caches,
                quirks,
                NeedsSelectorFlags::No,
                MatchingForInvalidation::No,
            );
            let mut any_pseudo = false;
            for &b in &out.buckets {
                for rule in &self.rules.buckets[b as usize] {
                    if rule.pseudo.is_some() != pseudo {
                        any_pseudo = true;
                        continue;
                    }
                    if matches_selector(&rule.selector, 0, Some(&rule.hashes), element, &mut cx) {
                        match rule.pseudo {
                            None => out.element.push(rule.rank),
                            Some(PseudoElement::Before) => out.before.push(rule.rank),
                            Some(_) => out.after.push(rule.rank),
                        }
                    }
                }
            }
            if !any_pseudo {
                break;
            }
        }

        let own = |origin, block| Matched {
            origin,
            layer: NONE,
            specificity: 0,
            order: 0,
            block,
        };
        if let Some(b) = self.hint_block(id, &mut out.key) {
            out.element.push(own(Origin::Hint, b));
        }
        if let Some(b) = self.inline_block(id) {
            out.element.push(own(Origin::Inline, b));
        }
        for list in [&mut out.element, &mut out.before, &mut out.after] {
            list.sort_unstable();
            // Several selectors of one rule may match; the strongest counts.
            // They are usually adjacent; a leftover duplicate is harmless.
            let mut i = 0;
            while i + 1 < list.len() {
                if list[i].block == list[i + 1].block {
                    list.remove(i);
                } else {
                    i += 1;
                }
            }
        }
    }

    fn hint_block(&mut self, id: NodeId, key: &mut String) -> Option<u32> {
        if !self.hint_cx.key(self.tree.doc, id, key) {
            return None;
        }
        if let Some(&b) = self.hints.get(key.as_str()) {
            return Some(b).filter(|b| *b != NONE);
        }
        let block = self.hint_cx.build(self.tree.doc, id);
        let b = self.add_attr_block(block, key.len());
        self.hints.insert(key.as_str().into(), b);
        Some(b).filter(|b| *b != NONE)
    }

    fn inline_block(&mut self, id: NodeId) -> Option<u32> {
        let text = self.tree.doc.attr(id, lean_dom::atoms::STYLE)?;
        if let Some(&b) = self.inline.get(text) {
            return Some(b).filter(|b| *b != NONE);
        }
        let block = parse_style_attribute(text, &self.attr_env);
        let b = self.add_attr_block(block, 0);
        self.inline.insert(text, b);
        Some(b).filter(|b| *b != NONE)
    }

    fn add_attr_block(&mut self, block: Block, key: usize) -> u32 {
        let decls = block.normal().len() + block.important().len();
        self.cache_bytes += 64 + key + decls * size_of::<Decl>();
        if block.is_empty() {
            return NONE;
        }
        self.blocks.push(Rc::new(block));
        self.blocks.len() as u32 - 1
    }

    fn pseudo_style(&mut self, element: u32, matched: &[Matched]) -> u32 {
        if matched.is_empty() {
            return NONE;
        }
        let i = self.style(Some(element), matched, true);
        match self.styles[i as usize].rare.content {
            Content::Items(_) => i,
            _ => NONE,
        }
    }

    /// The style for a parent style and matched blocks.
    fn style(&mut self, parent: Option<u32>, matched: &[Matched], pseudo: bool) -> u32 {
        let key: Vec<u32> = [parent.unwrap_or(NONE), pseudo as u32]
            .into_iter()
            .chain(matched.iter().map(|m| m.block))
            .collect();
        if let Some(&i) = self.results.get(&key[..]) {
            return i;
        }
        let style = self.compute(parent, matched);
        let i = self.intern(style);
        self.cache_bytes += 48 + key.len() * 4;
        self.results.insert(key.into(), i);
        i
    }

    fn intern(&mut self, s: ComputedStyle) -> u32 {
        let p = &mut self.pools;
        let s = ComputedStyle {
            text: p.text.intern(s.text),
            layout: p.layout.intern(s.layout),
            visual: p.visual.intern(s.visual),
            rare: p.rare.intern(s.rare),
            custom: s.custom.map(|c| p.custom.intern(c)),
        };
        let key = [
            Rc::as_ptr(&s.text) as usize,
            Rc::as_ptr(&s.layout) as usize,
            Rc::as_ptr(&s.visual) as usize,
            Rc::as_ptr(&s.rare) as usize,
            s.custom.as_ref().map_or(0, |c| Rc::as_ptr(c) as usize),
        ];
        let styles = &mut self.styles;
        *p.styles.entry(key).or_insert_with(|| {
            styles.push(Rc::new(s));
            styles.len() as u32 - 1
        })
    }

    // ----- the cascade -----

    fn compute(&self, parent: Option<u32>, matched: &[Matched]) -> ComputedStyle {
        let parent_style = parent.map_or(&self.initial, |i| &*self.styles[i as usize]);
        let mut cascade = Cascade {
            styler: self,
            matched,
            winners: [None; PROPERTY_COUNT],
            touched: Vec::new(),
            custom: HashMap::new(),
        };
        cascade.run();
        let vars = if cascade.custom.is_empty() {
            parent_style.custom.clone()
        } else {
            vars::resolve(parent_style.custom.as_ref(), &cascade.custom)
        };
        let mut style = ComputedStyle {
            text: parent_style.text.clone(),
            custom: vars,
            ..self.initial.clone()
        };
        let is_root = parent.is_none();

        // The family decides which default size keywords refer to, and the
        // size must be known before other relative lengths.
        let mut font = Resolver::new(&cascade, parent_style, &style.custom, is_root);
        font.apply(P::FontFamily, &mut style);
        let mono = is_monospace(&style.text.font_family);
        let parent_text = &*parent_style.text;
        let parent_mono = is_monospace(&parent_text.font_family);
        const MONO: f32 = 13.0 / 16.0;
        let mut inherited = parent_text.font_size;
        if parent_text.size_from_keyword && mono != parent_mono {
            inherited *= if mono { MONO } else { 1.0 / MONO };
        }
        font.values.em = inherited;
        font.values.medium *= if mono { MONO } else { 1.0 };
        font.late.clear();
        font.values.size_keyword.set(false);
        font.values.size_relative.set(false);
        let (size, keyword) = match font.settle(P::FontSize) {
            None | Some(Settled::Inherit) => (inherited, parent_text.size_from_keyword),
            Some(Settled::Initial) => (font.values.medium, true),
            Some(Settled::Value(Value::FontSize(v))) => {
                let relative = font.values.size_relative.get() && parent_text.size_from_keyword;
                (v, font.values.size_keyword.get() || relative)
            }
            Some(Settled::Value(_)) => (inherited, false),
        };
        style.set(&Value::FontSize(size));
        style.set(&Value::SizeFromKeyword(keyword));

        let mut rest = Resolver::new(&cascade, parent_style, &style.custom, is_root);
        rest.values.em = size;
        if is_root {
            rest.values.rem = size;
        }
        for &id in &cascade.touched {
            match id {
                P::FontFamily | P::FontSize | P::SizeFromKeyword => {}
                // The `font` shorthand is relative to the parent as a whole.
                _ if cascade.is_font_shorthand(id) => font.apply(id, &mut style),
                _ => rest.apply(id, &mut style),
            }
        }
        cascade.fix_line_widths(&mut style);
        adjust(&mut style, is_root, parent_style);
        style
    }
}

/// Reused buffers of [`Styler::collect`].
#[derive(Default)]
struct Matches {
    element: Vec<Matched>,
    before: Vec<Matched>,
    after: Vec<Matched>,
    buckets: Vec<u32>,
    key: String,
}

const PROPERTY_COUNT: usize = PropertyId::ALL.len();

/// The winning declarations for one element.
struct Cascade<'s, 'a> {
    styler: &'s Styler<'a>,
    matched: &'s [Matched],
    /// By property: which match won, and its declaration.
    winners: [Option<(Matched, &'s Decl)>; PROPERTY_COUNT],
    touched: Vec<PropertyId>,
    custom: HashMap<&'s str, &'s vars::CustomValue>,
}

fn decl_id(d: &Decl) -> Option<PropertyId> {
    match d {
        Decl::Value(v) => Some(v.id()),
        Decl::Wide(id, _) | Decl::Late(id, _) => Some(*id),
        Decl::Custom(_) => None,
    }
}

impl<'s> Cascade<'s, '_> {
    fn block(&self, m: &Matched) -> &'s Block {
        &self.styler.blocks[m.block as usize]
    }

    fn run(&mut self) {
        for m in self.matched {
            self.take(m, self.block(m).normal());
        }
        let mut important: Vec<Matched> = self
            .matched
            .iter()
            .filter(|m| !self.block(m).important().is_empty())
            .copied()
            .collect();
        // Importance reverses the order of origins and layers.
        important.sort_by_key(|m| {
            let origin = match m.origin {
                Origin::Hint | Origin::Author => 0,
                Origin::Inline => 1,
                Origin::UserAgent => 2,
            };
            (origin, u32::MAX - m.layer)
        });
        for m in &important {
            self.take(m, self.block(m).important());
        }
    }

    fn take(&mut self, m: &Matched, decls: &'s [Decl]) {
        for d in decls {
            match decl_id(d) {
                Some(id) => {
                    if self.winners[id as usize].replace((*m, d)).is_none() {
                        self.touched.push(id);
                    }
                }
                None => {
                    if let Decl::Custom(c) = d {
                        self.custom.insert(&c.0, &c.1);
                    }
                }
            }
        }
    }

    /// The strongest normal declaration among weaker matches.
    fn rollback(
        &self,
        id: PropertyId,
        keep: impl Fn(&Matched) -> bool,
    ) -> Option<(Matched, &'s Decl)> {
        self.matched.iter().rev().filter(|m| keep(m)).find_map(|m| {
            let d = self
                .block(m)
                .normal()
                .iter()
                .rev()
                .find(|d| decl_id(d) == Some(id))?;
            Some((*m, d))
        })
    }

    fn is_font_shorthand(&self, id: PropertyId) -> bool {
        matches!(self.winners[id as usize],
            Some((_, Decl::Late(_, l))) if l.property == Property::Short(Shorthand::Font))
    }

    /// Line widths are 0 without a line. The initial width is `medium`, but
    /// the groups store the used 0, so a line without a width gets it here.
    fn fix_line_widths(&self, s: &mut ComputedStyle) {
        let v = &*s.visual;
        let sides = [
            (P::BorderTopWidth, v.border_top_width, v.border_top_style),
            (
                P::BorderRightWidth,
                v.border_right_width,
                v.border_right_style,
            ),
            (
                P::BorderBottomWidth,
                v.border_bottom_width,
                v.border_bottom_style,
            ),
            (P::BorderLeftWidth, v.border_left_width, v.border_left_style),
            (P::OutlineWidth, s.rare.outline_width, s.rare.outline_style),
        ];
        for (id, width, line) in sides {
            let unset = match self.winners[id as usize] {
                None => true,
                Some((_, Decl::Wide(_, w))) => *w != Wide::Inherit,
                _ => false,
            };
            let used = match line {
                BorderStyle::None | BorderStyle::Hidden => 0.0,
                _ if unset && width == 0.0 => 3.0,
                _ => width,
            };
            if used != width {
                s.set(&match id {
                    P::BorderTopWidth => Value::BorderTopWidth(used),
                    P::BorderRightWidth => Value::BorderRightWidth(used),
                    P::BorderBottomWidth => Value::BorderBottomWidth(used),
                    P::BorderLeftWidth => Value::BorderLeftWidth(used),
                    _ => Value::OutlineWidth(used),
                });
            }
        }
    }
}

enum Settled {
    Value(Value),
    Inherit,
    Initial,
}

/// The outcome of parsing a [`Late`] declaration for this element.
enum LateResult {
    Values(Vec<Value>),
    Wide(Wide),
    Invalid,
}

/// Turns winning declarations into values in one length context.
struct Resolver<'c, 's, 'a> {
    cascade: &'c Cascade<'s, 'a>,
    parent: &'c ComputedStyle,
    vars: Option<Rc<CustomProperties>>,
    values: Cx<'c>,
    /// Results by declaration, since a shorthand is asked once per longhand.
    late: Vec<(*const Late, LateResult)>,
}

impl<'c, 's, 'a> Resolver<'c, 's, 'a> {
    fn new(
        cascade: &'c Cascade<'s, 'a>,
        parent: &'c ComputedStyle,
        vars: &Option<Rc<CustomProperties>>,
        is_root: bool,
    ) -> Self {
        let styler = cascade.styler;
        let medium = styler.initial.text.font_size;
        let values = Cx {
            em: parent.text.font_size,
            rem: if is_root {
                medium
            } else {
                styler.root_font_size
            },
            viewport: styler.cx.viewport,
            medium,
            dark: styler.cx.color_scheme == ColorScheme::Dark,
            ..Cx::probe(&styler.attr_env, &parent.text)
        };
        Resolver {
            cascade,
            parent,
            vars: vars.clone(),
            values,
            late: Vec::new(),
        }
    }

    fn apply(&mut self, id: PropertyId, style: &mut ComputedStyle) {
        match self.settle(id) {
            None => {}
            Some(Settled::Value(v)) => style.set(&v),
            Some(Settled::Inherit) => style.copy(id, self.parent),
            Some(Settled::Initial) => style.copy(id, &self.cascade.styler.initial),
        }
    }

    /// The value of a property, or `None` if nothing was declared.
    fn settle(&mut self, id: PropertyId) -> Option<Settled> {
        let unset = if id.inherited() {
            Settled::Inherit
        } else {
            Settled::Initial
        };
        let mut winner = self.cascade.winners[id as usize]?;
        // Each round moves to a strictly weaker match.
        loop {
            let (m, decl) = winner;
            let wide = match decl {
                Decl::Value(v) => return Some(Settled::Value(v.clone())),
                Decl::Wide(_, w) => *w,
                Decl::Late(_, late) => match self.parse_late(late) {
                    LateResult::Values(v) => {
                        return Some(match v.iter().find(|v| v.id() == id) {
                            Some(v) => Settled::Value(v.clone()),
                            None => unset,
                        })
                    }
                    LateResult::Wide(w) => *w,
                    LateResult::Invalid => return Some(unset),
                },
                Decl::Custom(_) => return None,
            };
            let next = match wide {
                Wide::Initial => return Some(Settled::Initial),
                Wide::Inherit => return Some(Settled::Inherit),
                Wide::Unset => return Some(unset),
                Wide::Revert if m.origin == Origin::UserAgent => return Some(unset),
                Wide::Revert => self.cascade.rollback(id, |o| o.origin == Origin::UserAgent),
                Wide::RevertLayer => self
                    .cascade
                    .rollback(id, |o| (o.origin, o.layer) < (m.origin, m.layer)),
            };
            match next {
                Some(w) => winner = w,
                None => return Some(unset),
            }
        }
    }

    fn parse_late(&mut self, late: &Rc<Late>) -> &LateResult {
        let key = Rc::as_ptr(late);
        let i = match self.late.iter().position(|l| l.0 == key) {
            Some(i) => i,
            None => {
                let r = self.evaluate(late);
                self.late.push((key, r));
                self.late.len() - 1
            }
        };
        &self.late[i].1
    }

    fn evaluate(&self, late: &Late) -> LateResult {
        let replaced;
        let mut text = &*late.text;
        if late.has_var {
            let vars = self.vars.as_ref();
            match vars::substitute(text, &mut |n| vars.and_then(|v| v.get(n)).cloned()) {
                Some(s) => replaced = s,
                None => return LateResult::Invalid,
            }
            text = replaced.trim();
            if let Some(w) = Wide::from_keyword(text) {
                return LateResult::Wide(w);
            }
        }
        let cx = Cx {
            env: &late.env,
            dependent: Default::default(),
            ..self.values.with_em(self.values.em)
        };
        let mut values = Vec::new();
        let result = parse_property(late.property, text, &cx, &mut values);
        // Remember how a font size was obtained.
        if cx.size_keyword.get() {
            self.values.size_keyword.set(true);
        }
        if cx.size_relative.get() {
            self.values.size_relative.set(true);
        }
        match result {
            Ok(()) => LateResult::Values(values),
            Err(_) => LateResult::Invalid,
        }
    }
}

/// Fixes combinations that CSS computes to something else.
fn adjust(s: &mut ComputedStyle, is_root: bool, parent: &ComputedStyle) {
    let l = &*s.layout;
    let out_of_flow = matches!(l.position, Position::Absolute | Position::Fixed);
    if out_of_flow && l.float != Float::None {
        s.set(&Value::Float(Float::None));
    }
    let l = &*s.layout;
    let blockify = is_root
        || out_of_flow
        || l.float != Float::None
        || parent.layout.display.blockifies_children();
    let display = match l.display {
        // The root cannot be removed from the box tree by `contents`.
        Display::Contents if is_root => Display::Block,
        d if blockify => d.blockified(),
        d => d,
    };
    if display != l.display {
        s.set(&Value::Display(display));
    }
    // `visible` and `clip` cannot be combined with a scrolling axis.
    let (x, y) = (s.layout.overflow_x, s.layout.overflow_y);
    let scrolls = |o| !matches!(o, Overflow::Visible | Overflow::Clip);
    let fixed = |o| match o {
        Overflow::Visible => Overflow::Auto,
        Overflow::Clip => Overflow::Hidden,
        o => o,
    };
    if scrolls(x) != scrolls(y) {
        s.set(&Value::OverflowX(fixed(x)));
        s.set(&Value::OverflowY(fixed(y)));
    }
}

fn tree_depth(doc: &Document) -> usize {
    let mut max = 0;
    let mut depth = 0;
    let mut cur = doc.root();
    loop {
        if let Some(c) = doc.first_element_child(cur) {
            depth += 1;
            max = max.max(depth);
            cur = c;
            continue;
        }
        loop {
            if cur == doc.root() {
                return max;
            }
            if let Some(n) = doc.next_element_sibling(cur) {
                cur = n;
                break;
            }
            let Some(p) = doc.parent(cur) else { return max };
            cur = p;
            depth -= 1;
        }
    }
}
