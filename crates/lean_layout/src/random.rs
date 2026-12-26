//! Tests with random documents.

use std::collections::HashMap;

use lean_dom::{Document, MutationKind, NodeId, ShadowRootInit, SlotAssignment};
use lean_paint::{Command, DisplayList, Rect};
use lean_style::{ElementState, ElementStates, StyleChange};

use crate::boxes::{Kind, DEAD, NONE};
use crate::tests::{fonts, raw, survives, Pictures};
use crate::{layout_document, Change, LayoutResult, Size, StickyBox, Updated, View};

/// All boxes, for reports.
fn tree(p: &LayoutResult) -> String {
    let mut out = String::new();
    let mut stack = vec![(0, 0)];
    while let Some((id, depth)) = stack.pop() {
        let b = p.tree.b(id);
        out.push_str(&format!(
            "{:depth$}{id} {:?} n{} {:#b} {:#b} {} {} {} {}\n",
            "", b.kind, b.node, b.flags, b.extra, b.x, b.y, b.w, b.h
        ));
        if b.kind != Kind::Text {
            let kids: Vec<u32> = p.tree.children(id).collect();
            stack.extend(kids.into_iter().rev().map(|k| (k, depth + 1)));
        }
    }
    out
}

pub struct Random(pub u64);

impl Random {
    pub fn below(&mut self, n: usize) -> usize {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        (self.0 >> 20) as usize % n.max(1)
    }
}

const TAGS: [&str; 26] = [
    "div", "span", "p", "table", "tr", "td", "ul", "li", "a", "img", "button", "input", "textarea",
    "input", "b", "center", "br", "tbody", "caption", "select", "h1", "pre", "fieldset", "legend",
    "bdo", "q",
];
pub const PROPS: &[&str] = &[
    "display:flex",
    "display:grid",
    "display:inline-block",
    "display:table",
    "display:inline",
    "display:block",
    "display:contents",
    "display:table-cell",
    "display:table-row",
    "display:inline-flex",
    "float:left",
    "float:right",
    "clear:both",
    "position:absolute",
    "position:relative",
    "position:fixed",
    "overflow:hidden",
    "overflow:visible clip",
    "height:calc-size(auto, size * 1.5 + 3px)",
    "width:calc-size(fit-content, size * .7);min-height:calc-size(min-content, size + 9px)",
    "min-width:calc-size(auto, size + 7px);flex-basis:calc-size(auto, size + 5px)",
    "width:50%",
    "width:120px",
    "width:min-content",
    "height:50%",
    "height:30px",
    "margin:-20px",
    "margin:auto",
    "padding:7%",
    "border:3px solid red",
    "border-collapse:collapse",
    "white-space:pre",
    "white-space:nowrap",
    "word-break:break-all",
    "text-align:justify",
    "text-align:center",
    "vertical-align:top",
    "vertical-align:middle",
    "direction:rtl",
    "z-index:-1",
    "z-index:3",
    "opacity:.5",
    "transform:rotate(9deg)",
    "flex:1",
    "flex-direction:column",
    "flex-wrap:wrap",
    "grid-template-columns:1fr 2fr",
    "grid-column:2/span 3",
    "min-width:300px",
    "max-width:40px",
    "max-height:10px",
    "aspect-ratio:2",
    "text-overflow:ellipsis",
    "-webkit-line-clamp:1",
    "background:linear-gradient(red,blue)",
    "border-radius:50%",
    "outline:2px solid",
    "position:sticky",
    "field-sizing:content",
    "orphans:3;widows:4",
    "zoom:1.5",
    "float:left;width:60px;height:50px;shape-outside:circle();shape-margin:5px",
    "float:left;width:50px;height:50px;margin-right:-100px;shape-outside:circle()",
    "float:right;width:60px;height:50px;shape-outside:polygon(0 50%,100% 0,100% 100%)",
    "baseline-source:first",
    "baseline-source:last",
    "text-indent:40px",
    "clip:rect(0,5px,5px,0)",
    "clip-path:inset(3px 10%)",
    "clip-path:circle(40%)",
    "column-count:3",
    "columns:90px;column-rule:2px solid",
    "font-variant:small-caps",
    "unicode-bidi:bidi-override;direction:rtl",
    "unicode-bidi:isolate",
    "quotes:'<' '>'",
    "column-span:all",
    "break-before:column",
    "break-inside:avoid",
    "break-after:avoid",
    "columns:2;column-fill:auto;height:60px",
    "text-wrap:balance",
    "text-wrap:pretty",
    "content-visibility:hidden",
    "content-visibility:auto;contain-intrinsic-size:auto 40px auto 60px",
    "content-visibility:auto;contain-intrinsic-height:auto 200px;display:grid",
    "contain:size;contain-intrinsic-size:30px 50px",
    "translate:5px 9%",
    "rotate:9deg",
    "isolation:isolate",
    "filter:blur(1px)",
    "height:40px;aspect-ratio:2",
    "height:100%",
    "visibility:collapse",
    "flex-basis:min-content;flex-shrink:0",
    "display:flex;flex-wrap:balance;flex-line-count:2",
    "text-indent:-20px",
    "display:grid;grid-template-columns:repeat(auto-fill,30px);min-width:50%",
    "display:inline-grid;grid-template-rows:repeat(auto-fill,30px);grid-auto-flow:column;max-height:50%",
    "position:relative;top:50%",
    "display:flex;flex-flow:column wrap;height:60px",
    "flex:0 0 50px",
    "flex:1 0 min-content",
    "height:20px;min-height:min-content",
    "height:200px;max-height:max-content",
    "height:stretch",
    "height:stretch(80%);margin:3px",
    "min-height:stretch(20px)",
    "width:fit-content(50%)",
    "max-width:fit-content(40px)",
    "width:stretch(60%)",
    "position:absolute;inset:0;aspect-ratio:3",
    "list-style:inside decimal;display:list-item",
];
const WORDS: [&str; 8] = [
    "x ",
    "hello world ",
    "\u{5e9}\u{5dc}\u{5d5}\u{5dd} ",
    "\n",
    "supercalifragilistic",
    "super\u{ad}cali\u{ad}fragi\u{ad}listic ",
    "\u{65e5}\u{672c}\u{8a9e} ",
    " ",
];

/// Tags and text without a doctype; `props` are the styles to pick from.
pub fn random_html(rng: &mut Random, props: &[&str], steps: usize) -> String {
    let mut html = String::new();
    let mut open = Vec::new();
    for _ in 0..steps {
        match rng.below(10) {
            0..=4 => {
                let tag = TAGS[rng.below(TAGS.len())];
                let style: Vec<_> = (0..rng.below(4))
                    .map(|_| props[rng.below(props.len())])
                    .collect();
                html.push_str(&format!("<{tag} style='{}'>", style.join(";")));
                open.push(tag);
            }
            5..=7 => html.push_str(WORDS[rng.below(WORDS.len())]),
            _ => {
                if let Some(tag) = open.pop() {
                    html.push_str(&format!("</{tag}>"));
                }
            }
        }
    }
    html
}

/// Random combinations of tags and styles must neither panic nor lose
/// finite geometry.
#[test]
fn random_documents() {
    let mut rng = Random(0x1234_5678_9abc_def1);
    for round in 0..3000 {
        let doctype = if round % 2 == 0 {
            "<!DOCTYPE html>"
        } else {
            ""
        };
        let html = format!("{doctype}{}", random_html(&mut rng, PROPS, 40));
        let p = std::panic::catch_unwind(|| survives(&html)).unwrap_or_else(|_| panic!("{html}"));
        for b in &p.out.tree.boxes {
            // Text has no height of its own.
            let h = if b.kind == Kind::Text { 0.0 } else { b.h };
            let ok = [b.x, b.y, b.w, h].iter().all(|v| v.is_finite());
            assert!(ok && b.w >= 0.0 && h >= 0.0, "{b:?} in {html}");
        }
    }
}

/// Filled rectangles and text of a list that are visible inside `window`,
/// moved by `dy`. Leaves out what is transformed.
pub fn visible_parts(list: &DisplayList, window: Rect, dy: f32) -> Vec<[f32; 5]> {
    let mut clips = vec![Some(window)];
    let mut turned = 0;
    let mut out = Vec::new();
    for c in list.commands() {
        let now = clips.last().copied().flatten();
        let seen = |r: &Rect| {
            let r = Rect::new(r.x, r.y + dy, r.width, r.height);
            now.and_then(|w| crate::paint_box::intersect(w, r))
        };
        match c {
            Command::PushTransform(_) => turned += 1,
            Command::PopTransform => turned -= 1,
            Command::PushClipRect(r) => clips.push(seen(r)),
            Command::PushClipRoundedRect(i) => {
                clips.push(seen(&list.rounded_rects()[*i as usize].rect));
            }
            Command::PopClip => drop(clips.pop()),
            _ if turned > 0 => {}
            Command::FillRect(r, c) => {
                // Slivers come and go with rounding.
                if let Some(r) = seen(r).filter(|r| r.width > 0.1 && r.height > 0.1) {
                    let color = f32::from(c.r) + f32::from(c.g) / 256.0;
                    out.push([color, r.x, r.y, r.width, r.height]);
                }
            }
            Command::TextRun(i) => {
                let t = &list.text_runs()[*i as usize];
                let r = Rect::new(t.origin.x, t.origin.y - 4.0, t.width, 4.0);
                if seen(&r).is_some() {
                    // Also which ones, as a counter may just be off by one.
                    let sum =
                        |n: u32, g: &lean_paint::PositionedGlyph| (n * 7 + u32::from(g.id)) % 4093;
                    let n = list.glyphs(t).iter().fold(1, sum) as f32;
                    out.push([n, t.origin.x, t.origin.y + dy, t.width, 0.0]);
                }
            }
            _ => {}
        }
    }
    out
}

/// Whether two results of [`visible_parts`] are the same but for rounding
/// (baselines snap to whole pixels).
pub fn alike(a: &[[f32; 5]], b: &[[f32; 5]]) -> bool {
    let near = |(a, b): (&[f32; 5], &[f32; 5])| {
        (0..5).all(|i| (a[i] - b[i]).abs() < if i == 2 { 1.01 } else { 0.1 })
    };
    a.len() == b.len() && a.iter().zip(b).all(near)
}

/// Removes pieces as long as `bad` still fails, for readable reports.
pub fn smallest(mut parts: Vec<String>, mut bad: impl FnMut(&str) -> bool) -> String {
    let mut size = parts.len() / 2;
    while size > 0 {
        let mut i = 0;
        while i < parts.len() {
            let mut less = parts.clone();
            less.drain(i..(i + size).min(parts.len()));
            if bad(&less.concat()) {
                parts = less;
            } else {
                i += size;
            }
        }
        size /= 2;
    }
    parts.concat()
}

/// A part of a page shows the same as that part of a picture of all of it.
#[test]
fn windows_show_what_the_page_shows() {
    let mut rng = Random(99);
    let props: Vec<&str> = PROPS
        .iter()
        .copied()
        .filter(|p| !p.contains("fixed") && !p.contains("sticky"))
        .collect();
    let compare = |html: &str| {
        let p = raw(&format!("<!DOCTYPE html>{html}"));
        let (all, size) = (p.paint(), p.out.content_size());
        let mut y = 0.0;
        while y < size.height.min(9000.0) {
            let part = Rect::new(0.0, y, size.width, 300.0);
            let list = p.out.display_list(&fonts(), part);
            // Away from the edges, where rounding decides.
            let window = Rect::new(0.0, 1.0, size.width, 298.0);
            let got = visible_parts(&list, window, 0.0);
            let want = visible_parts(&all, window, -y);
            if !alike(&got, &want) {
                return Some(format!("at {y}: got {got:?}, want {want:?}"));
            }
            y += 201.0;
        }
        None
    };
    for _ in 0..150 {
        let mut parts = Vec::new();
        for _ in 0..70 + rng.below(100) {
            let steps = 1 + rng.below(6);
            let html = random_html(&mut rng, &props, steps);
            parts.extend(html.split_inclusive('>').map(str::to_owned));
            if rng.below(3) > 0 {
                let end = "</div></p></span></td></table><p style='background:red'>word";
                parts.push(end.into());
            }
        }
        if compare(&parts.concat()).is_some() {
            let html = smallest(parts, |h| compare(h).is_some());
            panic!("{}\nin {html}", compare(&html).unwrap_or_default());
        }
    }
}

/// Tiles of a scrolled window show the same as the window as a whole, and
/// scrolling only changes them where boxes stick.
#[test]
fn tiles_show_what_the_window_shows() {
    let rounds: u64 = std::env::var("ROUNDS").map_or(1500, |r| r.parse().unwrap());
    let mut rng = Random(4242);
    // Inline boxes that reach far out of their lines are cut off early.
    let mut props: Vec<&str> = PROPS.to_vec();
    props.retain(|p| !p.contains("padding"));
    for _ in 0..8 {
        props.extend([
            "position:sticky;top:0",
            "position:sticky;top:30px;bottom:9px;height:50px",
            "position:sticky;bottom:0;background:yellow",
            "height:900px",
        ]);
    }
    let compare = |html: &str| {
        let p = raw(&format!("<!DOCTYPE html>{html}"));
        let (size, width) = (p.out.content_size(), p.out.viewport.width);
        let mut before: Option<(Vec<StickyBox>, Vec<Vec<[f32; 5]>>)> = None;
        let last = (size.height - 400.0).clamp(0.0, 3000.0).floor();
        for scroll in [0.0, 130.0, 420.0, 1500.0].map(|y: f32| y.min(last)) {
            let viewport = Rect::new(0.0, scroll, width, 400.0);
            let sticky = p.out.sticky_boxes(&fonts(), viewport);
            let mut view = View::of(viewport);
            view.fixed = false;
            let whole = p.out.display_view(&fonts(), &view);
            let mut rows = Vec::new();
            for row in 0..12 {
                let y = row as f32 * 256.0;
                view.clip = Rect::new(0.0, y, width, 256.0);
                let list = p.out.display_view(&fonts(), &view);
                // Away from the edges, where rounding decides.
                let own = Rect::new(0.0, 1.0, width, 254.0);
                rows.push(visible_parts(&list, own, 0.0));
                let part = Rect::new(0.0, y + 1.0, width, 254.0);
                let inner = Rect::new(0.0, scroll + 1.0, width, 398.0);
                let Some(part) = crate::paint_box::intersect(part, inner) else {
                    continue;
                };
                let parts = |list: &DisplayList, by: f32, zone: f32| {
                    let own = Rect::new(part.x, part.y - by, part.width, part.height);
                    let mut all = visible_parts(list, own, 0.0);
                    all.iter_mut().for_each(|p| p[2] += by);
                    // What is just inside for one may be outside for the other.
                    let near =
                        |p: &[f32; 5], edge: f32| (4.0 - zone..zone).contains(&(p[2] - edge));
                    all.retain(|p| match p[4] {
                        0.0 => !near(p, part.y) && !near(p, part.bottom()),
                        h => h > zone - 3.0,
                    });
                    all
                };
                let same = |zone| alike(&parts(&list, y, zone), &parts(&whole, scroll, zone));
                if !same(6.0) && !same(8.0) {
                    let (got, want) = (parts(&list, y, 6.0), parts(&whole, scroll, 6.0));
                    return Some(format!("{scroll}, row {row}: got {got:?}, want {want:?}"));
                }
            }
            if let Some((old, was)) = &before {
                let touched = |i: usize| {
                    let y = i as f32 * 256.0;
                    let pairs = old.iter().zip(&sticky).filter(|(a, b)| a != b);
                    let mut all = pairs.flat_map(|(a, b)| [a, b]);
                    all.any(|r| r.top < y + 256.0 && r.bottom > y)
                };
                for i in (0..rows.len()).filter(|i| !touched(*i)) {
                    if !alike(&rows[i], &was[i]) {
                        let (a, b) = (&rows[i], &was[i]);
                        return Some(format!("{scroll}, row {i} changed: {a:?}, before {b:?}"));
                    }
                }
            }
            before = Some((sticky, rows));
        }
        None
    };
    for _ in 0..rounds {
        let mut parts = Vec::new();
        for _ in 0..1 + rng.below(12) {
            let steps = 1 + rng.below(8);
            let html = random_html(&mut rng, &props, steps);
            parts.extend(html.split_inclusive('>').map(str::to_owned));
        }
        if compare(&parts.concat()).is_some() {
            let html = smallest(parts, |h| compare(h).is_some());
            panic!("{}\nin {html}", compare(&html).unwrap_or_default());
        }
    }
}

/// Parses a page; `<template shadowrootmode>` makes shadow trees.
pub fn with_shadow_trees(html: &str) -> Document {
    let mut p = lean_dom::HtmlParser::new(&Default::default(), &Default::default());
    p.allow_shadow_roots(true);
    p.feed(html.as_bytes());
    let mut doc = p.finish();
    doc.update_slots();
    doc.take_slot_changes();
    doc.set_mutation_tracking(true);
    doc
}

/// A page that changes together with its document.
pub struct Live {
    pub doc: Document,
    sheets: lean_style::SheetSet,
    scoped: lean_style::ScopedSheets,
    pub styles: lean_style::StyleMap,
    pub page: LayoutResult,
    pub size: Size,
    /// Interrupts the layout, if there is one.
    stops: Option<Random>,
    states: ElementStates,
    /// Changes the top layer, if there is one.
    raises: Option<Random>,
    /// For scrollbars.
    room: f32,
}

/// Effects on whole boxes. Only some seeds have them, so that the documents
/// of the others stay as they are.
pub const EFFECTS: &[&str] = &[
    "filter:drop-shadow(3px 90px 2px red)",
    "filter:none",
    "backdrop-filter:blur(3px)",
    "mix-blend-mode:multiply",
    "mix-blend-mode:normal",
    "mask:linear-gradient(red,transparent)",
    "mask:none",
    "filter:grayscale(1);position:relative",
    "writing-mode:vertical-rl",
    "writing-mode:vertical-lr;text-orientation:upright",
    "writing-mode:sideways-lr",
    "writing-mode:vertical-lr;display:flex;inline-size:80px",
    "writing-mode:vertical-rl;display:grid;block-size:90px;overflow:auto",
    "writing-mode:horizontal-tb",
    "text-decoration:underline;text-underline-offset:150px",
    "text-underline-offset:auto",
    "box-decoration-break:clone;padding:0 9px;border:2px solid",
    "-webkit-text-stroke:40px red",
    "-webkit-text-stroke:0;-webkit-text-fill-color:blue",
];

const PAINT_PROPS: &[&str] = &[
    "color:green",
    "background:blue",
    "opacity:.7",
    "text-decoration:underline",
    "box-shadow:0 0 9px red",
    "outline:3px solid",
    "visibility:hidden",
    "cursor:pointer",
    "position:relative;z-index:2",
    "transform:translate(5px,5px)",
    "filter:blur(1px)",
    "isolation:isolate",
    "margin-top:30px",
    "margin-bottom:-9px",
    "font-size:20px",
    "display:none",
    "list-style:decimal",
    "counter-increment:x",
];

impl Live {
    pub fn new(html: &str) -> Self {
        // Some depend on the window; the others are as they were.
        let doc = with_shadow_trees(html);
        let mut cx = lean_style::StyleContext::new(800.0, 600.0);
        cx.scrollbar_room = room(html);
        let sheets = lean_style::collect_sheets(&doc, &cx);
        let mut scoped = lean_style::ScopedSheets::new();
        scoped.collect(&doc, &cx, None);
        let cx = cx.with_shadow(&scoped);
        let styles = lean_style::compute_styles_with(&doc, &cx, &sheets);
        let page = layout_document(&doc, &styles, &fonts(), &Pictures, Size::new(800.0, 600.0));
        Live {
            doc,
            sheets,
            scoped,
            styles,
            page,
            size: Size::new(800.0, 600.0),
            stops: None,
            states: ElementStates::default(),
            raises: None,
            room: room(html),
        }
    }

    /// Changes the top layer at random, or only what is not in the document
    /// any more.
    fn raise(&mut self) -> Vec<StyleChange> {
        let Some(rng) = &mut self.raises else {
            return Vec::new();
        };
        let doc = &mut self.doc;
        let mut changes = Vec::new();
        let state = |doc: &Document, n: NodeId| match doc.attr_by_name(n, "popover") {
            Some(_) => ElementState::POPOVER_OPEN,
            None => ElementState::MODAL,
        };
        let mut list: Vec<NodeId> = self.states.top_layer().to_vec();
        list.retain(|n| doc.is_alive(*n) && doc.is_connected(*n));
        for _ in 0..rng.below(3) {
            match rng.below(6) {
                0 | 1 if !list.is_empty() => {
                    let n = list.remove(rng.below(list.len()));
                    // Else it is one like any other element.
                    if doc.attr_by_name(n, "open").is_some() && rng.below(3) > 0 {
                        changes.push(StyleChange::attribute(doc, n, "open"));
                        let _ = doc.remove_attr(n, "open");
                    }
                }
                2 if !list.is_empty() => {
                    let n = list.remove(rng.below(list.len()));
                    list.push(n);
                }
                kind => {
                    let mut all = vec![doc.root()];
                    let mut next = 0;
                    while let Some(&n) = all.get(next) {
                        next += 1;
                        all.extend(doc.children(n));
                        all.extend(doc.shadow_root(n));
                    }
                    all.retain(|n| doc.is_element(*n));
                    let mut node = all[rng.below(all.len())];
                    if kind == 3 {
                        let new = doc.create_element("dialog");
                        let inside = doc.create_element(TAGS[rng.below(TAGS.len())]);
                        let text = doc.create_text(WORDS[rng.below(WORDS.len())]);
                        doc.append_child(inside, text).unwrap();
                        doc.append_child(new, inside).unwrap();
                        let style = PROPS[rng.below(PROPS.len())];
                        doc.set_attr(new, "style", style).unwrap();
                        let special = ["html", "head", "style"];
                        if special.contains(&doc.tag_name(node).unwrap_or("")) {
                            continue;
                        }
                        doc.set_attr(new, "open", "").unwrap();
                        doc.append_child(node, new).unwrap();
                        changes.push(StyleChange::inserted(new));
                        node = new;
                    } else if doc.attr_by_name(node, "popover").is_none() {
                        changes.push(StyleChange::attribute(doc, node, "popover"));
                        doc.set_attr(node, "popover", "").unwrap();
                    }
                    list.retain(|n| *n != node);
                    list.push(node);
                }
            }
        }
        let list: Vec<_> = list.into_iter().map(|n| (n, state(doc, n))).collect();
        changes.extend(self.states.set_top_layer(&list));
        if std::env::var_os("TREES").is_some() {
            println!("top layer {:?} {changes:?}", self.states.top_layer());
        }
        changes
    }

    /// Does `edit`, which returns what it changed.
    pub fn change(&mut self, edit: impl FnOnce(&mut Document) -> Vec<StyleChange>) -> Updated {
        let mut changes = edit(&mut self.doc);
        changes.extend(self.raise());
        for m in self.doc.take_mutations() {
            changes.extend(match m.kind {
                MutationKind::ShadowAttached => {
                    Some(StyleChange::ShadowAttached { host: m.target })
                }
                MutationKind::SlotChanged => Some(StyleChange::SlotChanged { slot: m.target }),
                _ => None,
            });
        }
        self.doc.take_slot_changes();
        let mut cx = lean_style::StyleContext::new(self.size.width, self.size.height);
        cx.scrollbar_room = self.room;
        if !self.scoped.fits(&cx) {
            self.scoped.collect(&self.doc, &cx, None);
        }
        self.scoped.update(&self.doc, &cx, &changes, None);
        let cx = cx.with_shadow(&self.scoped).with_states(&self.states);
        let done = self.styles.restyle(&self.doc, &cx, &self.sheets, &changes);
        let list = Change::list(&changes, &done);
        let (doc, styles) = (&self.doc, &self.styles);
        let Some(rng) = &mut self.stops else {
            return self
                .page
                .resize(doc, styles, &fonts(), &Pictures, self.size, &list);
        };
        let all = crate::slices::Inputs {
            doc,
            map: styles,
            fonts: &fonts(),
            images: &Pictures,
        };
        // From every chance to only a few of them, and sometimes something
        // else happens before the layout is finished.
        let often = 1 + rng.below(12);
        let most = [3, 1000][rng.below(2)];
        let mut list = &list[..];
        for _ in 0..most {
            let mut stop = || rng.below(often) == 0;
            let old = self.page.viewport();
            match crate::slices::advance(&mut self.page, &all, list, self.size, 0, &mut stop) {
                crate::Progress::Done(u) => return u,
                crate::Progress::Pending => {
                    assert_eq!(self.page.viewport(), old);
                    assert_eq!(self.page.pending_viewport(), Some(self.size));
                }
            }
            list = &[];
        }
        Updated::Nothing
    }

    /// Scrolls to some place.
    fn look(&mut self, y: f32, height: f32) {
        let near = Rect::new(0.0, y, self.size.width, height);
        let (doc, styles) = (&self.doc, &self.styles);
        self.page
            .show_near(doc, styles, &fonts(), &Pictures, near, &[]);
    }

    /// Finishes a layout that was interrupted.
    fn finish(&mut self) {
        let (doc, styles) = (&self.doc, &self.styles);
        self.page.update(doc, styles, &fonts(), &Pictures, &[]);
        assert!(self.page.pending_viewport().is_none());
    }

    /// How the page differs from one that is laid out from scratch.
    pub fn difference(&self) -> Option<String> {
        if self.page.pending_viewport().is_some() {
            return None;
        }
        let size = self.size;
        let skips = self.page.tree.skips.clone();
        let (doc, styles) = (&self.doc, &self.styles);
        let before = crate::follow::Before {
            scrolled: self.page.scrolled.clone(),
            page: self.page.page_scroll,
            picks: self.page.tree.ties.picks.clone(),
        };
        let (fonts_, no) = (fonts(), false);
        let fresh = crate::lay_out(doc, styles, &fonts_, &Pictures, size, no, skips, before).0;
        let (a, b) = (self.page.content_size(), fresh.content_size());
        let mut rects = [HashMap::new(), HashMap::new()];
        for (p, out) in [&self.page, &fresh].into_iter().zip(&mut rects) {
            for (i, b) in p.tree.boxes.iter().enumerate() {
                if b.node != 0 && b.kind != Kind::Text && b.extra & DEAD == 0 {
                    let (x, y) = p.tree.offset_to(i as u32, NONE);
                    let v: &mut Vec<_> = out.entry(b.node).or_default();
                    v.push([x, y, b.w, b.h]);
                }
            }
        }
        let [got, want] = rects;
        let trees = || match std::env::var_os("TREES") {
            Some(_) => format!("\ngot\n{}want\n{}", tree(&self.page), tree(&fresh)),
            None => String::new(),
        };
        for (n, w) in &want {
            let near = |g: &Vec<[f32; 4]>| {
                g.len() == w.len()
                    && g.iter()
                        .flatten()
                        .zip(w.iter().flatten())
                        .all(|(a, b)| (a - b).abs() < 0.1)
            };
            if !got.get(n).is_some_and(near) {
                let tag = NodeId::from_index(*n as usize).and_then(|n| self.doc.tag_name(n));
                return Some(format!(
                    "{tag:?} {n}: {:?}, want {w:?}{}",
                    got.get(n),
                    trees()
                ));
            }
        }
        if got.len() != want.len() {
            let more: Vec<_> = got.keys().filter(|n| !want.contains_key(n)).collect();
            return Some(format!("boxes of missing nodes {more:?}{}", trees()));
        }
        if (a.width - b.width).abs() > 0.1 || (a.height - b.height).abs() > 0.1 {
            return Some(format!("size {a:?}, want {b:?}{}", trees()));
        }
        let tops = |p: &LayoutResult| -> Vec<_> {
            let of = |id: u32| p.tree.boxes.get(id as usize).map(|b| [b.x, b.y, b.w, b.h]);
            let tops = p.tree.tops.iter();
            tops.map(|t| (t.node, of(t.id), of(t.behind))).collect()
        };
        let near = |a: Option<[f32; 4]>, b: Option<[f32; 4]>| {
            let near =
                |a: [f32; 4], b: [f32; 4]| a.iter().zip(&b).all(|(a, b)| (a - b).abs() < 0.1);
            a.is_some() == b.is_some() && a.zip(b).is_none_or(|(a, b)| near(a, b))
        };
        let (got, want) = (tops(&self.page), tops(&fresh));
        let same =
            |(a, b): (&(_, _, _), &(_, _, _))| a.0 == b.0 && near(a.1, b.1) && near(a.2, b.2);
        if got.len() != want.len() || !got.iter().zip(&want).all(same) {
            return Some(format!("top layer {got:?}, want {want:?}{}", trees()));
        }
        // Hit testing and scrolling see the same page.
        let view = Rect::new(0.0, 0.0, b.width, b.height);
        for i in 0..12u32 {
            let (x, y) = (
                (i * 67 % 300) as f32 + 9.3,
                i as f32 / 12.0 * b.height + 3.3,
            );
            let hit = |p: &LayoutResult| {
                let point = lean_paint::Point::new(x, y);
                let hit = p.hit_test(&self.doc, &fonts(), view, point);
                hit.map(|h| (h.node, h.cursor, h.scroll_node))
            };
            let near = [0.2, -0.2].map(|d| {
                let point = lean_paint::Point::new(x + d, y + d);
                let hit = fresh.hit_test(&self.doc, &fonts(), view, point);
                hit.map(|h| (h.node, h.cursor, h.scroll_node))
            });
            if hit(&self.page) != hit(&fresh) && near[0] == near[1] {
                let (got, want) = (hit(&self.page), hit(&fresh));
                return Some(format!("hit at {x} {y}: {got:?}, want {want:?}{}", trees()));
            }
        }
        let scrolls = |p: &LayoutResult| {
            let mut all = p.scroll_boxes();
            all.sort_by_key(|s| s.node);
            all
        };
        for (s, w) in scrolls(&self.page).iter().zip(&scrolls(&fresh)) {
            let d = |a: f32, b: f32| (a - b).abs() > 0.1;
            let size = d(s.content.width, w.content.width) || d(s.content.height, w.content.height);
            if s.node != w.node || size || d(s.rect.y, w.rect.y) {
                return Some(format!("{s:?}, want {w:?}"));
            }
        }
        let height = b.height.min(4000.0);
        for (y, h) in [(0.0, height), (0.0, 300.0), (height / 2.0, 300.0)] {
            let part = Rect::new(0.0, y, b.width, h);
            let window = Rect::new(0.0, 0.0, b.width, h);
            // What only touches the edge depends on rounding, wherever the
            // edge is.
            let seen = |p: &LayoutResult, edge: f32| {
                let mut all = visible_parts(&p.display_list(&fonts(), part), window, 0.0);
                all.retain(|p| p[2] > edge && p[2] < h - 2.4 - edge);
                all
            };
            let same = |edge| alike(&seen(&self.page, edge), &seen(&fresh, edge));
            if !same(2.6) && !same(4.1) {
                let (got, want) = (seen(&self.page, 2.6), seen(&fresh, 2.6));
                return Some(format!("at {y}: painted {got:?}, want {want:?}{}", trees()));
            }
        }
        None
    }
}

/// Changes something at random.
fn mutate(doc: &mut Document, rng: &mut Random, effects: bool) -> Vec<StyleChange> {
    let root = doc.document_element().unwrap();
    let nodes: Vec<NodeId> = doc
        .descendants(root)
        .filter(|n| {
            doc.ancestors(*n)
                .chain([*n])
                .any(|a| doc.tag(a) == Some(lean_dom::atoms::BODY))
        })
        .collect();
    let node = nodes[rng.below(nodes.len())];
    mutate_at(doc, rng, node, effects)
}

fn mutate_at(
    doc: &mut Document,
    rng: &mut Random,
    node: NodeId,
    effects: bool,
) -> Vec<StyleChange> {
    let element = doc.is_element(node);
    let tag = doc.tag(node);
    if element && rng.below(12) == 0 {
        let c = StyleChange::attribute(doc, node, "id");
        match doc.id(node) {
            Some(_) => drop(doc.remove_attr(node, "id")),
            None => doc.set_attr(node, "id", "x").unwrap(),
        }
        return vec![c];
    }
    if tag == Some(lean_dom::atoms::INPUT) && rng.below(2) == 0 {
        let name = ["value", "value", "value", "placeholder", "size", "type"][rng.below(6)];
        let c = StyleChange::attribute(doc, node, name);
        let word = WORDS[rng.below(WORDS.len())];
        let value = match name {
            "size" => ["3", "30"][rng.below(2)],
            "type" => ["text", "password", "submit", "checkbox"][rng.below(4)],
            _ => ["", "a", word][rng.below(3)],
        };
        doc.set_attr(node, name, value).unwrap();
        return vec![c];
    }
    match rng.below(8) {
        0 | 1 if doc.is_text(node) => {
            let text = WORDS[rng.below(WORDS.len())].repeat(1 + rng.below(12));
            doc.set_text(node, &text).unwrap();
            vec![StyleChange::text(node)]
        }
        2 if doc.tag(node) != Some(lean_dom::atoms::BODY) => {
            let gone = StyleChange::removed(doc, node).unwrap();
            doc.remove(node).unwrap();
            vec![gone]
        }
        3 | 4 if element => {
            let new = if rng.below(3) == 0 {
                doc.create_text(WORDS[rng.below(WORDS.len())])
            } else {
                let e = doc.create_element(TAGS[rng.below(TAGS.len())]);
                let t = doc.create_text(WORDS[rng.below(WORDS.len())]);
                doc.append_child(e, t).unwrap();
                e
            };
            let kids: Vec<_> = doc.children(node).collect();
            let at = kids.get(rng.below(kids.len() + 1)).copied();
            doc.insert_before(node, new, at).unwrap();
            vec![StyleChange::inserted(new)]
        }
        _ if element => {
            let c = StyleChange::attribute(doc, node, "style");
            let old = doc.attr_by_name(node, "style").unwrap_or("").to_owned();
            let props = if rng.below(4) == 0 {
                PROPS
            } else {
                match effects {
                    true => EFFECTS,
                    false => PAINT_PROPS,
                }
            };
            let more = props[rng.below(props.len())];
            let new = if rng.below(3) == 0 {
                more.to_owned()
            } else {
                format!("{old};{more}")
            };
            doc.set_attr(node, "style", &new).unwrap();
            vec![c]
        }
        _ => Vec::new(),
    }
}

/// Found earlier: line breaks moved twice, floats in what is not a box any
/// more, removed inline boxes that had been split, widths of columns, a page
/// that got lower, empty boxes that moved, pictures on lines that are cut off,
/// ratios, items inserted into something else, negative margins around floats.
const FOUND: [u64; 18] = [
    15_000_040_580,
    12_000_078_969,
    10_000_047_681,
    7_000_120_773,
    2_800_056_602,
    1_300_046_883,
    100_113_798,
    300_026_166,
    300_051_633,
    500_040_000,
    500_143_524,
    808_104,
    128_025,
    20_021_938,
    20_088_954,
    20_099_536,
    777_028_854,
    777_052_904,
];

/// The same since there are counters and several changes at once.
const FOUND_LATER: [u64; 39] = [
    7_322_788,
    7_186_548,
    5_013_170,
    5_102_905,
    5_115_365,
    17_012_529,
    17_026_612,
    17_084_154,
    18_060_909,
    34_017_338,
    34_026_527,
    34_031_293,
    34_055_661,
    36_029_112,
    61_019_364,
    62_040_205,
    62_054_629,
    62_060_263,
    230_026_589,
    230_042_850,
    450_012_108,
    450_068_162,
    460_024_411,
    460_025_947,
    460_044_265,
    470_069_553,
    480_010_650,
    900_057_302,
    900_069_593,
    910_024_891,
    910_031_479,
    910_045_689,
    910_078_471,
    930_057_057,
    4_000_039_641,
    4_100_068_813,
    4_300_020_759,
    80_000_081_112,
    80_001_122_533,
];

/// For documents with a top layer.
const BACKDROPS: &str = "<style>[style*=green]::backdrop{background:red;inset:10px} \
    ::placeholder{font-size:20px;text-decoration:underline} [style*=color]::placeholder{opacity:.5;color:red} \
    [style*=opacity]::backdrop{display:none} b::backdrop{position:absolute;border:3px solid} \
    li:popover-open{display:list-item} [style*=float]{position:absolute}</style>";

/// For documents with scrollbars that take room.
const BARS: &str = "<style>div{overflow:scroll} [style*=float]{overflow:auto;scrollbar-gutter:stable} \
    li{overflow:hidden scroll;scrollbar-width:thin} [style*=flex]{overflow:hidden;scrollbar-gutter:stable both-edges}\
    </style>";

/// Boxes in areas of a grid, and where they would be without insets.
const LETTERS: &str = "<style>div::first-letter,li::first-letter{color:red;font-size:2em}\
    p:first-letter{float:left;font-size:30px;padding:2px;text-transform:uppercase}\
    p+p::first-letter{float:none;margin:0 3px;text-decoration:underline;color:blue}\
    b::first-letter{color:green} li:hover::first-letter,.a::first-letter{font-size:9px}</style>";

const FIRST_LINES: &str =
    "<style>div::first-line,li::first-line{color:red;font-size:2em;background:lime}\
    p:first-line{font-size:30px;text-transform:uppercase;letter-spacing:2px}\
    p+p::first-line{text-decoration:underline;line-height:40px;color:blue}\
    td::first-line{font-weight:bold} li:hover::first-line,.a::first-line{font-size:9px}</style>";

/// Rules for white space, breaks and edges of lines.
const SPACES: &str = "<style>div{white-space:pre-wrap;text-align:right;tab-size:31px} \
    p{word-break:break-all;text-align-last:justify;hyphenate-character:'='} \
    ul{line-break:anywhere;white-space:break-spaces} li{word-break:keep-all;text-align:justify} \
    b{overflow-wrap:anywhere;text-box:trim-end cap alphabetic} pre{tab-size:3;text-align:center} \
    table{line-break:loose;text-transform:capitalize full-width}</style>";
/// Lines that end at their letters.
const TRIMS: &str = "<style>div{text-box:text} p{text-box:trim-end cap alphabetic} \
    b{text-box:ex} li:hover{text-box:trim-start}</style>";

/// Blocks that show some of their lines.
const CLAMPS: &str = "<style>div{line-clamp:3} p{max-height:50px;continue:collapse} \
    section{display:-webkit-box;-webkit-box-orient:vertical;-webkit-line-clamp:2} \
    ul{line-clamp:2 ' (more)'} li:hover{line-clamp:1} td{line-clamp:no-ellipsis 2} \
    article{text-overflow:'--';overflow:hidden;white-space:nowrap}</style>";

const GRIDS: &str = "<style>div{display:grid;position:relative;grid:20px auto/1fr [a] 2fr 30px;gap:3px;\
    justify-items:end;align-content:center} b,p+p,[style*=float]{position:absolute;grid-area:1/a/3/span 2} \
    ul{display:grid;grid-template-columns:repeat(auto-fit,50px);direction:rtl;position:relative} \
    li+li{position:absolute;grid-column:2;align-self:center;inset:auto 0} span{position:absolute;grid-row:2/3}\
    [style*=flex]{justify-content:space-between;align-items:safe center;position:relative}\
    i,p{order:-1;margin-left:-9px} b{order:2;align-self:safe end} pre{position:relative;order:1}</style>";

/// Grids that take the tracks of the ones around them.
const SUBGRIDS: &str = "<style>div{display:grid;grid:auto 20px/1fr [a] 2fr auto 30px;gap:5px 3px} \
    div>div,ul{display:grid;grid:subgrid/subgrid;padding:2px 3px;grid-column:span 3;border:1px solid} \
    div>div>div{direction:rtl;row-gap:9px;grid-row:span 2} ul{grid-auto-rows:7px;grid-template-rows:none} \
    div>p{grid-column:a/span 2} li+li{grid-area:2/2} b{display:inline-grid;grid-template-rows:subgrid}</style>";

/// Lanes, and subgrids with them.
const LANES: &str = "<style>div{display:grid-lanes;grid-template-columns:repeat(auto-fill,90px);gap:4px} \
    div>div{grid-template-columns:subgrid;grid-column:span 2} body>div{grid-lanes-direction:column fill-reverse} p+p{grid-column:2;position:relative} \
    ul{display:inline-grid-lanes;grid-template-rows:20px auto 30px;fit-tolerance:infinite;
    grid-lanes-direction:row track-reverse;padding:0 5px} li+li{grid-row:span 2} \
    div>div>div{display:grid;grid-template-rows:1fr 2fr} b{display:grid;grid:subgrid/subgrid} \
    [style*=flex]{flex-wrap:balance} span span{display:table-cell}</style>";

/// Blocks at a side of their containers, some with crossing lines.
const SIDES: &str = "<style>div{justify-items:center} [style*=width]{justify-self:safe end} li{justify-self:self-start;direction:rtl} \
    p{justify-self:stretch;writing-mode:vertical-rl} b{align-self:end;justify-self:left} ul{direction:rtl;height:30px;align-content:unsafe end} \
    span{align-self:center}</style>";

/// Items on common baselines in both directions, some with crossing lines.
const BASELINES: &str = "<style>div{display:grid;grid:auto 30px/auto 1fr auto;align-items:last baseline;padding:1px 3px} \
    p{justify-self:baseline;writing-mode:vertical-rl;margin:2px 4px} li{align-self:baseline;writing-mode:vertical-lr} \
    ul{display:inline-grid;justify-items:last baseline;grid-auto-flow:column} div>div{align-self:baseline;direction:rtl} \
    span{grid-row:span 2;font-size:20px} b{writing-mode:vertical-lr;text-orientation:sideways;margin:auto}</style>";

fn room(html: &str) -> f32 {
    if html.contains(BARS) {
        14.5
    } else {
        0.0
    }
}

/// Rules that refer to the window, for some of those where it changes.
fn sized(seed: u64) -> &'static str {
    if FOUND.contains(&seed) || FOUND_LATER.contains(&seed) {
        return "";
    }
    match seed % 8 {
        1 => "<style>html,body{height:100%} li{height:5vh} p+p{width:50vw} b{margin-left:3vmin}</style>",
        3 => "<style>div>div{height:40%} span{min-width:10vw} @media (min-width:600px){p{padding:5px} b{display:block}}</style>",
        6 => "<style>body{writing-mode:vertical-rl} p{writing-mode:horizontal-tb;margin-block:5px} b{position:relative;inset-inline-start:2px}</style>",
        5 => "<style>body{min-height:100vh;display:flex;flex-direction:column} div{max-height:50vh;writing-mode:vertical-rl}</style>",
        _ => "",
    }
}

/// Another size of the window, in every other document.
fn window(rng: &mut Random, old: Size, seed: u64) -> Size {
    if seed % 2 == 0 || FOUND.contains(&seed) || FOUND_LATER.contains(&seed) {
        return old;
    }
    match rng.below(6) {
        0 | 1 => Size::new(old.width, 300.0 + 37.0 * rng.below(20) as f32),
        2 | 3 => Size::new(150.0 + 53.0 * rng.below(20) as f32, old.height),
        4 => Size::new(800.0, 600.0),
        // As when someone drags the edge of the window.
        _ => Size::new(old.width + rng.below(29) as f32 - 14.0, old.height),
    }
}

/// Updates give the same page as laying it out again.
#[test]
fn updates_equal_full_layout() {
    random_updates(false);
}

/// Also if they are interrupted all the time, and changed meanwhile.
#[test]
fn interrupted_updates_equal_full_layout() {
    random_updates(true);
}

fn random_updates(interrupted: bool) {
    let rounds = std::env::var("ROUNDS").ok().and_then(|v| v.parse().ok());
    let first = std::env::var("SEED").ok().and_then(|v| v.parse().ok());
    let first: u64 = first.unwrap_or(1);
    let mut kinds = [0; 4];
    let mut failed = Vec::new();
    // The last ones were about the room for scrollbars, about aligned
    // content, about last baselines of grids inside of grids, about widths
    // that depend on the height of the window and about content that is left
    // out from then on.
    let last = [41_060_964, 71_092_858, 2_868_924, 9_258_531, 14_305_477];
    let known = FOUND.into_iter().chain(FOUND_LATER).chain(last);
    let known = known.filter(|_| rounds.is_none());
    for seed in known.chain(first..first + rounds.unwrap_or(150)) {
        let start = seed.wrapping_mul(0x9E37_79B9);
        // The same document again, with parts left out for a smaller report.
        let mut rng = Random(start);
        let calm = seed % 3 > 0;
        let props = if calm { &PROPS[..6] } else { PROPS };
        let mut parts = Vec::new();
        for _ in 0..3 + rng.below(12) {
            let steps = 1 + rng.below(6);
            let html = random_html(&mut rng, props, steps);
            parts.extend(html.split_inclusive('>').map(str::to_owned));
            parts.push("</div></p></span></td></table><p>some words".into());
        }
        let mut run = |html: &str, count: bool| {
            let mut rng = Random(start ^ 0xABCD);
            let mut sizer = Random(start ^ 0x1234);
            // Every fourth one in quirks mode.
            let doctype = if seed % 4 == 3 { "" } else { "<!DOCTYPE html>" };
            let sheet = if seed % 5 == 4 {
                "<style>li::marker{color:red} [style*=green]::marker{color:blue;content:'> '}</style>"
            } else {
                ""
            };
            let counters = if seed % 7 == 3 && !FOUND.contains(&seed) {
                "<style>p::before{content:counter(x) ' '} ul{counter-reset:x} b{counter-increment:x} \
                 li::after{content:counters(list-item,'.')}</style>"
            } else {
                ""
            };
            let raises = seed % 4 == 2 && !FOUND.contains(&seed) && !FOUND_LATER.contains(&seed);
            let bars = seed % 4 == 0 && !FOUND.contains(&seed) && !FOUND_LATER.contains(&seed);
            let letters = seed % 9 == 7 && !FOUND.contains(&seed) && !FOUND_LATER.contains(&seed);
            let grids = seed % 9 == 4 && !FOUND.contains(&seed) && !FOUND_LATER.contains(&seed);
            let more = match seed % 9 {
                _ if FOUND.contains(&seed) || FOUND_LATER.contains(&seed) => "",
                1 => SUBGRIDS,
                2 => LANES,
                0 => SIDES,
                3 => BASELINES,
                6 => [SPACES, TRIMS, CLAMPS][(seed / 9 % 3) as usize],
                5 | 8 => FIRST_LINES,
                _ => "",
            };
            let mut live = Live::new(&format!(
                "{doctype}{sheet}{counters}{more}{}{}{}{}{}<body>{html}",
                if grids { GRIDS } else { "" },
                if letters { LETTERS } else { "" },
                sized(seed),
                if raises { BACKDROPS } else { "" },
                if bars { BARS } else { "" }
            ));
            live.raises = raises.then_some(Random(start ^ 0x7095));
            live.stops = interrupted.then_some(Random(start ^ 0x5709));
            for step in 0..8 {
                let mut log = String::new();
                let before = lean_dom::serialize(&live.doc, live.doc.root());
                live.size = window(&mut sizer, live.size, seed);
                let size = live.size;
                let did = live.change(|doc| {
                    // Often nothing else happens.
                    if size != Size::new(800.0, 600.0) && rng.below(2) == 0 {
                        return Vec::new();
                    }
                    let mut c = mutate(doc, &mut rng, seed % 13 == 5);
                    // Often several things happen before anyone looks.
                    if seed % 6 == 1 && !FOUND.contains(&seed) {
                        for _ in 0..rng.below(5) {
                            c.extend(mutate(doc, &mut rng, seed % 13 == 5));
                        }
                    }
                    log = format!("{c:?}");
                    c
                });
                if count {
                    kinds[did as usize] += 1;
                }
                if step == 7 {
                    live.finish();
                }
                if seed % 3 == 1 && step > 1 {
                    live.look(sizer.below(1500) as f32, 100.0 + sizer.below(300) as f32);
                }
                if let Some(d) = live.difference() {
                    let after = lean_dom::serialize(&live.doc, live.doc.root());
                    return Some(format!(
                        "step {step}, {did:?} by {log} in {:?}: {d}\nfrom {before}\nto   {after}",
                        live.size
                    ));
                }
            }
            None
        };
        if run(&parts.concat(), true).is_some() {
            let html = smallest(parts, |h| run(h, false).is_some());
            failed.push(format!(
                "seed {seed}: {}",
                run(&html, false).unwrap_or_default()
            ));
            if failed.len() == 8 {
                break;
            }
        }
    }
    assert!(failed.is_empty(), "{}", failed.join("\n\n"));
    println!("nothing, repainted, relaid, rebuilt: {kinds:?}");
    assert!(kinds[1] > 0 && kinds[2] > kinds[3] / 4, "{kinds:?}");
}

/// Like [`random_html`], with shadow trees.
fn random_shadow_html(rng: &mut Random, props: &[&str], steps: usize) -> String {
    const SHEETS: &[&str] = &[
        ":host{display:block;border:2px solid red}",
        ":host{display:contents}",
        ":host{display:flex} ::slotted(*){margin:3px;color:green}",
        "::slotted(b){display:block} slot{color:blue}",
        "slot{display:block;background:yellow}",
        ":host::before{content:'before'} ::slotted(*)::after{content:'after'}",
        "li{display:list-item} div{background:red}",
    ];
    let mut html = String::new();
    for _ in 0..steps {
        html.push_str(&match rng.below(9) {
            0..=2 => random_html(rng, props, 4),
            3 | 4 => {
                let host = ["div", "span", "p", "section", "x-a"][rng.below(5)];
                let style = props[rng.below(props.len())];
                let sheet = match rng.below(2) {
                    0 => format!("<style>{}</style>", SHEETS[rng.below(SHEETS.len())]),
                    _ => String::new(),
                };
                let n = 1 + rng.below(4);
                let inside = random_shadow_html(rng, props, n);
                format!("<{host} style='{style}'><template shadowrootmode=open>{sheet}{inside}</template>")
            }
            5 | 6 => {
                let name = ["", "name=n", "name=m"][rng.below(3)];
                let fallback = ["", "fallback", "<b>fallback</b>"][rng.below(3)];
                format!("<slot {name}>{fallback}</slot>")
            }
            7 => {
                let (tag, slot) = (["b", "div", "li"][rng.below(3)], ["n", "m"][rng.below(2)]);
                format!("<{tag} slot={slot}>in a slot</{tag}>")
            }
            _ => ["</div>", "</span></x-a>", "</section></p>"][rng.below(3)].into(),
        });
    }
    html
}

/// Changes something at random in any tree, or how they are put together.
fn mutate_trees(doc: &mut Document, rng: &mut Random) -> Vec<StyleChange> {
    let root = doc.document_element().unwrap();
    let body = doc
        .children(root)
        .find(|n| doc.tag(*n) == Some(lean_dom::atoms::BODY));
    let mut all = vec![body.unwrap()];
    let mut next = 0;
    while let Some(&n) = all.get(next) {
        next += 1;
        if doc.tag(n) != Some(lean_dom::atoms::STYLE) {
            all.extend(doc.children(n));
            all.extend(doc.shadow_root(n));
        }
    }
    let is_root = |n: &NodeId| doc.is_shadow_root(*n);
    let roots: Vec<NodeId> = all.iter().copied().filter(is_root).collect();
    all.retain(|n| !roots.contains(n));
    let node = all[rng.below(all.len())];
    let set = |doc: &mut Document, n: NodeId, name: &str, value: Option<&str>| {
        let c = StyleChange::attribute(doc, n, name);
        match value {
            Some(v) => doc.set_attr(n, name, v).unwrap(),
            None => drop(doc.remove_attr(n, name)),
        }
        vec![c]
    };
    let name = [None, Some("n"), Some("m")][rng.below(3)];
    match rng.below(12) {
        0 | 1 if doc.is_element(node) => set(doc, node, "slot", name),
        2 | 3 => {
            let slots: Vec<NodeId> = all.iter().copied().filter(|n| doc.is_slot(*n)).collect();
            match slots.get(rng.below(slots.len())) {
                Some(&s) => set(doc, s, "name", name),
                None => Vec::new(),
            }
        }
        // A declarative root would be emptied.
        4 if doc.shadow_root(node).is_none() => {
            let slot_assignment = match rng.below(3) {
                0 => SlotAssignment::Manual,
                _ => SlotAssignment::Named,
            };
            let init = ShadowRootInit {
                slot_assignment,
                ..Default::default()
            };
            if let Ok(root) = doc.attach_shadow(node, init) {
                for i in 0..rng.below(4) {
                    let new = match rng.below(3) {
                        0 => doc.create_text(WORDS[rng.below(WORDS.len())]),
                        _ => doc.create_element(["slot", "slot", "p", "span"][rng.below(4)]),
                    };
                    if doc.is_slot(new) && i > 0 {
                        doc.set_attr(new, "name", "n").unwrap();
                    }
                    doc.append_child(root, new).unwrap();
                }
            }
            Vec::new()
        }
        5 | 6 => {
            // Something new at the top of a shadow tree, or next to a slot.
            let Some(&root) = roots.get(rng.below(roots.len())) else {
                return Vec::new();
            };
            let new = doc.create_element(["slot", "slot", "div", "b"][rng.below(4)]);
            let text = doc.create_text(WORDS[rng.below(WORDS.len())]);
            doc.append_child(new, text).unwrap();
            let inside: Vec<NodeId> = doc
                .descendants(root)
                .filter(|n| doc.is_element(*n))
                .collect();
            let (parent, at) = match inside.get(rng.below(inside.len() * 2 + 1)) {
                Some(&n) if doc.tag(n) != Some(lean_dom::atoms::STYLE) => (n, doc.first_child(n)),
                _ => (root, doc.last_child(root)),
            };
            doc.insert_before(parent, new, at).unwrap();
            vec![StyleChange::inserted(new)]
        }
        7 => {
            // In any order, and not all of them.
            let slot = doc
                .is_slot(node)
                .then(|| doc.containing_shadow_root(node))
                .flatten();
            let Some(host) = slot.and_then(|r| doc.shadow_host(r)) else {
                return Vec::new();
            };
            let mut kids: Vec<NodeId> = doc.children(host).filter(|_| rng.below(3) > 0).collect();
            kids.reverse();
            let _ = doc.assign_slot_nodes(node, &kids);
            Vec::new()
        }
        8 if Some(node) != body => {
            let to = all[rng.below(all.len())];
            let gone = StyleChange::removed(doc, node).unwrap();
            match doc.is_element(to) && doc.append_child(to, node).is_ok() {
                true => vec![gone, StyleChange::inserted(node)],
                false => Vec::new(),
            }
        }
        _ => mutate_at(doc, rng, node, false),
    }
}

/// Updates with shadow trees and slots give the same page as laying it out
/// again.
#[test]
fn shadow_updates_equal_full_layout() {
    let number = |name| std::env::var(name).ok().and_then(|v| v.parse::<u64>().ok());
    let (rounds, first) = (number("ROUNDS").unwrap_or(400), number("SEED").unwrap_or(1));
    let mut kinds = [0; 4];
    let mut failed = Vec::new();
    // These went wrong once: slots and hosts that enter the top layer while
    // what is in them changes, or with a space between parts of a table.
    for seed in (first..first + rounds).chain([5_058_511, 23_074_300, 2_871_481]) {
        let start = seed.wrapping_mul(0x9E37_79B9);
        let mut rng = Random(start);
        let props = if seed % 3 > 0 { &PROPS[..12] } else { PROPS };
        let mut parts = Vec::new();
        for _ in 0..2 + rng.below(6) {
            let steps = 1 + rng.below(6);
            let html = random_shadow_html(&mut rng, props, steps);
            parts.extend(html.split_inclusive('>').map(str::to_owned));
        }
        let counters = if seed % 5 == 2 {
            "<style>p::before{content:counter(x) ' '} b{counter-increment:x} \
             li::after{content:counters(list-item,'.')}</style>"
        } else {
            ""
        };
        let mut run = |html: &str, count: bool| {
            let mut rng = Random(start ^ 0xABCD);
            let mut sizer = Random(start ^ 0x1234);
            let raises = seed % 3 == 1;
            let mut live = Live::new(&format!(
                "<!DOCTYPE html>{counters}{}{}<body>{html}",
                sized(seed),
                if raises { BACKDROPS } else { "" }
            ));
            live.raises = raises.then_some(Random(start ^ 0x7095));
            if seed % 2 == 0 {
                live.stops = Some(Random(start ^ 0x5709));
            }
            for step in 0..8 {
                let mut log = String::new();
                let before = show(&live.doc, live.doc.root());
                let more = if seed % 4 == 1 { rng.below(4) } else { 0 };
                live.size = window(&mut sizer, live.size, seed);
                let did = live.change(|doc| {
                    let c = (0..=more).flat_map(|_| mutate_trees(doc, &mut rng));
                    let c: Vec<StyleChange> = c.collect();
                    log = format!("{c:?}");
                    c
                });
                if count {
                    kinds[did as usize] += 1;
                }
                if let Some(d) = live.difference() {
                    let after = show(&live.doc, live.doc.root());
                    return Some(format!(
                        "step {step}, {did:?} by {log} in {:?}: {d}\nfrom {before}\nto   {after}",
                        live.size
                    ));
                }
            }
            None
        };
        if run(&parts.concat(), true).is_some() {
            let html = smallest(parts, |h| run(h, false).is_some());
            let what = run(&html, false).unwrap_or_default();
            failed.push(format!("seed {seed}: {what}"));
            if failed.len() == 4 {
                break;
            }
        }
    }
    assert!(failed.is_empty(), "{}", failed.join("\n\n"));
    println!("nothing, repainted, relaid, rebuilt: {kinds:?}");
    assert!(kinds[2] > kinds[3], "{kinds:?}");
}

/// The composed tree with numbers, for reports.
fn show(doc: &Document, n: NodeId) -> String {
    let inside = |n| doc.children(n).map(|c| show(doc, c)).collect::<String>();
    let Some(tag) = doc.tag_name(n) else {
        return doc.text(n).map_or_else(|| inside(n), str::to_owned);
    };
    let attrs = ["slot", "name", "style"].iter().filter_map(|a| {
        let v = doc.attr_by_name(n, a)?;
        Some(format!(" {a}='{v}'"))
    });
    let root = doc
        .shadow_root(n)
        .map(|r| format!("#shadow({})", inside(r)));
    let (attrs, root) = (attrs.collect::<String>(), root.unwrap_or_default());
    format!("<{tag}:{}{attrs}>{root}{}</{tag}>", n.index(), inside(n))
}

/// Line breaks in a button whose content is centred, laid out twice.
#[test]
fn updates_of_absolute_buttons() {
    let mut l = Live::new(
        "<!DOCTYPE html><div><button style='position:absolute;columns:2;height:60px'><br>x</button></div>\
         <p id=p><a>some words</a></p>",
    );
    let root = l.doc.document_element().unwrap();
    let mut all = l.doc.descendants(root);
    let a = all
        .find(|n| l.doc.tag(*n) == Some(lean_dom::atoms::A))
        .unwrap();
    l.change(|doc| {
        let c = StyleChange::removed(doc, a).unwrap();
        doc.remove(a).unwrap();
        vec![c]
    });
    assert_eq!(l.difference(), None);
}

/// In quirks mode the body fills the window, and more with negative margins.
#[test]
fn updates_of_a_quirky_body() {
    let mut l =
        Live::new("<body style='margin-bottom:-9px'><div style='height:550px'></div><p id=p></p>");
    let root = l.doc.document_element().unwrap();
    let mut all = l.doc.descendants(root);
    let p = all
        .find(|n| l.doc.tag(*n) == Some(lean_dom::atoms::P))
        .unwrap();
    for h in ["20px", "45px", "80px", "10px"] {
        l.change(|doc| {
            let c = StyleChange::attribute(doc, p, "style");
            doc.set_attr(p, "style", &format!("margin:0;height:{h}"))
                .unwrap();
            vec![c]
        });
        assert_eq!(l.difference(), None, "{h}");
    }
}

/// Legends are special only as the first child of their fieldset.
#[test]
fn updates_of_legends() {
    for before in ["", "text ", "<i id=i>text</i>"] {
        let mut l = Live::new(&format!(
            "<!DOCTYPE html><fieldset>{before}<legend><p id=p></p><p>some words</p></legend>x</fieldset>"
        ));
        let root = l.doc.document_element().unwrap();
        let find = |l: &Live, id: &str| {
            let mut all = l.doc.descendants(root);
            all.find(|n| l.doc.attr(*n, lean_dom::atoms::ID) == Some(id))
        };
        let p = find(&l, "p").unwrap();
        l.change(|doc| {
            let c = StyleChange::attribute(doc, p, "style");
            doc.set_attr(p, "style", "margin-bottom:-9px").unwrap();
            vec![c]
        });
        assert_eq!(l.difference(), None, "after {before:?}");
        if let Some(i) = find(&l, "i") {
            l.change(|doc| {
                let c = StyleChange::removed(doc, i).unwrap();
                doc.remove(i).unwrap();
                vec![c]
            });
            assert_eq!(l.difference(), None, "without {before:?}");
        }
    }
}

#[test]
fn updates_reach_generated_text_without_a_box() {
    let mut l = Live::new("<!DOCTYPE html><p id=p>some<q style='display:contents'></q>");
    let root = l.doc.document_element().unwrap();
    let named = |n: &NodeId| l.doc.attr(*n, lean_dom::atoms::ID).is_some();
    let p = l.doc.descendants(root).find(named).unwrap();
    l.change(|doc| {
        let c = StyleChange::attribute(doc, p, "style");
        doc.set_attr(p, "style", "visibility:hidden").unwrap();
        vec![c]
    });
    assert_eq!(l.difference(), None);
}

#[test]
fn updates_drop_generated_content() {
    let css =
        "<style>.a::before{content:'before'} .b::after{content:'after';display:block}</style>";
    for (class, style) in [("a", ""), ("b", ""), ("a b", ""), ("a", "display:contents")] {
        let mut l = Live::new(&format!(
            "<!DOCTYPE html>{css}<div id=x class='{class}' style='{style}'><p>text</p></div><p>more"
        ));
        let root = l.doc.document_element().unwrap();
        let named = |n: &NodeId| l.doc.attr(*n, lean_dom::atoms::ID).is_some();
        let x = l.doc.descendants(root).find(named).unwrap();
        l.change(|doc| {
            let c = StyleChange::attribute(doc, x, "class");
            doc.remove_attr(x, "class").unwrap();
            vec![c]
        });
        assert_eq!(l.difference(), None, "{class} {style}");
    }
}

/// A slot goes, and with it the generated text of what was assigned to it.
#[test]
fn updates_drop_generated_content_of_slotted_nodes() {
    let mut l = Live::new(
        "<!DOCTYPE html><div style='display:grid'><template shadowrootmode=open><style>\
         ::slotted(*)::after{content:'after'}</style><p>x</p><slot><b></b></slot><p>y</p></template>\
         <i style='display:contents'></i></div><p>more",
    );
    let changes = |l: &mut Live, f: &dyn Fn(&mut Document, NodeId) -> StyleChange| {
        let host = l
            .doc
            .descendants(l.doc.root())
            .find(|n| l.doc.shadow_root(*n).is_some());
        let root = l.doc.shadow_root(host.unwrap()).unwrap();
        l.change(|doc| vec![f(doc, root)]);
        assert_eq!(l.difference(), None);
    };
    // The second time, the update knows the page.
    changes(&mut l, &|doc, root| {
        let p = doc.last_child(root).unwrap();
        let text = doc.create_text("z");
        doc.append_child(p, text).unwrap();
        StyleChange::Inserted { node: text }
    });
    changes(&mut l, &|doc, root| {
        let named = |n: &NodeId| doc.tag(*n) == Some(lean_dom::atoms::SLOT);
        let slot = doc.children(root).find(named).unwrap();
        let c = StyleChange::removed(doc, slot).unwrap();
        doc.detach(slot).unwrap();
        c
    });
}

/// Typing puts other text into the box that is there.
#[test]
fn typing_only_lays_out_the_field() {
    let html = "<!DOCTYPE html><div style='display:flex'><p>a</p><div><b>b</b>
         <input id=x placeholder=nothing style='padding:3px;height:40px'>
         <input id=y><textarea id=z style='width:90px'></textarea></div></div>";
    let mut l = Live::new(html);
    let root = l.doc.document_element().unwrap();
    let id = |doc: &Document, name: &str| {
        let is = |n: &NodeId| doc.attr(*n, lean_dom::atoms::ID) == Some(name);
        doc.descendants(root).find(is).unwrap()
    };
    let (x, y, z) = (id(&l.doc, "x"), id(&l.doc, "y"), id(&l.doc, "z"));
    let text = l.doc.create_text("");
    l.doc.append_child(z, text).unwrap();
    // The first layout of all knows nothing yet.
    for n in [x, y, x, y] {
        l.change(|doc| {
            let c = StyleChange::attribute(doc, n, "value");
            let new = format!("{}g", doc.attr_by_name(n, "value").unwrap_or(""));
            doc.set_attr(n, "value", &new).unwrap();
            vec![c]
        });
        assert_eq!(l.difference(), None);
    }
    let boxes = l.page.tree.boxes.len();
    for t in ["o", "one two three", "one two three four five six", ""] {
        l.change(|doc| {
            doc.set_text(text, t).unwrap();
            vec![StyleChange::text(text)]
        });
        assert_eq!(l.difference(), None);
    }
    // The control, a block, and its text; none when it is empty.
    assert!(l.page.tree.boxes.len() - boxes <= 10);
}

/// An element gets generated text like that of a child without a box.
#[test]
fn updates_tell_generated_content_of_children_apart() {
    let mut l = Live::new(
        "<!DOCTYPE html><style>.a::before{content:'before'}</style>\
         <p id=x><i class=a style='display:contents'></i>text</p>",
    );
    let root = l.doc.document_element().unwrap();
    let named = |n: &NodeId| l.doc.attr(*n, lean_dom::atoms::ID).is_some();
    let x = l.doc.descendants(root).find(named).unwrap();
    l.change(|doc| {
        let c = StyleChange::attribute(doc, x, "class");
        doc.set_attr(x, "class", "a").unwrap();
        vec![c]
    });
    assert_eq!(l.difference(), None);
}

/// What is only measured and then left out has no place, first or later.
#[test]
fn updates_leave_out_the_same() {
    let mut l = Live::new(
        "<!DOCTYPE html><style>div{writing-mode:vertical-rl;display:inline-block}</style>\
         <ul style='position:absolute;line-clamp:2'>super\u{ad}cali\u{ad}fragi\u{ad}listic words\
         <div>some <div>text",
    );
    l.size = Size::new(203.0, 600.0);
    l.change(|_| Vec::new());
    assert_eq!(l.difference(), None);
}

/// Text in the middle of a legend changes its width.
#[test]
fn updates_make_legends_wider() {
    let mut l = Live::new(
        "<!DOCTYPE html><fieldset><legend><p>a</p><p id=p>some</p><p>b</p></legend>x</fieldset>",
    );
    let root = l.doc.document_element().unwrap();
    let named = |n: &NodeId| l.doc.attr(*n, lean_dom::atoms::ID).is_some();
    let p = l.doc.descendants(root).find(named).unwrap();
    let text = l.doc.children(p).next().unwrap();
    l.change(|doc| {
        doc.set_text(text, "a few more words").unwrap();
        vec![StyleChange::text(text)]
    });
    assert_eq!(l.difference(), None);
}

/// Changes the style of `#x`, takes it out and puts it back, and does the same
/// with what is next to it. None of it needs a new layout of everything.
fn stays_local(html: &str) {
    let mut l = Live::new(&format!("<!DOCTYPE html>{html}"));
    let root = l.doc.document_element().unwrap();
    let named = |n: &NodeId| l.doc.attr(*n, lean_dom::atoms::ID).is_some();
    let x = l.doc.descendants(root).find(named).unwrap();
    let parent = l.doc.parent(x).unwrap();
    let all: Vec<NodeId> = l.doc.children(parent).collect();
    let mut check = |edit: &mut dyn FnMut(&mut Document) -> Vec<StyleChange>, what: &str| {
        let did = l.change(edit);
        assert_eq!(l.difference(), None, "{what} in {html}");
        let why = l.page.rebuilt_because();
        assert_ne!(did, Updated::Rebuilt, "{what} in {html}: {why:?}");
    };
    for node in std::iter::once(x).chain(all) {
        for style in ["height:33px", "width:41px", "display:none", "color:red", ""] {
            let mut edit = |doc: &mut Document| {
                if !doc.is_element(node) {
                    return Vec::new();
                }
                let old = doc.attr_by_name(node, "style").unwrap_or("").to_owned();
                let c = StyleChange::attribute(doc, node, "style");
                let base = old.split("/**/").next().unwrap_or("");
                doc.set_attr(node, "style", &format!("{base}/**/;{style}"))
                    .unwrap();
                vec![c]
            };
            check(&mut edit, style);
        }
        let mut next = None;
        let mut remove = |doc: &mut Document| {
            next = doc.next_sibling(node);
            let c = StyleChange::removed(doc, node).unwrap();
            doc.detach(node).unwrap();
            vec![c]
        };
        check(&mut remove, "removing");
        let mut insert = |doc: &mut Document| {
            doc.insert_before(parent, node, next).unwrap();
            vec![StyleChange::inserted(node)]
        };
        check(&mut insert, "inserting");
        let mut more = |doc: &mut Document| {
            let new: Vec<NodeId> = (0..3).map(|_| doc.create_element("div")).collect();
            for &n in &new {
                let text = doc.create_text("new");
                doc.append_child(n, text).unwrap();
                doc.insert_before(parent, n, Some(node)).unwrap();
            }
            new.into_iter().map(StyleChange::inserted).collect()
        };
        check(&mut more, "inserting more");
    }
}

#[test]
fn updates_of_items() {
    stays_local("<p>a<div style='display:flex'><b>one</b><i id=x>two</i><u>three</u></div><p>b");
    stays_local("<div style='display:flex'>loose<i id=x>two</i>text</div><p>b");
    stays_local(
        "<div style='display:grid;grid-template-columns:1fr 2fr'><p>one<p id=x>two<p>three</div>c",
    );
    stays_local(
        "<div style='display:flex;flex-direction:column;height:300px'><p>one\
         <p id=x style='flex:1'>two<p style='position:absolute'>three</div>",
    );
}

#[test]
fn updates_of_floats_and_pictures() {
    stays_local("<div>some text <img id=x src=a.png> more <b>text</b></div><p>b");
    stays_local("<div>some <i id=x style='float:left;width:50px'>float</i> more text</div><p>b");
    stays_local("<div><p>a</p><i id=x style='float:right'>float</i><p>b</p></div><p>c");
    stays_local("<div>a <i id=x style='position:absolute'>b</i> <u>c</u></div><p>c");
    stays_local("<div>a <i id=x style='display:inline-block'>b <s>c</s></i> d</div><p>c");
}

#[test]
fn updates_of_tables() {
    stays_local("<table><tr><td>a<td id=x>b b<td>c<tr><td colspan=3>d</table><p>e");
    stays_local("<table><tr><td>a<tr id=x><td>b b<tr><td>d</table><p>e");
    stays_local("<table><tr><td><p>a<p id=x>b b<p>c<td style='vertical-align:middle'>d</table>e");
    // Borders that meet are those of the table and of both neighbours.
    let style = "<style>table{border-collapse:collapse;border:3px solid} td{border:1px solid} \
        tr+tr{border-top:4px dotted}</style>";
    for table in [
        "<table><tr><td>a<td id=x>b b<td>c<tr><td colspan=3>d</table><p>e",
        "<table><tr><td>a<tr id=x><td>b b<tr><td>d</table><p>e",
        "<table><tbody><tr id=x><td>b b<tbody><tr><td>d</table><p>e",
        "<table><tr><td><p>a<p id=x>b b<p>c<td style='vertical-align:middle'>d</table>e",
    ] {
        stays_local(&format!("{style}{table}"));
    }
}

#[test]
fn updates_of_numbers() {
    stays_local("<ol><li>a<li id=x>b<li>c</ol><p>d");
    stays_local(
        "<style>p{counter-increment:n} p::before{content:counter(n) '. '}</style>\
         <div><p>a</p><p id=x>b</p><p>c</p></div><p>d</p>",
    );
    stays_local(
        "<style>li::after{content:counters(list-item,'.')}</style>\
         <ol><li>a<ol><li>x</ol><li id=x>b<ol><li>x<li>y</ol><li>c</ol><p>d",
    );
}

/// Margins, floats further up, and content that is cut off.
#[test]
fn updates_next_to_what_stays() {
    stays_local("<div><div><p>a</div><div><p id=x>b</div><div><div><p>c</div></div></div>d");
    stays_local(
        "<i style='float:left;height:60px'>f</i><p>a<p>b<p>c<div><p id=x>d</div>\
         <div><p style='clear:both'>e<p style='margin-top:-30px'>f</div>",
    );
    stays_local(
        "<div style='columns:2'><p>a a<p id=x>b b<div style='display:grid'><p>c</div></div>d",
    );
    stays_local(
        "<div style='-webkit-line-clamp:1;width:90px'>some words and more \
         <i id=x style='float:left'>f</i> <b style='position:absolute'>a</b></div>",
    );
}

/// Blocks at a side of their container are as wide as what is in them.
#[test]
fn updates_inside_blocks_at_a_side() {
    stays_local("<div style='justify-items:end'><div><p>a<p id=x>two words<p>c</div></div>d");
    stays_local("<div><div style='justify-self:center'><div><p id=x>two words</div></div></div>d");
}

/// Words that get longer make a box wider that has its width by a ratio.
#[test]
fn updates_inside_boxes_with_a_ratio() {
    let mut l = Live::new(
        "<!DOCTYPE html><div style='height:40px;aspect-ratio:1/4;min-width:auto'>\
         <p>a<p id=x style='width:20px'>a</div><p>b",
    );
    let x = l.doc.descendants(l.doc.root());
    let x = x
        .into_iter()
        .find(|n| l.doc.attr(*n, lean_dom::atoms::ID).is_some());
    let x = x.unwrap();
    for w in [90, 10, 200] {
        l.change(|doc| {
            let c = StyleChange::attribute(doc, x, "style");
            doc.set_attr(x, "style", &format!("width:{w}px")).unwrap();
            vec![c]
        });
        assert_eq!(l.difference(), None, "{w}");
    }
}

/// A page that changes all the time does not get larger and larger.
#[test]
fn updates_do_not_pile_up() {
    let text = "<p>some words</p>".repeat(50);
    let mut l = Live::new(&format!("<!DOCTYPE html><div id=x>{text}</div>"));
    let fresh = l.page.memory_usage();
    let root = l.doc.document_element().unwrap();
    let named = |n: &NodeId| l.doc.attr(*n, lean_dom::atoms::ID).is_some();
    let x = l.doc.descendants(root).find(named).unwrap();
    let mut rebuilt = 0;
    for i in 0..2000 {
        let did = l.change(|doc| {
            let c = StyleChange::attribute(doc, x, "style");
            doc.set_attr(x, "style", &format!("width:{}px", 100 + i % 7))
                .unwrap();
            vec![c]
        });
        rebuilt += usize::from(did == Updated::Rebuilt);
    }
    assert_eq!(l.difference(), None);
    assert!(rebuilt < 100, "{rebuilt} of 2000 rebuilt");
    let now = l.page.memory_usage();
    assert!(now < fresh + (1 << 20), "{fresh} -> {now} bytes");
    l.page.release_caches();
    assert!(l.page.memory_usage() < now);
}

/// A grid that was a subgrid has its own tracks, and spaces in a table stay
/// what they were when only boxes after them change.
#[test]
fn updates_of_former_subgrids_and_spaces_in_tables() {
    let grid = "<!DOCTYPE html><div style='display:inline-grid'><p>x</p>\
                <ul id=x style='display:grid;grid:subgrid/subgrid;grid-column:span 3'>word</ul>\
                <p style='width:450px'>some</p></div>";
    let table = "<!DOCTYPE html><pre><p style='display:table;float:left'> \
                 <b style='position:absolute'>x</b><i id=x></i><b>word</b></p></pre>";
    for (html, style) in [
        (
            grid,
            "display:grid;grid-template-columns:repeat(auto-fill,30px);min-width:50%",
        ),
        (table, "display:none"),
        (table, "display:block"),
        (table, "position:absolute"),
    ] {
        let mut l = Live::new(html);
        let root = l.doc.document_element().unwrap();
        let mut all = l.doc.descendants(root);
        let x = all
            .find(|n| l.doc.attr(*n, lean_dom::atoms::ID) == Some("x"))
            .unwrap();
        l.change(|doc| {
            let c = StyleChange::attribute(doc, x, "style");
            doc.set_attr(x, "style", style).unwrap();
            vec![c]
        });
        assert_eq!(l.difference(), None, "{style} in {html}");
    }
}
