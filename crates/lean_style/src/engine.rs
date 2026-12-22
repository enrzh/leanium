//! Running the cascade over a document.
//!
//! The work per element is: look up candidate rules by id, class and tag,
//! match them, and look the list of matched declaration blocks up together
//! with the parent's style. Only a combination that was not seen before is
//! computed. Results are then reduced to shared groups and shared styles.

use std::cell::RefCell;
use std::collections::HashMap;
use std::hash::{Hash, Hasher};
use std::mem::{size_of, take};
use std::rc::{Rc, Weak};

use lean_dom::{Document, NodeId};
use selectors::parser::AncestorHashes;
use url::Url;

use crate::collect::{collect_sheets, SheetSet};
use crate::containers::{Containers, Questions};
use crate::declarations::{parse_style_attribute, Block, Decl};
use crate::hints::{hint_key, HintContext};
use crate::invalidate::Deps;
use crate::map::{Bits, PseudoStyles, StyleMap, NONE};
use crate::matching::{match_all, Found, Lists, Matched, Matcher, Plan, MAX_HAS_DEPTH};
use crate::parse::Env;
use crate::properties::*;
use crate::rules::{AtomCache, FastMap, Mix, Origin, Rank, Rule, RuleSet};
use crate::selector::{PseudoElement, Tree};
use crate::slots::Slots;
use crate::stylesheet::Stylesheet;
use crate::values::*;
use crate::vars::{CustomProperties, Names, NamesUsed, Registry};
use crate::{ColorScheme, MediaType, StyleContext};

/// Caches keyed by element data are dropped when they pass this many bytes.
const CACHE_BUDGET: usize = 4 << 20;
/// The same between restyles, when most of it will not be asked for again.
pub(crate) const IDLE_BUDGET: usize = 512 << 10;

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
///
/// Large documents are matched on several threads (see
/// [`StyleContext::threads`]); the result does not depend on that.
pub fn compute_styles_with(doc: &Document, cx: &StyleContext, sheets: &SheetSet) -> StyleMap {
    compute_in(doc, cx, sheets, Containers::default()).0
}

/// Computes styles with what is known about containers. Also returns what the
/// sheets ask them.
pub(crate) fn compute_in(
    doc: &Document,
    cx: &StyleContext,
    sheets: &SheetSet,
    containers: Containers,
) -> (StyleMap, Questions) {
    let mut map = StyleMap {
        font_faces: sheets.font_faces(cx),
        basis: Basis::new(doc, cx, sheets),
        ..Default::default()
    };
    for e in &sheets.entries {
        map.dropped.merge(&e.sheet.dropped);
    }
    let Some(root) = doc.document_element() else {
        map.containers = containers;
        return (map, Questions::default());
    };
    let tree = Tree::new(doc, cx.states);
    let mut engine = Engine::new(&tree, cx, sheets, false);
    engine.styler.containers = containers;
    map.index.resize(doc.node_capacity() + 1, NONE);
    map.root = Some(root);
    map.link = engine.styler.hint_cx.link;
    engine.run(&tree, cx, root, &mut map);
    map.styles = take(&mut engine.styler.styles);
    map.styles.shrink_to_fit();
    map.explicit = take(&mut engine.styler.explicit);
    map.names = take(&mut engine.styler.names);
    map.names.shrink_to_fit();
    map.containers = take(&mut engine.styler.containers);
    map.pseudo.sort_unstable_by_key(|p| p.node);
    map.pseudo.shrink_to_fit();
    (map, engine.styler.questions)
}

/// The inputs a map was computed from, apart from the document's content. If
/// they change, everything has to be styled again.
#[derive(Default)]
pub(crate) struct Basis {
    /// Weak, so that a map does not keep replaced sheets alive. The addresses
    /// stay taken as long as this exists, so equal means the same sheet.
    sheets: Vec<Weak<Stylesheet>>,
    base: Option<Rc<Url>>,
    /// Hash of the layer order and the plain settings.
    settings: u64,
}

impl PartialEq for Basis {
    fn eq(&self, other: &Self) -> bool {
        self.settings == other.settings
            && self.base == other.base
            && self.sheets.len() == other.sheets.len()
            && self
                .sheets
                .iter()
                .zip(&other.sheets)
                .all(|(a, b)| a.ptr_eq(b))
    }
}

impl Basis {
    pub fn new(doc: &Document, cx: &StyleContext, sheets: &SheetSet) -> Self {
        let mut h = std::collections::hash_map::DefaultHasher::new();
        sheets.layers.ranks().hash(&mut h);
        for e in &sheets.entries {
            e.layers.hash(&mut h);
        }
        for v in [
            cx.viewport.0,
            cx.viewport.1,
            cx.device_pixel_ratio,
            cx.default_font_size,
        ] {
            v.to_bits().hash(&mut h);
        }
        (cx.color_scheme == ColorScheme::Dark).hash(&mut h);
        (cx.media == MediaType::Print).hash(&mut h);
        cx.skip_hidden.hash(&mut h);
        cx.states.is_some().hash(&mut h);
        doc.quirks_mode().hash(&mut h);
        Basis {
            sheets: sheets
                .entries
                .iter()
                .map(|e| Rc::downgrade(&e.sheet))
                .collect(),
            base: sheets.base.clone(),
            settings: h.finish(),
        }
    }

    pub fn same_sheets(&self, other: &Self) -> bool {
        let pairs = self.sheets.iter().zip(&other.sheets);
        self.sheets.len() == other.sheets.len() && pairs.into_iter().all(|(a, b)| a.ptr_eq(b))
    }

    pub fn bytes(&self) -> usize {
        self.sheets.capacity() * size_of::<Weak<Stylesheet>>()
    }
}

// ----- the engine -----

/// The rules of a document with everything needed to apply them.
pub(crate) struct Engine {
    pub rules: RuleSet,
    pub atoms: AtomCache,
    pub lists: Lists,
    /// For restyling only.
    pub deps: Deps,
    pub styler: Styler,
    /// The tree is so deep that `:has()` needs a larger stack.
    pub deep: bool,
}

impl Engine {
    /// With `keep`, also keeps rules that the document cannot match yet, and
    /// works out what they depend on.
    pub fn new(tree: &Tree, cx: &StyleContext, sheets: &SheetSet, keep: bool) -> Self {
        let mut engine = Engine {
            rules: RuleSet::new(tree),
            atoms: AtomCache::default(),
            lists: Lists::default(),
            deps: Deps::default(),
            styler: Styler::new(tree, cx, sheets),
            deep: false,
        };
        let ua = ua_sheets();
        let ranks = sheets.layers.ranks();
        let top = ranks[0];
        let only = (!keep).then_some(tree);
        let mut order = 0;
        engine.add_sheet(&ua[0], cx, only, Origin::UserAgent, &|_| top, &mut order);
        if tree.quirks() {
            engine.add_sheet(&ua[1], cx, only, Origin::UserAgent, &|_| top, &mut order);
        }
        for e in &sheets.entries {
            let layer = |l: u32| ranks[e.layers[l as usize] as usize];
            engine.add_sheet(&e.sheet, cx, only, Origin::Author, &layer, &mut order);
        }
        engine.styler.register_initial();
        engine.styler.rule_blocks = engine.styler.blocks.len();
        if engine.rules.has_has && tree_depth(tree.doc) > MAX_HAS_DEPTH {
            engine.rules.drop_has();
            engine.deep = true;
        }
        if keep {
            engine.deps = Deps::new(&mut engine.rules);
        }
        engine
    }

    /// An engine that goes on from the styles of a map.
    pub fn resume(tree: &Tree, cx: &StyleContext, sheets: &SheetSet, map: &mut StyleMap) -> Self {
        let mut engine = Engine::new(tree, cx, sheets, true);
        engine.deep |= !Plan::new(0, 1, engine.rules.has_has, || tree_depth(tree.doc)).is_direct();
        engine.styler.adopt(&mut map.styles);
        engine.styler.live_styles = map.styles.len();
        if let Some(root) = map.root.and_then(|r| map.style_index(r)) {
            engine.styler.root_font_size = map.styles[root as usize].text.font_size;
        }
        if let Some(root) = map.root.filter(|_| tree.quirks()) {
            let bodies = tree.doc.children(root);
            let last = bodies
                .filter(|n| tree.doc.tag(*n) == Some(lean_dom::atoms::BODY))
                .last();
            let style = last.and_then(|b| map.get(b));
            engine.styler.body_color = style.map(|s| s.text.color);
        }
        engine
    }

    fn add_sheet(
        &mut self,
        sheet: &Stylesheet,
        cx: &StyleContext,
        only: Option<&Tree>,
        origin: Origin,
        layer: &dyn Fn(u32) -> u32,
        order: &mut u32,
    ) {
        let active = sheet.active_conditions(cx);
        for (condition, p) in &sheet.properties {
            if active[*condition as usize] {
                self.styler.registry.insert(p.name.clone(), p.clone());
            }
        }
        // Also those that are not active, so that the numbers stay the same.
        for q in sheet.rules.iter().filter_map(|r| r.block.query.as_ref()) {
            self.styler.questions.add(q);
        }
        for rule in &sheet.rules {
            if !active[rule.condition as usize] {
                continue;
            }
            *order += 1;
            let layer = layer(rule.layer);
            let block = self.styler.blocks.len() as u32;
            let mut used = false;
            for selector in rule.selectors.slice() {
                let pseudo = match selector.pseudo_element() {
                    Some(PseudoElement::Other) => continue,
                    p => p.copied(),
                };
                let rule = Rule {
                    selector: selector.clone(),
                    hashes: AncestorHashes::new(selector, self.rules.mode),
                    pseudo,
                    rank: Rank {
                        origin,
                        layer,
                        specificity: selector.specificity(),
                        order: *order,
                        block,
                    },
                };
                used |= self.rules.insert(rule, only);
            }
            if used {
                self.styler.blocks.push((origin, layer, rule.block.clone()));
            }
        }
    }

    /// Styles the whole document.
    fn run(&mut self, tree: &Tree, cx: &StyleContext, root: NodeId, map: &mut StyleMap) {
        let doc = tree.doc;
        let link = self.styler.hint_cx.link.is_some();
        let plan = Plan::new(doc.node_count(), cx.threads, self.rules.has_has, || {
            tree_depth(doc)
        });
        let mut done = None;
        if !plan.is_direct() {
            done = match_all(tree, &self.rules, link, root, plan, &mut self.lists);
            if done.is_none() {
                self.rules.drop_has();
            }
        }
        let Engine {
            rules,
            atoms,
            lists,
            styler,
            ..
        } = self;
        match done {
            Some(done) => styler.visit_all(tree, root, cx.skip_hidden, &mut (&done, &*lists), map),
            None => {
                let mut m = Matcher::new(tree, rules, link, take(atoms), take(lists));
                styler.visit_all(tree, root, cx.skip_hidden, &mut m, map);
            }
        }
    }

    pub fn bytes(&self) -> usize {
        self.rules.bytes()
            + self.atoms.bytes()
            + self.lists.bytes()
            + self.deps.bytes()
            + self.styler.bytes()
    }
}

/// Where [`Styler::visit_all`] gets matches from.
trait Source {
    fn open(&mut self, id: NodeId) -> usize;
    fn close(&mut self, mark: usize);
    fn find(&mut self, id: NodeId) -> Found;
    fn lists(&self) -> &Lists;
}

impl Source for Matcher<'_> {
    fn open(&mut self, id: NodeId) -> usize {
        Matcher::open(self, id)
    }
    fn close(&mut self, mark: usize) {
        Matcher::close(self, mark)
    }
    fn find(&mut self, id: NodeId) -> Found {
        Matcher::find(self, id)
    }
    fn lists(&self) -> &Lists {
        &self.lists
    }
}

impl Source for (&Matched, &Lists) {
    fn open(&mut self, _: NodeId) -> usize {
        0
    }
    fn close(&mut self, _: usize) {}
    fn find(&mut self, id: NodeId) -> Found {
        self.0.get(id)
    }
    fn lists(&self) -> &Lists {
        self.1
    }
}

// ----- sharing -----

/// Finds an equal value that already exists. The last answer is kept, because
/// groups that nothing was set in come again and again.
struct Pool<T> {
    slots: Slots,
    items: Vec<Rc<T>>,
    last: Option<Rc<T>>,
}

impl<T> Default for Pool<T> {
    fn default() -> Self {
        Pool {
            slots: Slots::default(),
            items: Vec::new(),
            last: None,
        }
    }
}

impl<T: Field + PartialEq> Pool<T> {
    fn intern(&mut self, rc: Rc<T>) -> Rc<T> {
        if self.last.as_ref().is_some_and(|last| Rc::ptr_eq(last, &rc)) {
            return rc;
        }
        let rc = self.find(rc);
        self.last = Some(rc.clone());
        rc
    }

    fn find(&mut self, rc: Rc<T>) -> Rc<T> {
        let mut h = std::collections::hash_map::DefaultHasher::new();
        rc.feed(&mut h);
        let (h, items) = (h.finish(), &mut self.items);
        let same = |n: u32| {
            let old = &items[n as usize];
            Rc::ptr_eq(old, &rc) || **old == *rc
        };
        if let Some(n) = self.slots.find(h, same) {
            return items[n as usize].clone();
        }
        self.slots.insert(h, items.len() as u32);
        items.push(rc.clone());
        rc
    }

    fn bytes(&self) -> usize {
        self.slots.bytes() + self.items.capacity() * 8
    }
}

#[derive(Default)]
struct Pools {
    text: Pool<TextStyle>,
    layout: Pool<BoxStyle>,
    visual: Pool<VisualStyle>,
    rare: Pool<RareStyle>,
    custom: Pool<CustomProperties>,
    /// The numbers of the styles by the addresses of their groups.
    styles: Slots,
}

/// A hash of the addresses of a style's groups.
fn hash_groups(groups: &[usize; 5]) -> u64 {
    let mut h = Mix::default();
    groups.iter().for_each(|g| h.write_usize(*g));
    h.finish()
}

impl Pools {
    fn intern(&mut self, s: ComputedStyle) -> (ComputedStyle, [usize; 5]) {
        let s = ComputedStyle {
            text: self.text.intern(s.text),
            layout: self.layout.intern(s.layout),
            visual: self.visual.intern(s.visual),
            rare: self.rare.intern(s.rare),
            custom: s.custom.map(|c| self.custom.intern(c)),
        };
        let key = groups(&s);
        (s, key)
    }

    /// Like `intern` for one whose other groups are in the pools already.
    fn intern_inherited(&mut self, s: ComputedStyle) -> (ComputedStyle, [usize; 5]) {
        let s = ComputedStyle {
            text: self.text.intern(s.text),
            custom: s.custom.map(|c| self.custom.intern(c)),
            ..s
        };
        let key = groups(&s);
        (s, key)
    }
}

/// The addresses of a style's groups.
fn groups(s: &ComputedStyle) -> [usize; 5] {
    [
        Rc::as_ptr(&s.text) as usize,
        Rc::as_ptr(&s.layout) as usize,
        Rc::as_ptr(&s.visual) as usize,
        Rc::as_ptr(&s.rare) as usize,
        s.custom.as_ref().map_or(0, |c| Rc::as_ptr(c) as usize),
    ]
}

/// The styles of an element and its pseudo-elements, by index.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) struct Styled {
    pub element: u32,
    /// As in [`PseudoStyles`].
    pub pseudo: [u32; 3],
}

/// Parent style, list, hint block and inline block.
type ResultKey = [u32; 4];
/// Set in the list number for pseudo-elements.
const PSEUDO: u32 = 1 << 31;

/// Custom properties by the address of the inherited ones and those of the
/// declarations. Keeps what is inherited, and the names that were looked at.
type VariablesCache = FastMap<
    Box<[usize]>,
    (
        Option<Rc<CustomProperties>>,
        Option<Rc<CustomProperties>>,
        Names,
    ),
>;

/// Turns matched blocks into shared styles.
pub(crate) struct Styler {
    /// With their origin and layer.
    pub blocks: Vec<(Origin, u32, Rc<Block>)>,
    /// `blocks` beyond this come from attributes and may be dropped.
    pub rule_blocks: usize,
    inline: HashMap<Box<str>, u32>,
    hints: HashMap<Box<str>, u32>,
    pub hint_cx: HintContext,
    pub attr_env: Rc<Env>,
    /// The style and the set of what is asked of containers.
    results: FastMap<ResultKey, (u32, u32)>,
    pub variables: RefCell<VariablesCache>,
    /// The styles of containers, by those without a size and scopes.
    entered: FastMap<(u32, u16), u32>,
    /// What [`Styler::shift`] made, by the style before and the parent's
    /// styles; for one restyle.
    pub shifted: FastMap<(u32, u32, u32), u32>,
    pub containers: Containers,
    pub questions: Questions,
    cache_bytes: usize,
    pub initial: ComputedStyle,
    pub root_font_size: f32,
    quirks: bool,
    /// In quirks mode the color of `body`, which tables start with.
    pub body_color: Option<Rgba>,
    pub viewport: (f32, f32),
    pub pixel_ratio: f32,
    pub dark: bool,
    pub styles: Vec<Rc<ComputedStyle>>,
    pub explicit: Bits,
    /// As in [`StyleMap`].
    pub names: NamesUsed,
    /// The `@property` rules by name.
    pub registry: Registry,
    pools: Pools,
    key: String,
    /// How many styles were in use when that was last counted.
    pub live_styles: usize,
}

impl Styler {
    fn new(tree: &Tree, cx: &StyleContext, sheets: &SheetSet) -> Self {
        let mut initial = ComputedStyle::default();
        let size = crate::parse::finite(cx.default_font_size).max(1.0);
        initial.set(&Value::FontSize(size));
        let attr_env = Rc::new(Env {
            base: sheets.base.clone(),
            quirks: tree.quirks(),
            ua: false,
        });
        let mut pools = Pools::default();
        let initial = pools.intern(initial).0;
        Styler {
            blocks: Vec::new(),
            rule_blocks: 0,
            inline: HashMap::new(),
            hints: HashMap::new(),
            hint_cx: HintContext::new(tree.doc, attr_env.clone()),
            attr_env,
            results: FastMap::default(),
            variables: RefCell::default(),
            entered: FastMap::default(),
            shifted: FastMap::default(),
            containers: Containers::default(),
            questions: Questions::default(),
            cache_bytes: 0,
            initial,
            root_font_size: size,
            quirks: tree.quirks(),
            body_color: None,
            viewport: cx.viewport,
            pixel_ratio: match cx.device_pixel_ratio {
                r if r.is_finite() && r > 0.0 => r,
                _ => 1.0,
            },
            dark: cx.color_scheme == ColorScheme::Dark,
            styles: Vec::new(),
            explicit: Bits::default(),
            names: NamesUsed::default(),
            registry: Registry::new(),
            pools,
            key: String::new(),
            live_styles: 0,
        }
    }

    /// Gives the initial style the initial values of registered properties.
    fn register_initial(&mut self) {
        if let Some(custom) = CustomProperties::initial(&self.registry) {
            let mut initial = self.initial.clone();
            initial.custom = Some(custom);
            self.initial = self.pools.intern(initial).0;
        }
    }

    /// Fills the pools with existing styles, which keep their positions, and
    /// forgets everything that refers to others.
    pub fn adopt(&mut self, styles: &mut [Rc<ComputedStyle>]) {
        self.results.clear();
        self.variables.get_mut().clear();
        self.entered.clear();
        self.pools = Pools::default();
        for i in 0..styles.len() {
            let (shared, key) = self.pools.intern((*styles[i]).clone());
            if key != groups(&styles[i]) {
                styles[i] = Rc::new(shared);
            }
            let h = hash_groups(&key);
            let same = |n: u32| groups(&styles[n as usize]) == key;
            if self.pools.styles.find(h, same).is_none() {
                self.pools.styles.insert(h, i as u32);
            }
        }
        self.initial = self.pools.intern(self.initial.clone()).0;
    }

    /// Visits the tree in document order with an explicit stack.
    fn visit_all(
        &mut self,
        tree: &Tree,
        root: NodeId,
        skip_hidden: bool,
        source: &mut impl Source,
        map: &mut StyleMap,
    ) {
        let doc = tree.doc;
        // Open elements, their styles, and marks in the source.
        let mut open: Vec<(NodeId, u32, usize)> = Vec::new();
        let mut cur = root;
        loop {
            self.trim_caches(CACHE_BUDGET);
            let found = source.find(cur);
            let parent = open.last().map(|o| o.1);
            let s = self.element(doc, cur, parent, &found, source.lists());
            map.index[cur.index()] = s.element;
            map.elements += 1;
            if s.pseudo != [NONE; 3] {
                map.pseudo.push(PseudoStyles {
                    node: cur.index() as u32,
                    styles: s.pseudo,
                });
            }

            let skip = skip_hidden && self.is_hidden(s.element);
            if let Some(child) = doc.first_element_child(cur).filter(|_| !skip) {
                open.push((cur, s.element, source.open(cur)));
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
                let Some((node, _, mark)) = open.pop() else {
                    return;
                };
                source.close(mark);
                cur = node;
            }
        }
    }

    /// For when the numbers of match lists change.
    pub fn forget_results(&mut self) {
        self.results = FastMap::default();
    }

    pub fn is_hidden(&self, style: u32) -> bool {
        self.styles[style as usize].layout.display == Display::None
    }

    pub fn trim_caches(&mut self, budget: usize) {
        if self.cache_bytes > budget {
            self.results = FastMap::default();
            self.variables = RefCell::default();
            self.inline = HashMap::new();
            self.hints = HashMap::new();
            self.blocks.truncate(self.rule_blocks);
            self.cache_bytes = 0;
        }
    }

    /// The styles for an element with these matches.
    pub fn element(
        &mut self,
        doc: &Document,
        id: NodeId,
        parent: Option<u32>,
        found: &Found,
        lists: &Lists,
    ) -> Styled {
        let (mut hint, mut inline) = (NONE, NONE);
        if found.attrs {
            hint = self.hint_block(doc, id);
            inline = self.inline_block(doc, id);
        }
        let parent = parent.unwrap_or(NONE);
        let (mut element, asked) = self.style([parent, found.element, hint, inline], lists);
        if !self.containers.is_empty() {
            if let Some(size) = self.containers.size(id) {
                element = self.enter(id, parent == NONE, element, size);
            }
        }
        if parent == NONE {
            // Its pseudo-elements refer to it, too.
            self.root_font_size = self.styles[element as usize].text.font_size;
        }
        if self.quirks && doc.tag(id) == Some(lean_dom::atoms::BODY) {
            let root = doc.document_element();
            if root.is_some() && doc.parent(id) == root {
                self.body_color = Some(self.styles[element as usize].text.color);
            }
        }
        // Also of those without a box, which may get one from a container query.
        let mut inside = [0; 3];
        let mut pseudo = |which: usize| {
            let list = found.pseudo[which];
            if list == 0 {
                return NONE;
            }
            let is_marker = which == 2;
            if is_marker && self.styles[element as usize].layout.display != Display::ListItem {
                return NONE;
            }
            let (i, asked) = self.style([element, list | PSEUDO, NONE, NONE], lists);
            inside[which] = asked;
            self.names.copy(element, i);
            match self.styles[i as usize].rare.content {
                Content::Items(_) => i,
                _ if is_marker => i,
                _ => NONE,
            }
        };
        let pseudo = [pseudo(0), pseudo(1), pseudo(2)];
        self.containers.user(id, asked, inside);
        Styled { element, pseudo }
    }

    fn hint_block(&mut self, doc: &Document, id: NodeId) -> u32 {
        let mut key = take(&mut self.key);
        let mut block = NONE;
        if hint_key(self.hint_cx.link.is_some(), doc, id, &mut key) {
            block = match self.hints.get(key.as_str()) {
                Some(&b) => b,
                None => {
                    let block = self.hint_cx.build(doc, id);
                    let b = self.add_attr_block(Origin::Hint, block, key.len());
                    self.hints.insert(key.as_str().into(), b);
                    b
                }
            };
        }
        self.key = key;
        block
    }

    fn inline_block(&mut self, doc: &Document, id: NodeId) -> u32 {
        let Some(text) = doc.attr(id, lean_dom::atoms::STYLE) else {
            return NONE;
        };
        if let Some(&b) = self.inline.get(text) {
            return b;
        }
        let block = parse_style_attribute(text, &self.attr_env);
        let b = self.add_attr_block(Origin::Inline, block, text.len());
        self.inline.insert(text.into(), b);
        b
    }

    fn add_attr_block(&mut self, origin: Origin, block: Block, key: usize) -> u32 {
        let decls = block.normal().len() + block.important().len();
        self.cache_bytes += 64 + key + decls * size_of::<Decl>();
        if block.is_empty() {
            return NONE;
        }
        self.blocks.push((origin, NONE, Rc::new(block)));
        self.blocks.len() as u32 - 1
    }

    /// The style for a parent style and matched blocks, and the set of what is
    /// asked of containers.
    fn style(&mut self, key: ResultKey, lists: &Lists) -> (u32, u32) {
        if let Some(&found) = self.results.get(&key) {
            return found;
        }
        let [parent, list, hint, inline] = key;
        let list = &lists.lists[(list & !PSEUDO) as usize];
        let c = self.compute(parent, list, hint, inline);
        let i = self.add(c.style, c.explicit);
        let asked = self.containers.set(c.asks);
        self.names.add(i, &c.names);
        self.cache_bytes += size_of::<(ResultKey, (u32, u32))>() + 8;
        self.results.insert(key, (i, asked));
        (i, asked)
    }

    /// The style of a container of this size.
    fn enter(&mut self, id: NodeId, is_root: bool, style: u32, size: (f32, f32)) -> u32 {
        let own = self.styles[style as usize].clone();
        let rem = match is_root {
            true => own.text.font_size,
            false => self.root_font_size,
        };
        let scope = self.containers.enter(&self.questions, id, &own, size, rem);
        if scope == own.text.container {
            return style;
        }
        if let Some(&i) = self.entered.get(&(style, scope)) {
            return i;
        }
        let mut with = (*own).clone();
        with.set(&Value::Container(scope));
        let i = self.add_like(style, with);
        self.entered.insert((style, scope), i);
        i
    }

    /// Adds a style that came about like another one and inherited other things.
    fn add_like(&mut self, other: u32, style: ComputedStyle) -> u32 {
        let (style, key) = self.pools.intern_inherited(style);
        let i = self.add_shared(style, key, self.explicit.get(other as usize));
        self.names.copy(i, other);
        i
    }

    /// The styles of an element that only inherits something else than before:
    /// the number of the container and custom properties it did not look at.
    /// The parent has the style `to` instead of `from`; `names` are the
    /// properties that differ. `None` if there is more to it.
    pub fn shift(&mut self, old: Styled, from: u32, to: u32, names: &Names) -> Option<Styled> {
        if self.names.get(old.element).is_some_and(|n| n.meets(names)) {
            return None;
        }
        let element = self.shift_one(old.element, from, to, names)?;
        let mut pseudo = old.pseudo;
        for p in pseudo.iter_mut().filter(|p| **p != NONE) {
            *p = self.shift_one(*p, old.element, element, names)?;
        }
        Some(Styled { element, pseudo })
    }

    fn shift_one(&mut self, style: u32, from: u32, to: u32, names: &Names) -> Option<u32> {
        if from == to {
            return Some(style);
        }
        if let Some(&i) = self.shifted.get(&(style, from, to)) {
            return Some(i);
        }
        let set = |i: u32| CustomProperties::inherited(self.styles[i as usize].custom.as_ref());
        let own = &self.styles[style as usize];
        let old_scope = self.styles[from as usize].text.container;
        if own.text.container != old_scope {
            return None;
        }
        let custom = CustomProperties::on_top_of(own.custom.as_ref(), set(from), set(to), names)?;
        let mut new = (**own).clone();
        new.custom = custom;
        let scope = self.styles[to as usize].text.container;
        if scope != old_scope {
            new.set(&Value::Container(scope));
        }
        let i = self.add_like(style, new);
        self.shifted.insert((style, from, to), i);
        Some(i)
    }

    /// The number of a style, which is new or like an earlier one.
    fn add(&mut self, style: ComputedStyle, explicit: bool) -> u32 {
        let (style, key) = self.pools.intern(style);
        self.add_shared(style, key, explicit)
    }

    fn add_shared(&mut self, style: ComputedStyle, key: [usize; 5], explicit: bool) -> u32 {
        let (styles, h) = (&mut self.styles, hash_groups(&key));
        let same = |n: u32| groups(&styles[n as usize]) == key;
        let i = self.pools.styles.find(h, same).unwrap_or_else(|| {
            styles.push(Rc::new(style));
            let i = styles.len() as u32 - 1;
            self.pools.styles.insert(h, i);
            i
        });
        if explicit {
            self.explicit.set(i as usize);
        }
        i
    }

    fn bytes(&self) -> usize {
        self.cache_bytes
            + self.questions.bytes()
            + self.variables.borrow().capacity() * 97
            + self.blocks.capacity() * size_of::<(Origin, u32, Rc<Block>)>()
            + self.pools.text.bytes()
            + self.pools.layout.bytes()
            + self.pools.visual.bytes()
            + self.pools.rare.bytes()
            + self.pools.custom.bytes()
            + self.pools.styles.bytes()
    }
}

pub(crate) fn tree_depth(doc: &Document) -> usize {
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
