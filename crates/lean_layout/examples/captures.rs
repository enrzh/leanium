//! What typical changes by scripts cost on saved pages:
//! `cargo run --release -p lean_layout --example captures -- [check] [all] PAGE...`
//!
//! A page is an HTML file with its style sheets inside. Files called
//! `name-0.html`, `name-1.html` and so on are states of one page: the first is
//! loaded, and then turned into the others the way its scripts did it. With
//! `check` every result is compared with doing everything again, with `all`
//! every single change is listed.

use std::collections::{BTreeMap, HashMap};
use std::time::Instant;

use lean_dom::{Document, NodeId};
use lean_layout::{
    layout_document, settle_containers, Change, LayoutResult, NoImages, Rect, Size, Updated,
};
use lean_paint::FontContext;
use lean_style::{
    collect_sheets, compute_styles_with, SheetSet, StyleChange, StyleContext, StyleMap,
};

const VIEW: Size = Size::new(1280.0, 800.0);
const ROUNDS: usize = 5;

fn cx() -> StyleContext<'static> {
    StyleContext::new(VIEW.width, VIEW.height)
}

fn ms(t: Instant) -> f64 {
    t.elapsed().as_secs_f64() * 1e3
}

fn median(mut v: Vec<f64>) -> f64 {
    v.sort_by(f64::total_cmp);
    v.get(v.len() / 2).copied().unwrap_or(f64::NAN)
}

struct Page {
    doc: Document,
    sheets: SheetSet,
    styles: StyleMap,
    layout: LayoutResult,
}

/// What one round of changes cost.
#[derive(Clone, Copy, Default)]
struct Cost {
    restyle: f64,
    settle: f64,
    update: f64,
    restyled: usize,
    changed: usize,
    rebuilt: Option<&'static str>,
}

struct Bench {
    fonts: FontContext,
    check: bool,
    list: bool,
    /// Changes are the first to a page.
    cold: bool,
}

impl Bench {
    fn load(&self, html: &str) -> (Page, [f64; 5]) {
        let doc = lean_dom::parse_html(html.as_bytes(), None);
        let cx = cx();
        let sheets = collect_sheets(&doc, &cx);
        let t = Instant::now();
        let mut styles = compute_styles_with(&doc, &cx, &sheets);
        let style = ms(t);
        let t = Instant::now();
        let mut layout = layout_document(&doc, &styles, &self.fonts, &NoImages, VIEW);
        let full = ms(t);
        let t = Instant::now();
        styles.restyle(&doc, &cx, &sheets, &[]);
        let engine = ms(t);
        let (mut settle, mut relayout) = (0.0, 0.0);
        settle_containers(
            &mut layout,
            &mut styles,
            &self.fonts,
            |s, sizes| {
                let t = Instant::now();
                let r = s.resize_containers(&doc, &cx, &sheets, sizes);
                settle += ms(t);
                r
            },
            |l, s, c| {
                let t = Instant::now();
                l.update(&doc, s, &self.fonts, &NoImages, c);
                relayout += ms(t);
            },
        );
        let page = Page {
            doc,
            sheets,
            styles,
            layout,
        };
        (page, [style, full, settle, relayout, engine])
    }

    fn apply(&self, p: &mut Page, changes: &[StyleChange]) -> Cost {
        let cx = cx();
        let mut cost = Cost::default();
        let t = Instant::now();
        let done = p.styles.restyle(&p.doc, &cx, &p.sheets, changes);
        cost.restyle = ms(t);
        (cost.restyled, cost.changed) = (done.restyled, done.changed.len());
        let list = Change::list(changes, &done);
        let t = Instant::now();
        let did = p
            .layout
            .update(&p.doc, &p.styles, &self.fonts, &NoImages, &list);
        cost.update = ms(t);
        if did == Updated::Rebuilt {
            cost.rebuilt = Some(p.layout.rebuilt_because().unwrap_or("?"));
        }
        let (doc, sheets) = (&p.doc, &p.sheets);
        settle_containers(
            &mut p.layout,
            &mut p.styles,
            &self.fonts,
            |s, sizes| {
                let t = Instant::now();
                let r = s.resize_containers(doc, &cx, sheets, sizes);
                cost.settle += ms(t);
                cost.restyled += r.restyled;
                r
            },
            |l, s, c| {
                let t = Instant::now();
                if l.update(doc, s, &self.fonts, &NoImages, c) == Updated::Rebuilt {
                    cost.rebuilt = Some(l.rebuilt_because().unwrap_or("?"));
                }
                cost.update += ms(t);
            },
        );
        if self.check {
            self.compare(p);
        }
        cost
    }

    fn compare(&self, p: &mut Page) {
        let cx = cx();
        let sizes = p.layout.container_sizes(&self.fonts);
        let mut fresh = compute_styles_with(&p.doc, &cx, &p.sheets);
        fresh.resize_containers(&p.doc, &cx, &p.sheets, &sizes);
        for n in p.doc.descendants(p.doc.root()) {
            assert!(
                p.styles.get(n).map(|s| &s.layout) == fresh.get(n).map(|s| &s.layout)
                    && p.styles.get(n).map(|s| &s.rare) == fresh.get(n).map(|s| &s.rare)
                    && p.styles.get(n).map(|s| &s.visual) == fresh.get(n).map(|s| &s.visual),
                "style of {:?} {:?}",
                p.doc.tag_name(n),
                p.doc.attr_by_name(n, "class")
            );
        }
        let new = layout_document(&p.doc, &p.styles, &self.fonts, &NoImages, VIEW);
        let (a, b) = (p.layout.content_size(), new.content_size());
        assert!(
            (a.width - b.width).abs() < 0.1 && (a.height - b.height).abs() < 0.1,
            "size {a:?}, want {b:?}"
        );
        for y in [0.0, b.height / 2.0] {
            let part = Rect::new(0.0, y, VIEW.width, VIEW.height);
            let runs = |l: &LayoutResult| {
                let list = l.display_list(&self.fonts, part);
                let mut v: Vec<[f32; 3]> = list
                    .text_runs()
                    .iter()
                    .map(|t| [t.origin.x, t.origin.y, t.width])
                    .collect();
                v.sort_by(|a, b| a.partial_cmp(b).unwrap());
                v
            };
            let (got, want) = (runs(&p.layout), runs(&new));
            let near = |(a, b): (&[f32; 3], &[f32; 3])| (0..3).all(|i| (a[i] - b[i]).abs() < 1.01);
            assert!(
                got.len() == want.len() && got.iter().zip(&want).all(near),
                "text at {y}"
            );
        }
    }
}

// ----- turning a document into another -----

/// Changes the children of `a` into those of `b` in another document.
fn morph(doc: &mut Document, a: NodeId, new: &Document, b: NodeId, out: &mut Vec<StyleChange>) {
    let key = |d: &Document, n: NodeId| (d.tag_name(n).map(str::to_owned), d.kind(n));
    let old: Vec<NodeId> = doc.children(a).collect();
    let want: Vec<NodeId> = new.children(b).collect();
    // The same at both ends, and what is in between is exchanged.
    let same = |doc: &Document, x: NodeId, y: NodeId| {
        let attr = |d: &Document, n, k| d.attr_by_name(n, k).map(str::to_owned);
        key(doc, x) == key(new, y) && attr(doc, x, "id") == attr(new, y, "id")
    };
    let most = old.len().min(want.len());
    let start = (0..most)
        .take_while(|&i| same(doc, old[i], want[i]))
        .count();
    let end = (0..most - start)
        .take_while(|&i| same(doc, old[old.len() - 1 - i], want[want.len() - 1 - i]))
        .count();
    for &n in &old[start..old.len() - end] {
        out.extend(StyleChange::removed(doc, n));
        doc.remove(n).unwrap();
    }
    let next = (end > 0).then(|| old[old.len() - end]);
    for &n in &want[start..want.len() - end] {
        let n = import(doc, new, n);
        doc.insert_before(a, n, next).unwrap();
        out.push(StyleChange::inserted(n));
    }
    let pairs = (0..start)
        .map(|i| (old[i], want[i]))
        .chain((1..=end).map(|i| (old[old.len() - i], want[want.len() - i])));
    for (x, y) in pairs.collect::<Vec<_>>() {
        if doc.is_text(x) {
            let t = new.text(y).unwrap_or("").to_owned();
            if doc.text(x) != Some(&t) {
                doc.set_text(x, &t).unwrap();
                out.push(StyleChange::text(x));
            }
        } else if doc.is_element(x) {
            let list = |d: &Document, n: NodeId| -> BTreeMap<String, String> {
                let name = |a: lean_dom::Atom| d.atom_str(a).to_owned();
                d.attrs(n)
                    .map(|a| (name(a.name), a.value.to_owned()))
                    .collect()
            };
            let (was, is) = (list(doc, x), list(new, y));
            for (k, v) in &is {
                if was.get(k) != Some(v) {
                    out.push(StyleChange::attribute(doc, x, k));
                    doc.set_attr(x, k, v).unwrap();
                }
            }
            for k in was.keys().filter(|k| !is.contains_key(*k)) {
                out.push(StyleChange::attribute(doc, x, k));
                doc.remove_attr(x, k).unwrap();
            }
            morph(doc, x, new, y, out);
        }
    }
}

fn import(doc: &mut Document, new: &Document, n: NodeId) -> NodeId {
    if let Some(t) = new.text(n).filter(|_| new.is_text(n)) {
        return doc.create_text(t);
    }
    let Some(tag) = new.tag_name(n) else {
        return doc.create_comment("");
    };
    let tag = doc.intern(tag);
    let e = doc.create_element_ns(new.namespace(n).unwrap(), tag);
    for a in new.attrs(n) {
        doc.set_attr(e, new.atom_str(a.name), a.value).unwrap();
    }
    for k in new.children(n) {
        let k = import(doc, new, k);
        doc.append_child(e, k).unwrap();
    }
    e
}

// ----- changes to any page -----

struct Random(u64);

impl Random {
    fn below(&mut self, n: usize) -> usize {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        (self.0 >> 20) as usize % n.max(1)
    }
}

type Edit = Box<dyn Fn(&mut Document) -> Vec<StyleChange>>;

fn set(node: NodeId, name: &'static str, value: String) -> Edit {
    Box::new(move |doc| {
        let c = StyleChange::attribute(doc, node, name);
        doc.set_attr(node, name, &value).unwrap();
        vec![c]
    })
}

/// Adds something to an attribute, for `class` and `style`.
fn add(doc: &Document, node: NodeId, name: &'static str, more: &str) -> Edit {
    let old = doc.attr_by_name(node, name).unwrap_or("").to_owned();
    let sep = if name == "style" { ";" } else { " " };
    set(node, name, format!("{old}{sep}{more}"))
}

fn insert(parent: NodeId, before: Option<NodeId>, html: String) -> Edit {
    Box::new(move |doc| {
        let nodes = doc.parse_fragment(parent, &html);
        for &n in &nodes {
            doc.insert_before(parent, n, before).unwrap();
        }
        nodes.into_iter().map(StyleChange::inserted).collect()
    })
}

fn remove(node: NodeId) -> Edit {
    Box::new(move |doc| {
        let c = StyleChange::removed(doc, node).unwrap();
        doc.remove(node).unwrap();
        vec![c]
    })
}

/// Changes of the document as a whole.
fn global(doc: &Document) -> Vec<(&'static str, Edit)> {
    let html = doc.document_element().unwrap();
    let find = |t: &str| {
        doc.descendants(html)
            .find(|n| doc.tag_name(*n) == Some(t) && doc.is_element(*n))
    };
    let body = find("body").unwrap();
    let main = find("main").unwrap_or(body);
    let known = "dark js-focus-visible vector-toc-not-available is-loaded";
    let cards = |n: usize| {
        let mut out = String::new();
        for i in 0..n / 5 {
            out += &format!(
                "<div class='card d-flex flex'><p>Text {i} with <a href='#'>a link</a></p></div>"
            );
        }
        out
    };
    let mut out = vec![
        (
            "unknown class on html",
            add(doc, html, "class", "w10-probe"),
        ),
        ("known classes on html", add(doc, html, "class", known)),
        (
            "unknown class on body",
            add(doc, body, "class", "w10-probe"),
        ),
        ("known classes on body", add(doc, body, "class", known)),
        ("data attribute on html", set(html, "data-w10", "1".into())),
        ("data attribute on body", set(body, "data-w10", "1".into())),
        (
            "custom property on html",
            add(doc, html, "style", "--w10-probe:1px"),
        ),
        (
            "known custom property on html",
            add(
                doc,
                html,
                "style",
                "--spacing:4.1px;--bgColor-default:#fefefe;--font-size-medium:15px",
            ),
        ),
        ("same class on html again", add(doc, html, "class", "")),
        (
            "insert 100 at the end of main",
            insert(main, None, cards(100)),
        ),
        (
            "insert 1000 at the end of main",
            insert(main, None, cards(1000)),
        ),
        (
            "insert 5000 at the end of body",
            insert(body, None, cards(5000)),
        ),
        (
            "insert 100 at the top of body",
            insert(body, doc.first_child(body), cards(100)),
        ),
    ];
    if let Some(theme) = doc.attr_by_name(html, "data-color-mode") {
        let to = if theme == "dark" { "light" } else { "dark" };
        out.push(("color mode", set(html, "data-color-mode", to.into())));
    }
    out
}

/// Changes somewhere on the page, as many as asked for.
fn local(page: &Page, n: usize) -> Vec<(&'static str, Edit)> {
    let doc = &page.doc;
    let shown = |n: &NodeId| {
        doc.ancestors(*n).chain([*n]).all(|a| {
            !doc.is_element(a)
                || page
                    .styles
                    .get(a)
                    .is_some_and(|s| s.layout.display != lean_style::Display::None)
        })
    };
    let html = doc.document_element().unwrap();
    let all: Vec<NodeId> = doc.descendants(html).filter(shown).collect();
    let texts: Vec<NodeId> = all
        .iter()
        .copied()
        .filter(|n| doc.is_text(*n) && !doc.text(*n).unwrap_or("").trim().is_empty())
        .collect();
    let elements: Vec<NodeId> = all
        .iter()
        .copied()
        .filter(|n| doc.is_element(*n) && *n != html && doc.tag_name(*n) != Some("body"))
        .filter(|n| doc.namespace(*n) == Some(lean_dom::Namespace::Html))
        .collect();
    let images: Vec<NodeId> = elements
        .iter()
        .copied()
        .filter(|n| doc.tag_name(*n) == Some("img"))
        .collect();
    let mut rng = Random(0x1234_5678_9abc_def1);
    let mut out: Vec<(&'static str, Edit)> = Vec::new();
    while out.len() < n {
        let e = elements[rng.below(elements.len())];
        let t = texts[rng.below(texts.len())];
        let kids: Vec<NodeId> = doc.children(e).collect();
        out.push(match out.len() % 12 {
            0 => {
                let text = format!("{} more", doc.text(t).unwrap_or(""));
                (
                    "text gets longer",
                    Box::new(move |doc| {
                        doc.set_text(t, &text).unwrap();
                        vec![StyleChange::text(t)]
                    }),
                )
            }
            1 => {
                let text = doc.text(t).unwrap_or("").replace(['0', '1', '2', '3'], "4");
                (
                    "text of the same size",
                    Box::new(move |doc| {
                        doc.set_text(t, &text).unwrap();
                        vec![StyleChange::text(t)]
                    }),
                )
            }
            2 => {
                let from = elements[rng.below(elements.len())];
                let class = doc.attr_by_name(from, "class").unwrap_or("active");
                let class = class.split_whitespace().next().unwrap_or("active");
                ("class of another element", add(doc, e, "class", class))
            }
            3 => ("color", add(doc, e, "style", "color:#123456")),
            4 => ("height", add(doc, e, "style", "height:37px")),
            5 => ("display:none", add(doc, e, "style", "display:none")),
            6 => ("aria attribute", set(e, "aria-expanded", "true".into())),
            7 => {
                let at = kids.get(rng.below(kids.len() + 1)).copied();
                let html = "<span class='Label'>new</span>".to_owned();
                ("insert a span", insert(e, at, html))
            }
            8 => ("remove an element", remove(e)),
            9 => {
                let parent = doc.parent(e).unwrap();
                let html = "<div><p>A few words</p></div>".to_owned();
                ("insert a block", insert(parent, doc.next_sibling(e), html))
            }
            10 => match images.get(rng.below(images.len())) {
                Some(&i) => ("size of a picture", set(i, "width", "33".into())),
                None => (
                    "transform",
                    add(doc, e, "style", "transform:translateY(3px)"),
                ),
            },
            _ => (
                "transform",
                add(doc, e, "style", "transform:translateY(2px)"),
            ),
        });
    }
    out
}

fn main() {
    let mut args: Vec<String> = std::env::args().skip(1).collect();
    let mut flag = |name: &str| {
        let n = args.len();
        args.retain(|a| a != name);
        args.len() < n
    };
    let (check, list) = (flag("check"), flag("all"));
    let cold = flag("cold");
    let bench = Bench {
        fonts: FontContext::new(),
        check,
        list,
        cold,
    };
    let mut pages: BTreeMap<String, Vec<String>> = BTreeMap::new();
    for a in &args {
        let name = a.trim_end_matches(".html");
        let name = name.rsplit_once('-').map_or(name, |n| n.0);
        pages.entry(name.to_owned()).or_default().push(a.clone());
    }
    for (name, mut files) in pages {
        files.sort();
        let read = |f: &String| std::fs::read_to_string(f).expect("a file");
        let html: Vec<String> = files.iter().map(read).collect();
        let short = name.rsplit('/').next().unwrap_or("");
        println!("===== {short}");
        bench.load(&html[0]);
        let mut runs: Vec<[f64; 5]> = Vec::new();
        let mut steps: Vec<Vec<Cost>> = Vec::new();
        for _ in 0..ROUNDS {
            let (mut page, times) = bench.load(&html[0]);
            runs.push(times);
            let mut costs = Vec::new();
            for next in &html[1..] {
                let next = lean_dom::parse_html(next.as_bytes(), None);
                let mut changes = Vec::new();
                let (a, b) = (page.doc.root(), next.root());
                morph(&mut page.doc, a, &next, b, &mut changes);
                costs.push(bench.apply(&mut page, &changes));
            }
            steps.push(costs);
        }
        let of = |i: usize| median(runs.iter().map(|r| r[i]).collect());
        let (style, full) = (of(0), of(1));
        let (page, _) = bench.load(&html[0]);
        println!(
            "style {style:.2} ms, layout {full:.2} ms, containers: style {:.2} ms ({:.1}%), layout {:.2} ms; engine {:.2} ms; {} elements, {} styles",
            of(2),
            of(2) / style * 100.0,
            of(3),
            of(4),
            page.styles.element_count(),
            page.styles.memory_usage().distinct_styles,
        );
        let (mut updated, _) = bench.load(&html[0]);
        let before = updated.layout.memory_usage();
        let t = updated.doc.document_element().unwrap();
        let all = Change::Style(t, lean_style::Damage::Relayout);
        updated.layout.update(
            &updated.doc,
            &updated.styles,
            &bench.fonts,
            &NoImages,
            &[all],
        );
        println!(
            "layout keeps {} KB, {} KB once something changed",
            before / 1024,
            updated.layout.memory_usage() / 1024
        );
        let print = |what: &str, all: Vec<Cost>| {
            let m = |f: &dyn Fn(&Cost) -> f64| median(all.iter().map(f).collect());
            let c = all[0];
            println!(
                "  {what:34} restyle {:7.3} ms ({:5} matched, {:5} changed), settle {:7.3} ms, update {:7.3} ms = {:4.0}% {}",
                m(&|c| c.restyle),
                c.restyled,
                c.changed,
                m(&|c| c.settle),
                m(&|c| c.update),
                m(&|c| c.update) / full * 100.0,
                c.rebuilt.map_or(String::new(), |r| format!("REBUILT: {r}")),
            );
        };
        for i in 0..html.len() - 1 {
            print(
                &format!("scripts, step {}", i + 1),
                steps.iter().map(|s| s[i]).collect(),
            );
        }
        let mut costs: Vec<Vec<Cost>> = Vec::new();
        let names: Vec<&str> = global(&page.doc).iter().map(|e| e.0).collect();
        for i in 0..names.len() {
            let mut all = Vec::new();
            for _ in 0..ROUNDS {
                let (mut page, _) = bench.load(&html[0]);
                let edit = global(&page.doc).swap_remove(i).1;
                let changes = edit(&mut page.doc);
                all.push(bench.apply(&mut page, &changes));
            }
            print(names[i], all.clone());
            costs.push(all);
        }
        // Small changes one after the other, each to a page as it was.
        const LOCAL: usize = 240;
        let names: Vec<&str> = local(&page, LOCAL).iter().map(|e| e.0).collect();
        let mut kinds: BTreeMap<&str, Vec<Cost>> = BTreeMap::new();
        let mut why: HashMap<&str, usize> = HashMap::new();
        for (i, name) in names.iter().enumerate() {
            let (mut page, _) = bench.load(&html[0]);
            let edit = local(&page, i + 1).pop().unwrap().1;
            // What is known about the page comes from the first change to it.
            if !bench.cold {
                let t = page.doc.document_element().unwrap();
                let first = set(t, "data-w10", "0".into())(&mut page.doc);
                bench.apply(&mut page, &first);
                let warm = Change::Style(t, lean_style::Damage::Relayout);
                page.layout
                    .update(&page.doc, &page.styles, &bench.fonts, &NoImages, &[warm]);
            }
            let changes = edit(&mut page.doc);
            let c = bench.apply(&mut page, &changes);
            if bench.list {
                print(name, vec![c]);
            }
            if let Some(r) = c.rebuilt {
                *why.entry(r).or_default() += 1;
            }
            kinds.entry(name).or_default().push(c);
        }
        let mut rebuilt = 0;
        for (name, all) in &kinds {
            let n = all.iter().filter(|c| c.rebuilt.is_some()).count();
            rebuilt += n;
            let m = |f: &dyn Fn(&Cost) -> f64| median(all.iter().map(f).collect());
            println!(
                "  {name:28} restyle {:7.3} ms, update {:7.3} ms = {:4.0}%, {n} of {} rebuilt",
                m(&|c| c.restyle),
                m(&|c| c.update),
                m(&|c| c.update) / full * 100.0,
                all.len(),
            );
        }
        let all: Vec<Cost> = kinds.into_values().flatten().collect();
        let small = all.iter().filter(|c| c.update < full * 0.1).count();
        println!(
            "  local changes: {rebuilt} of {} rebuilt ({:.0}%), {small} below 10% of a full layout",
            all.len(),
            rebuilt as f64 / all.len() as f64 * 100.0,
        );
        let mut why: Vec<_> = why.into_iter().collect();
        why.sort_by_key(|w| std::cmp::Reverse(w.1));
        for (r, n) in why {
            println!("    {n:4} {r}");
        }
    }
}
