//! Finding a document's style sheets.

use std::collections::hash_map::RandomState;
use std::collections::HashMap;
use std::hash::BuildHasher;
use std::rc::Rc;

use lean_dom::{atoms as a, Document, NodeId, NodeKind, QuirksMode};
use url::Url;

use crate::media::MediaQueryList;
use crate::parse::Env;
use crate::stylesheet::{FontFace, Keyframes, LayerPath, Stylesheet, ANONYMOUS};
use crate::StyleContext;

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
}

#[derive(Debug)]
pub(crate) struct SheetEntry {
    pub sheet: Rc<Stylesheet>,
    /// Node in the layer tree for each of the sheet's layers.
    pub layers: Vec<u32>,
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
    for id in doc.descendants(doc.root()) {
        if let Some(sheet) = c.sheet_of(doc, id) {
            c.add(sheet, 0);
        }
    }
    c.set
}

/// `<base href>` against the document's URL.
fn document_base(doc: &Document, url: Option<&Url>) -> Option<Rc<Url>> {
    let root = doc.document_element()?;
    let head = doc.children(root).find(|&n| doc.tag(n) == Some(a::HEAD));
    let href = head.and_then(|h| {
        doc.children(h)
            .filter(|&n| doc.tag(n) == Some(a::BASE))
            .find_map(|n| doc.attr(n, a::HREF))
    });
    let joined = match (href, url) {
        (Some(h), Some(u)) => u.join(h.trim()).ok(),
        (Some(h), None) => Url::parse(h.trim()).ok(),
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

fn media_matches(doc: &Document, id: NodeId, cx: &StyleContext) -> bool {
    doc.attr(id, a::MEDIA)
        .is_none_or(|m| MediaQueryList::parse(m).matches(cx))
}

fn style_text(doc: &Document, id: NodeId) -> String {
    let mut css = String::new();
    for c in doc
        .children(id)
        .filter(|&c| doc.kind(c) == Some(NodeKind::Text))
    {
        css.push_str(doc.text(c).unwrap_or(""));
    }
    css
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
            imports: Vec::new(),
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
                    || !media_matches(doc, id, self.cx)
                {
                    return None;
                }
                Some(self.parse(&style_text(doc, id)))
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
                    || !media_matches(doc, id, self.cx)
                {
                    return None;
                }
                let href = doc.attr(id, a::HREF).map(str::trim);
                let href = href.filter(|h| !h.is_empty())?;
                let url = absolute(self.set.base.as_deref(), href)?;
                self.load(&url)
            }
            _ => None,
        }
    }

    /// Goes on with the sheets of another tree.
    pub fn take_set(&mut self) -> SheetSet {
        let base = self.set.base.clone();
        std::mem::replace(
            &mut self.set,
            SheetSet {
                base,
                ..Default::default()
            },
        )
    }

    fn load(&mut self, url: &str) -> Option<Rc<Stylesheet>> {
        if let Some(s) = self.cache.get(url) {
            return s.clone();
        }
        if self.loads >= MAX_SHEETS {
            return None;
        }
        self.loads += 1;
        let loaded = self.cx.loader.and_then(|l| l.load(url)).map(|css| {
            let base = Url::parse(css.final_url.as_deref().unwrap_or(url))
                .ok()
                .map(Rc::new);
            let text = css.text.strip_prefix('\u{feff}').unwrap_or(&css.text);
            self.parse_at(text, base)
        });
        self.cache.insert(url.to_owned(), loaded.clone());
        loaded
    }

    /// Adds a sheet's imports, then the sheet, under a layer.
    pub fn add(&mut self, sheet: Rc<Stylesheet>, layer: u32) {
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
                || !import.media.matches(self.cx)
            {
                continue;
            }
            let target = match &import.layer {
                Some(path) => self.set.layers.insert(layer, &named(path)),
                None => layer,
            };
            if let Some(s) = self.load(&import.url) {
                self.imports.push(import.url.clone());
                self.add(s, target);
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
        self.set.entries.push(SheetEntry { sheet, layers });
    }
}

impl SheetSet {
    /// Whether the other one has the same sheets in the same layers.
    pub(crate) fn is_same(&self, other: &SheetSet) -> bool {
        let same = |(a, b): (&SheetEntry, &SheetEntry)| {
            Rc::ptr_eq(&a.sheet, &b.sheet) && a.layers == b.layers
        };
        self.entries.len() == other.entries.len()
            && self.entries.iter().zip(&other.entries).all(same)
            && self.layers.ranks() == other.layers.ranks()
            && self.base == other.base
    }

    /// The sheets in cascade order (imports before the importing sheet).
    pub fn sheets(&self) -> impl Iterator<Item = &Stylesheet> {
        self.entries.iter().map(|e| &*e.sheet)
    }

    /// `@font-face` rules whose `@media` matches.
    pub fn font_faces(&self, cx: &StyleContext) -> Vec<FontFace> {
        self.active(cx, |s| &s.font_faces)
    }

    /// `@keyframes` rules whose `@media` matches. Later ones with the same
    /// name override earlier ones.
    pub fn keyframes(&self, cx: &StyleContext) -> Vec<Keyframes> {
        self.active(cx, |s| &s.keyframes)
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
