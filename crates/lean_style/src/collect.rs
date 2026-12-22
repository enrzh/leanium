//! Finding a document's style sheets.

use std::collections::HashMap;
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
    let base = document_base(doc, cx.base_url.as_ref());
    let mut c = Collector {
        cx,
        quirks: doc.quirks_mode() == QuirksMode::Quirks,
        set: SheetSet {
            base: base.clone(),
            ..Default::default()
        },
        cache: HashMap::new(),
        loads: 0,
        imports: Vec::new(),
    };
    for id in doc.descendants(doc.root()) {
        match doc.tag(id) {
            Some(a::STYLE) => {
                let kind = doc.attr(id, a::TYPE).unwrap_or("").trim();
                if !(kind.is_empty() || kind.eq_ignore_ascii_case("text/css"))
                    || !media_matches(doc, id, cx)
                {
                    continue;
                }
                let css = style_text(doc, id);
                let env = Env {
                    base: base.clone(),
                    quirks: c.quirks,
                    ua: false,
                };
                let sheet = Rc::new(Stylesheet::parse_env(&css, env));
                c.add(sheet, 0);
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
                    || !media_matches(doc, id, cx)
                {
                    continue;
                }
                let Some(href) = doc
                    .attr(id, a::HREF)
                    .map(str::trim)
                    .filter(|h| !h.is_empty())
                else {
                    continue;
                };
                if let Some(url) = absolute(base.as_deref(), href) {
                    if let Some(sheet) = c.load(&url) {
                        c.add(sheet, 0);
                    }
                }
            }
            _ => {}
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

struct Collector<'a> {
    cx: &'a StyleContext<'a>,
    quirks: bool,
    set: SheetSet,
    /// Sheets by requested URL; pages often import the same one twice.
    cache: HashMap<String, Option<Rc<Stylesheet>>>,
    loads: usize,
    /// Sheets being imported right now, to stop cycles.
    imports: Vec<Rc<str>>,
}

impl Collector<'_> {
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
            Rc::new(Stylesheet::parse_env(
                text,
                Env {
                    base,
                    quirks: self.quirks,
                    ua: false,
                },
            ))
        });
        self.cache.insert(url.to_owned(), loaded.clone());
        loaded
    }

    /// Adds a sheet's imports, then the sheet, under a layer.
    fn add(&mut self, sheet: Rc<Stylesheet>, layer: u32) {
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
