//! Finding a document's style sheets.

use std::collections::hash_map::RandomState;
use std::collections::HashMap;
use std::hash::BuildHasher;
use std::rc::Rc;

use lean_dom::{atoms as a, Document, NodeId, QuirksMode};
use url::Url;

use crate::anchor::PositionTry;
use crate::counter_style::CounterStyle;
use crate::media::MediaQueryList;
use crate::parse::Env;
use crate::stylesheet::{FontFace, Keyframes, LayerPath, Stylesheet, ANONYMOUS};
use crate::vars::Registered;
use crate::{LoadedCss, StyleContext};

/// Bounds for `@import`.
const MAX_IMPORT_DEPTH: usize = 8;
const MAX_SHEETS: usize = 512;

/// The author style sheets that apply to a document, in cascade order.
///
/// Sheets whose `media` does not match are not fetched, so collect again when
/// the viewport, media type or colour scheme changes.
#[derive(Debug, Default)]
pub struct SheetSet {
    pub(crate) entries: Vec<SheetEntry>,
    pub(crate) layers: LayerTree,
    /// Base for `style` attributes and legacy `background` attributes.
    pub(crate) base: Option<Rc<Url>>,
    /// The media queries that decided about whole sheets, and the answers.
    pub(crate) asked: Asked,
    /// See [`register`](Self::register).
    pub(crate) registered: Rc<[Registered]>,
}

/// Media queries that decided about whole sheets, and the answers.
#[derive(Debug, Default)]
pub(crate) struct Asked(Vec<(MediaQueryList, bool)>);

impl Asked {
    pub fn add(&mut self, query: &MediaQueryList, answer: bool) {
        if !self.0.iter().any(|(q, _)| q == query) {
            self.0.push((query.clone(), answer));
        }
    }

    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    /// Whether the answers are the same for this context.
    pub fn holds(&self, cx: &StyleContext) -> bool {
        self.0.iter().all(|(q, answer)| q.matches(cx) == *answer)
    }
}

/// Parsed style sheets by their text, for collecting those of a document
/// again: what is as before is not parsed again, and
/// [`StyleMap::restyle`](crate::StyleMap::restyle) recognises it.
///
/// It keeps the sheets that the last call of [`collect`](Self::collect) found,
/// which are those of its [`SheetSet`]; the cache itself costs a few bytes per
/// sheet.
#[derive(Default)]
pub struct SheetCache(Parsed);

impl SheetCache {
    /// Like [`collect_sheets`], with `last`, a sheet of the embedder, behind
    /// all others.
    pub fn collect(&mut self, doc: &Document, cx: &StyleContext, last: Option<&str>) -> SheetSet {
        let mut c = Collector::new(doc, cx, Some(&mut self.0));
        c.run(doc);
        if let Some(css) = last {
            let sheet = c.parse(css);
            c.add(sheet, 0);
        }
        let set = c.set;
        self.0.sweep_unshared();
        set
    }

    /// Bytes held, without the sheets.
    pub fn memory_usage(&self) -> usize {
        self.0.bytes()
    }
}

#[derive(Debug)]
pub(crate) struct SheetEntry {
    size_dependent: bool,
    pub sheet: Rc<Stylesheet>,
    /// Node in the layer tree for each of the sheet's layers.
    pub layers: Vec<u32>,
    /// The parent of the element it comes from, if that is an element.
    pub owner: Option<NodeId>,
}

/// Cascade layers of all sheets; node 0 is the unlayered root.
#[derive(Debug)]
pub(crate) struct LayerTree(Vec<LayerNode>);

#[derive(Debug, Default)]
struct LayerNode {
    children: Vec<(Rc<str>, u32)>,
}

impl Default for LayerTree {
    fn default() -> Self {
        LayerTree(vec![LayerNode::default()])
    }
}

impl LayerTree {
    fn insert(&mut self, from: u32, path: &[Rc<str>]) -> u32 {
        let mut node = from as usize;
        for name in path {
            let known = self.0[node]
                .children
                .iter()
                .find(|(n, _)| n == name)
                .map(|c| c.1);
            node = match known {
                Some(c) => c as usize,
                None => {
                    let id = self.0.len();
                    self.0.push(LayerNode::default());
                    self.0[node].children.push((name.clone(), id as u32));
                    id
                }
            };
        }
        node as u32
    }

    /// Cascade rank per node: a layer beats its sublayers, later layers beat
    /// earlier ones, and the root (no layer) beats everything.
    pub fn ranks(&self) -> Vec<u32> {
        let mut ranks = vec![0; self.0.len()];
        let mut next = 0;
        let mut stack = vec![(0usize, 0usize)];
        while let Some((node, child)) = stack.pop() {
            match self.0[node].children.get(child) {
                Some(&(_, c)) => {
                    stack.push((node, child + 1));
                    stack.push((c as usize, 0));
                }
                None => {
                    ranks[node] = next;
                    next += 1;
                }
            }
        }
        ranks
    }
}

/// Collects `<style>` and `<link rel=stylesheet>` sheets and their imports.
pub fn collect_sheets(doc: &Document, cx: &StyleContext) -> SheetSet {
    let mut c = Collector::new(doc, cx, None);
    c.run(doc);
    c.set
}

/// `<base href>` against the document's URL.
fn document_base(doc: &Document, url: Option<&Url>) -> Option<Rc<Url>> {
    let root = doc.document_element()?;
    if !doc.may_have_tag(a::BASE) {
        return url.cloned().map(Rc::new);
    }
    let href_of = |n: NodeId| {
        let is_base = doc.tag(n) == Some(a::BASE) && doc.is_html_element(n);
        if is_base {
            doc.attr(n, a::HREF)
        } else {
            None
        }
    };
    // The first one counts wherever it is. Parts of pages that are put in by script bring theirs
    // along to the body.
    let head = doc.children(root).find(|&n| doc.tag(n) == Some(a::HEAD));
    let href = head
        .and_then(|h| doc.children(h).find_map(href_of))
        .or_else(|| doc.descendants(root).find_map(href_of));
    let joined = match (href, url) {
        (Some(h), Some(u)) => u.join(h).ok(),
        (Some(h), None) => Url::parse(h).ok(),
        (None, _) => None,
    };
    joined.or_else(|| url.cloned()).map(Rc::new)
}

/// Resolves a URL; without a base, a relative one is passed on as it is.
fn absolute(base: Option<&Url>, href: &str) -> Option<String> {
    match base {
        Some(b) => b.join(href).ok().map(String::from),
        None => Some(href.to_owned()),
    }
}

/// Sheets by their text and base, for trees that have the same ones.
#[derive(Default)]
pub(crate) struct Parsed {
    keys: [RandomState; 2],
    sheets: HashMap<[u64; 2], Rc<Stylesheet>>,
}

impl Parsed {
    pub fn parse(&mut self, css: &str, env: Env) -> Rc<Stylesheet> {
        let what = (css, env.base.as_ref().map(|b| b.as_str()), env.quirks);
        // As good as the text itself, and a lot smaller.
        let key = [0, 1].map(|i| self.keys[i].hash_one(what));
        let new = || Rc::new(Stylesheet::parse_env(css, env));
        self.sheets.entry(key).or_insert_with(new).clone()
    }

    /// Forgets the sheets that nothing uses.
    pub fn sweep_unshared(&mut self) {
        self.sweep();
        if self.sheets.capacity() > 64.max(self.sheets.len() * 4) {
            self.sheets.shrink_to_fit();
        }
    }

    /// The same, without giving the room back.
    pub fn sweep(&mut self) {
        self.sheets.retain(|_, s| Rc::strong_count(s) > 1);
    }

    pub fn bytes(&self) -> usize {
        self.sheets.capacity() * 25
    }
}

pub(crate) struct Collector<'a> {
    cx: &'a StyleContext<'a>,
    quirks: bool,
    pub set: SheetSet,
    pub parsed: Option<&'a mut Parsed>,
    /// Sheets by requested URL; pages often import the same one twice.
    cache: HashMap<String, Option<Rc<Stylesheet>>>,
    loads: usize,
    /// The owner of what is added now.
    owner: Option<NodeId>,
    /// Sheets being imported right now, to stop cycles.
    imports: Vec<Rc<str>>,
}

impl<'a> Collector<'a> {
    pub fn new(doc: &Document, cx: &'a StyleContext<'a>, parsed: Option<&'a mut Parsed>) -> Self {
        Collector {
            cx,
            quirks: doc.quirks_mode() == QuirksMode::Quirks,
            set: SheetSet {
                base: document_base(doc, cx.base_url.as_ref()),
                ..Default::default()
            },
            parsed,
            cache: HashMap::new(),
            loads: 0,
            owner: None,
            imports: Vec::new(),
        }
    }

    /// Adds the sheets of the tree of the document.
    fn run(&mut self, doc: &Document) {
        if !doc.may_have_tag(a::STYLE) && !doc.may_have_tag(a::LINK) {
            return;
        }
        for id in doc.descendants(doc.root()) {
            if let Some(sheet) = self.sheet_of(doc, id) {
                self.owner = doc.parent_element(id);
                self.add_under(sheet, 0, doc.attr(id, a::MEDIA).is_some_and(|m| MediaQueryList::parse(m).depends_on_size()));
            }
        }
        self.owner = None;
    }

    /// Whether a sheet applies, noting the question.
    fn is_wanted(&mut self, query: &MediaQueryList) -> bool {
        if query.is_empty() {
            return true;
        }
        let answer = query.matches(self.cx);
        self.set.asked.add(query, answer);
        answer
    }

    fn media_matches(&mut self, doc: &Document, id: NodeId) -> bool {
        match doc.attr(id, a::MEDIA) {
            Some(m) => self.is_wanted(&MediaQueryList::parse(m)),
            None => true,
        }
    }

    /// Parses a sheet with the document's base.
    pub fn parse(&mut self, css: &str) -> Rc<Stylesheet> {
        self.parse_at(css, self.set.base.clone())
    }

    fn parse_at(&mut self, css: &str, base: Option<Rc<Url>>) -> Rc<Stylesheet> {
        let env = Env {
            base,
            quirks: self.quirks,
            ua: false,
        };
        match &mut self.parsed {
            Some(p) => p.parse(css, env),
            None => Rc::new(Stylesheet::parse_env(css, env)),
        }
    }

    /// The sheet of a `<style>` or `<link>`, if it applies.
    pub fn sheet_of(&mut self, doc: &Document, id: NodeId) -> Option<Rc<Stylesheet>> {
        match doc.tag(id) {
            Some(a::STYLE) => {
                let kind = doc.attr(id, a::TYPE).unwrap_or("").trim();
                if !(kind.is_empty() || kind.eq_ignore_ascii_case("text/css"))
                    || !self.media_matches(doc, id)
                {
                    return None;
                }
                Some(self.parse(&doc.child_text(id)))
            }
            Some(a::LINK) if doc.is_html_element(id) => {
                let rel = doc.attr(id, a::REL).unwrap_or("");
                let has = |k: &str| {
                    rel.split_ascii_whitespace()
                        .any(|r| r.eq_ignore_ascii_case(k))
                };
                let kind = doc.attr(id, a::TYPE).unwrap_or("").trim();
                if !has("stylesheet")
                    || has("alternate")
                    || doc.attr(id, a::DISABLED).is_some()
                    || !(kind.is_empty() || kind.to_ascii_lowercase().starts_with("text/css"))
                    || !self.media_matches(doc, id)
                {
                    return None;
                }
                let href = doc.attr(id, a::HREF).filter(|h| !h.is_empty())?;
                let url = absolute(self.set.base.as_deref(), href)?;
                match self.cx.loader.and_then(|l| l.changed(id, &url)) {
                    Some(css) => Some(self.parse_loaded(&url, &css)),
                    None => self.load(&url),
                }
            }
            _ => None,
        }
    }

    /// Goes on with the sheets of another tree.
    pub fn take_set(&mut self) -> SheetSet {
        let (base, asked) = (self.set.base.clone(), std::mem::take(&mut self.set.asked));
        std::mem::replace(
            &mut self.set,
            SheetSet {
                base,
                asked,
                ..Default::default()
            },
        )
    }

    fn parse_loaded(&mut self, url: &str, css: &LoadedCss) -> Rc<Stylesheet> {
        let base = Url::parse(css.final_url.as_deref().unwrap_or(url))
            .ok()
            .map(Rc::new);
        let text = css.text.strip_prefix('\u{feff}').unwrap_or(&css.text);
        self.parse_at(text, base)
    }

    fn load(&mut self, url: &str) -> Option<Rc<Stylesheet>> {
        if let Some(s) = self.cache.get(url) {
            return s.clone();
        }
        if self.loads >= MAX_SHEETS {
            return None;
        }
        self.loads += 1;
        let loaded = self
            .cx
            .loader
            .and_then(|l| l.load_cow(url))
            .map(|css| self.parse_loaded(url, &css));
        self.cache.insert(url.to_owned(), loaded.clone());
        loaded
    }

    /// Adds a sheet's imports, then the sheet, under a layer.
    pub fn add(&mut self, sheet: Rc<Stylesheet>, layer: u32) {
        self.add_under(sheet, layer, false);
    }

    fn add_under(&mut self, sheet: Rc<Stylesheet>, layer: u32, size_dependent: bool) {
        if self.set.entries.len() >= MAX_SHEETS {
            return;
        }
        // Distinguishes anonymous layers of different sheets.
        let unique = self.set.layers.0.len();
        let named = |path: &LayerPath| -> Vec<Rc<str>> {
            path.iter()
                .map(|n| {
                    if n.starts_with(ANONYMOUS) {
                        format!("{n}.{unique}").into()
                    } else {
                        n.clone()
                    }
                })
                .collect()
        };
        let mut layers = Vec::with_capacity(sheet.layers.len());
        for import in &sheet.imports {
            // Layers rank by first appearance across the sheet boundary.
            while layers.len() < import.layers_before.min(sheet.layers.len()) {
                layers.push(
                    self.set
                        .layers
                        .insert(layer, &named(&sheet.layers[layers.len()])),
                );
            }
            if self.imports.len() >= MAX_IMPORT_DEPTH
                || self.imports.contains(&import.url)
                || !self.is_wanted(&import.media)
            {
                continue;
            }
            let target = match &import.layer {
                Some(path) => self.set.layers.insert(layer, &named(path)),
                None => layer,
            };
            if let Some(s) = self.load(&import.url) {
                self.imports.push(import.url.clone());
                self.add_under(s, target, size_dependent || import.media.depends_on_size());
                self.imports.pop();
            }
        }
        while layers.len() < sheet.layers.len() {
            layers.push(
                self.set
                    .layers
                    .insert(layer, &named(&sheet.layers[layers.len()])),
            );
        }
        self.set.entries.push(SheetEntry {
            size_dependent,
            sheet,
            layers,
            owner: self.owner,
        });
    }
}

impl SheetSet {
    /// Whether the other one has the same sheets in the same layers.
    pub(crate) fn is_same(&self, other: &SheetSet) -> bool {
        let same = |(a, b): (&SheetEntry, &SheetEntry)| {
            Rc::ptr_eq(&a.sheet, &b.sheet) && a.layers == b.layers && a.size_dependent == b.size_dependent
        };
        self.entries.len() == other.entries.len()
            && self.entries.iter().zip(&other.entries).all(same)
            && self.layers.ranks() == other.layers.ranks()
            && self.base == other.base
            && self.registered == other.registered
    }

    /// The custom properties that scripts have registered; they count more than
    /// `@property` rules. Sets are made without them, so this is for each new
    /// one.
    pub fn register(&mut self, all: Rc<[Registered]>) {
        self.registered = all;
    }

    /// Whether collecting again for this context would give the same sheets, if
    /// the document is as it was: no `media` of a sheet or an `@import` has
    /// another answer now.
    pub fn fits(&self, cx: &StyleContext) -> bool {
        self.asked.holds(cx)
    }

    /// Whether [`fits`](Self::fits) can say no.
    pub fn depends_on_media(&self) -> bool {
        !self.asked.is_empty()
    }

    /// Approximate bytes held, with the parsed sheets. Nothing for none.
    pub fn memory_usage(&self) -> usize {
        let layers = |e: &SheetEntry| e.layers.capacity() * 4;
        self.entries.capacity() * size_of::<SheetEntry>()
            + self.entries.iter().map(layers).sum::<usize>()
            + self.layers.0.capacity().saturating_sub(1) * size_of::<LayerNode>()
            + self.sheets().map(Stylesheet::memory_usage).sum::<usize>()
    }

    /// The sheets in cascade order (imports before the importing sheet).
    pub fn sheets(&self) -> impl Iterator<Item = &Stylesheet> {
        self.entries.iter().map(|e| &*e.sheet)
    }

    /// `@font-face` rules whose `@media` matches.
    pub fn font_faces(&self, cx: &StyleContext) -> Vec<FontFace> {
        self.active(cx, |s| &s.font_faces)
    }

    /// `@counter-style` rules whose `@media` matches; the last one with a name
    /// counts.
    pub fn counter_styles(&self, cx: &StyleContext) -> Vec<CounterStyle> {
        self.active(cx, |s| &s.counter_styles)
    }

    /// `@position-try` rules whose `@media` matches; the last one with a name
    /// counts.
    pub fn position_tries(&self, cx: &StyleContext) -> Vec<Rc<PositionTry>> {
        self.active(cx, |s| &s.position_tries)
    }

    /// `@keyframes` rules whose `@media` matches. Later ones with the same
    /// name override earlier ones.
    pub fn keyframes(&self, cx: &StyleContext) -> Vec<Rc<Keyframes>> {
        self.active(cx, |s| &s.keyframes)
    }

    /// Applies unqualified @page rules to paper size and TRBL margins in CSS pixels.
    pub fn page_geometry(&self, cx: &StyleContext, paper: &mut (f32, f32), margins: &mut [f32; 4]) {
        let mut page = crate::page::Rule::default();
        for entry in self.entries.iter().filter(|e| !e.sheet.pages.is_empty()) {
            let sheet = &entry.sheet;
            let mut sized = Vec::with_capacity(sheet.conditions.len());
            for c in &sheet.conditions {
                let parent = sized.get(c.parent as usize).copied().unwrap_or(entry.size_dependent);
                sized.push(parent || c.query.depends_on_size());
            }
            let active = sheet.active_conditions(cx);
            for (condition, rule) in &sheet.pages {
                if active.get(*condition as usize) == Some(&true) {
                    page.merge(rule, sized.get(*condition as usize) == Some(&false));
                }
            }
        }
        page.apply(paper, margins);
    }

    fn active<T: Clone>(
        &self,
        cx: &StyleContext,
        pick: impl Fn(&Stylesheet) -> &Vec<(u32, T)>,
    ) -> Vec<T> {
        let mut out = Vec::new();
        for e in &self.entries {
            let items = pick(&e.sheet);
            if items.is_empty() {
                continue;
            }
            let on = e.sheet.active_conditions(cx);
            out.extend(
                items
                    .iter()
                    .filter(|(c, _)| on[*c as usize])
                    .map(|(_, t)| t.clone()),
            );
        }
        out
    }
}
