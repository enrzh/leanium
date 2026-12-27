//! Incremental styling gives the same result as styling from scratch.

use std::collections::HashMap;
use std::rc::Rc;

use lean_dom::{parse_html, Document, NodeId};
use lean_style::*;

struct Rng(u64);

impl Rng {
    fn below(&mut self, n: usize) -> usize {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        (self.0 % n as u64) as usize
    }
    fn pick<'a>(&mut self, all: &[&'a str]) -> &'a str {
        all[self.below(all.len())]
    }
    fn chance(&mut self, percent: usize) -> bool {
        self.below(100) < percent
    }
}

const TAGS: &[&str] = &[
    "div", "p", "span", "ul", "li", "a", "b", "input", "fieldset", "legend", "table", "td",
    "option", "h2", "bdi", "textarea", "select", "progress",
];
const CLASSES: &[&str] = &["c0", "c1", "c2", "c3", "c4", "C5", "c6", "late"];
const VARS: &[&str] = &["--a", "--b", "--reg"];

fn compound(r: &mut Rng, depth: usize) -> String {
    let mut s = String::new();
    if r.chance(35) {
        s.push_str(r.pick(TAGS));
    }
    if r.chance(45) {
        s.push_str(&format!(".{}", r.pick(CLASSES)));
    }
    if r.chance(6) {
        s.push_str(&format!("#i{}", r.below(4)));
    }
    if r.chance(35) || s.is_empty() {
        s.push_str(&match r.below(if depth > 2 { 17 } else { 24 }) {
            0 => ":first-child".into(),
            1 => ":last-child".into(),
            2 => ":only-child".into(),
            3 => ":nth-child(2n+1)".into(),
            4 => ":nth-last-child(2)".into(),
            5 => r
                .pick(&[
                    ":first-of-type",
                    ":last-of-type",
                    ":only-of-type",
                    ":nth-of-type(2n)",
                ])
                .into(),
            6 => ":empty".into(),
            7 => "[data-x]".into(),
            8 => "[data-x~='1' i]".into(),
            9 => r
                .pick(&[
                    ":hover",
                    ":active",
                    ":focus",
                    ":focus-within",
                    ":focus-visible",
                    ":target",
                    ":user-invalid",
                ])
                .into(),
            10 => r
                .pick(&[
                    ":checked",
                    ":required",
                    ":optional",
                    ":read-only",
                    ":read-write",
                    ":placeholder-shown",
                    ":valid",
                    ":invalid",
                    ":in-range",
                    ":out-of-range",
                    ":default",
                    ":indeterminate",
                ])
                .into(),
            11 => ":disabled".into(),
            12 => ":enabled".into(),
            13 => ":link".into(),
            14 => r
                .pick(&[
                    ":dir(rtl)",
                    ":dir(ltr)",
                    ":lang(de)",
                    ":heading",
                    ":heading(2, 3)",
                ])
                .into(),
            15 => r
                .pick(&[":root", ":visited", "[class~=c1]", "[style]"])
                .into(),
            16 => format!(".{}", r.pick(CLASSES)),
            17 | 18 => format!(":not({})", list(r, depth + 1)),
            19 | 20 => format!(":is({})", list(r, depth + 1)),
            21 => format!(":nth-child(2n of {})", list(r, depth + 1)),
            _ if depth == 0 => {
                let lead = r.pick(&["", "> ", "+ ", "~ "]);
                format!(":has({lead}{})", complex(r, depth + 2))
            }
            _ => ":where(p, .c2)".into(),
        });
    }
    s
}

fn complex(r: &mut Rng, depth: usize) -> String {
    let mut s = compound(r, depth);
    let n = [0, 0, 1, 1, 2][r.below(5)];
    for _ in 0..n {
        s.push_str(r.pick(&[" ", " ", " > ", " + ", " ~ "]));
        s.push_str(&compound(r, depth));
    }
    s
}

fn list(r: &mut Rng, depth: usize) -> String {
    let n = 1 + r.below(2);
    (0..n)
        .map(|_| complex(r, depth))
        .collect::<Vec<_>>()
        .join(", ")
}

fn declarations(r: &mut Rng) -> String {
    let n = 1 + r.below(3);
    (0..n)
        .map(|_| {
            let k = r.below(9);
            match r.below(27) {
                19 => format!("--reg: {k}px"),
                20 => "margin-right: var(--reg)".into(),
                21 => format!("display: {}", r.pick(&["contents", "list-item", "grid"])),
                22 => format!("float: {}; clear: both", r.pick(&["left", "none"])),
                24 => format!("container-type: {}", r.pick(&["size", "inline-size"])),
                25 => format!("container: {} / size", r.pick(&["one", "two"])),
                26 => format!(
                    "{}: {k}{}",
                    r.pick(&["width", "font-size"]),
                    r.pick(&["cqw", "cqh"])
                ),
                0 => format!("color: rgb({k},0,0)"),
                1 if k % 3 == 0 => format!("line-height: {}%", 95 + k),
                1 => format!("font-size: {}%", 95 + k),
                2 => format!("width: {k}{}", ["em", "lh"][k as usize % 2]),
                3 => format!("height: {k}{}", ["rem", "rlh"][k as usize % 2]),
                4 => format!("{}: {k}px", r.pick(VARS)),
                5 => format!("margin-left: var({}, 3px)", r.pick(VARS)),
                6 => "vertical-align: inherit".into(),
                7 => format!(
                    "padding: {}",
                    r.pick(&["inherit", "1px", "var(--a, inherit)"])
                ),
                8 => format!("display: {}", r.pick(&["none", "flex", "block", "inline"])),
                9 => format!("margin-inline-start: {k}px"),
                10 => format!("direction: {}", r.pick(&["rtl", "ltr"])),
                11 => format!("top: {k}px !important"),
                12 => format!("background-color: rgb(0,{k},0)"),
                13 => format!("opacity: 0.{k}"),
                14 => format!("border-top: {k}px solid"),
                15 => "position: absolute".into(),
                16 => format!("vertical-align: {k}px"),
                17 => format!("cursor: {}", r.pick(&["pointer", "text"])),
                18 => format!("content: '{k}'"),
                _ => format!("z-index: {k}"),
            }
        })
        .collect::<Vec<_>>()
        .join("; ")
}

fn stylesheet(r: &mut Rng) -> String {
    let mut css =
        String::from("@property --reg { syntax: '*'; inherits: false; initial-value: 1px }\n");
    for _ in 0..40 {
        let mut sel = list(r, 0);
        if r.chance(12) {
            sel = format!(
                "{}{}",
                complex(r, 0),
                r.pick(&["::before", "::after", "::marker"])
            );
        }
        let nested = if r.chance(15) {
            format!(
                "; {}&{} {{ {} }}",
                r.pick(&["", ".c1 ", "> "]),
                r.pick(&["", ":hover", " .c2"]),
                declarations(r)
            )
        } else {
            String::new()
        };
        let mut rule = format!("{sel} {{ {}{nested} }}\n", declarations(r));
        if r.chance(15) {
            let name = r.pick(&["", "", "one"]);
            let (axis, k) = (r.pick(&["min-width", "max-width", "height"]), r.below(3));
            rule = format!("@container {name} ({axis}: {k}00px) {{ {rule} }}\n");
        }
        if r.chance(15) {
            let start = match r.below(5) {
                0 => String::new(),
                _ => format!("({}) ", list(r, 1)),
            };
            let end = match r.chance(40) {
                true => format!("to ({}{})", r.pick(&["", "> ", ":scope "]), complex(r, 1)),
                false => String::new(),
            };
            let own = r.pick(&[
                "",
                "z-index: 7;",
                ":scope { top: 9px }",
                "> * { left: 9px }",
            ]);
            rule = format!("@scope {start}{end} {{ {own} {rule} }}\n");
            if r.chance(20) {
                rule = format!("@scope ({}) {{ {rule} }}\n", complex(r, 1));
            }
        }
        // `rem` changes restyle everything; keep them out of most rules.
        css.push_str(&rule);
    }
    css
}

fn subtree(r: &mut Rng, depth: usize) -> String {
    let tag = r.pick(TAGS);
    let mut s = format!("<{tag}");
    if r.chance(60) {
        s.push_str(&format!(" class='{} {}'", r.pick(CLASSES), r.pick(CLASSES)));
    }
    if r.chance(10) {
        s.push_str(&format!(" id=i{}", r.below(4)));
    }
    if r.chance(10) {
        s.push_str(" href=x data-x='1 2'");
    }
    s.push('>');
    if depth < 5 {
        for _ in 0..r.below(4) {
            s.push_str(&subtree(r, depth + 1));
        }
    }
    if r.chance(20) {
        s.push('t');
    }
    s + &format!("</{tag}>")
}

struct Page {
    doc: Document,
    states: ElementStates,
}

impl Page {
    fn elements(&self) -> Vec<NodeId> {
        let root = self.doc.root();
        self.doc
            .descendants(root)
            .filter(|&n| self.doc.is_element(n))
            .collect()
    }

    fn body(&self) -> NodeId {
        let all = self.elements();
        *all.iter()
            .find(|&&n| self.doc.tag_name(n) == Some("body"))
            .unwrap()
    }

    /// An element at or below the body.
    fn some(&self, r: &mut Rng) -> NodeId {
        let body = self.body();
        let mut all: Vec<_> = self
            .doc
            .descendants(body)
            .filter(|&n| self.doc.is_element(n))
            .collect();
        all.push(body);
        all[r.below(all.len())]
    }

    fn build(&mut self, r: &mut Rng, depth: usize) -> NodeId {
        let n = self.doc.create_element(r.pick(TAGS));
        if r.chance(60) {
            let c = format!("{} {}", r.pick(CLASSES), r.pick(CLASSES));
            self.doc.set_attr(n, "class", &c).unwrap();
        }
        if depth < 3 {
            for _ in 0..r.below(3) {
                let c = self.build(r, depth + 1);
                self.doc.append_child(n, c).unwrap();
            }
        }
        n
    }

    fn remove(&mut self, n: NodeId) -> StyleChange {
        for d in self.doc.descendants(n).collect::<Vec<_>>() {
            self.states.remove(d);
        }
        self.states.remove(n);
        StyleChange::removed(&self.doc, n).unwrap()
    }

    /// Changes something and returns what to report.
    fn mutate(&mut self, r: &mut Rng) -> Vec<StyleChange> {
        let n = self.some(r);
        let body = self.body();
        match r.below(17) {
            0..=4 => {
                let c = StyleChange::attribute(&self.doc, n, "class");
                let classes = (0..r.below(4))
                    .map(|_| r.pick(CLASSES))
                    .collect::<Vec<_>>()
                    .join(" ");
                self.doc.set_attr(n, "class", &classes).unwrap();
                vec![c]
            }
            5 | 6 => {
                let name = r.pick(&[
                    "id",
                    "data-x",
                    "dir",
                    "lang",
                    "href",
                    "disabled",
                    "checked",
                    "hidden",
                    "style",
                    "border",
                    "open",
                    "class",
                    "headingoffset",
                    "headingreset",
                    "type",
                    "required",
                    "readonly",
                    "value",
                    "max",
                    "placeholder",
                    "contenteditable",
                    "selected",
                ]);
                let c = StyleChange::attribute(&self.doc, n, name);
                if r.chance(30) {
                    self.doc.remove_attr(n, name).unwrap();
                } else {
                    let v = match name {
                        "id" => format!("i{}", r.below(4)),
                        "dir" => r.pick(&["rtl", "ltr", "auto", "x"]).into(),
                        "lang" => r.pick(&["de", "en"]).into(),
                        "style" => declarations(r),
                        "type" => r.pick(&["number", "text", "checkbox", "email"]).into(),
                        "value" | "contenteditable" => r.pick(&["", "3", "x"]).into(),
                        _ => r.below(3).to_string(),
                    };
                    self.doc.set_attr(n, name, &v).unwrap();
                }
                vec![c]
            }
            7 | 8 => {
                let new = self.build(r, 0);
                let kids: Vec<_> = self.doc.children(n).collect();
                let before = (!kids.is_empty() && r.chance(70)).then(|| kids[r.below(kids.len())]);
                self.doc.insert_before(n, new, before).unwrap();
                vec![StyleChange::inserted(new)]
            }
            9 if n != body => {
                let c = self.remove(n);
                self.doc.remove(n).unwrap();
                vec![c]
            }
            10 if n != body => {
                let to = self.some(r);
                if to == n || self.doc.ancestors(to).any(|a| a == n) {
                    return vec![];
                }
                let c = StyleChange::removed(&self.doc, n).unwrap();
                let first = self.doc.first_child(to).filter(|f| *f != n && r.chance(50));
                self.doc.insert_before(to, n, first).unwrap();
                vec![c, StyleChange::inserted(n)]
            }
            11 => {
                let t = self.doc.create_text(r.pick(&["", "x", "\u{5d0}"]));
                self.doc.append_child(n, t).unwrap();
                vec![StyleChange::inserted(t)]
            }
            12 => {
                let texts: Vec<_> = self
                    .doc
                    .children(n)
                    .filter(|&c| self.doc.is_text(c))
                    .collect();
                let Some(&t) = texts.first() else {
                    return vec![];
                };
                if r.chance(50) {
                    self.doc
                        .set_text(t, r.pick(&["", "y", "1\u{5d0}"]))
                        .unwrap();
                    return vec![StyleChange::text(t)];
                }
                let c = StyleChange::removed(&self.doc, t).unwrap();
                self.doc.remove(t).unwrap();
                vec![c]
            }
            13 => self.states.set_hovered(&self.doc, Some(n)),
            14 => self.states.set_focused(&self.doc, Some(n), r.chance(50)),
            15 => match r.below(3) {
                0 => self.states.set_target(Some(n)),
                1 => self.states.set_active(&self.doc, Some(n)),
                _ => self
                    .states
                    .set_checked(n, [None, Some(true), Some(false)][r.below(3)])
                    .into_iter()
                    .collect(),
            },
            _ => {
                let c = StyleChange::attribute(&self.doc, body, "link");
                if r.chance(20) {
                    self.doc
                        .set_attr(body, "link", r.pick(&["red", "blue"]))
                        .unwrap();
                }
                vec![c]
            }
        }
    }
}

fn same(a: Option<&Rc<ComputedStyle>>, b: Option<&Rc<ComputedStyle>>) -> bool {
    match (a, b) {
        (Some(a), Some(b)) => {
            a.text == b.text
                && a.layout == b.layout
                && a.visual == b.visual
                && a.rare == b.rare
                && VARS
                    .iter()
                    .all(|v| a.custom_property(v) == b.custom_property(v))
        }
        (None, None) => true,
        _ => false,
    }
}

/// The same without the numbers of the containers, which depend on history.
fn alike(a: Option<&Rc<ComputedStyle>>, b: Option<&Rc<ComputedStyle>>) -> bool {
    let plain = |s: &Rc<ComputedStyle>| {
        let mut s = (**s).clone();
        Rc::make_mut(&mut s.text).container = 0;
        Rc::new(s)
    };
    match (a, b) {
        (Some(x), Some(y)) if x.text.container != y.text.container => {
            same(Some(&plain(x)), Some(&plain(y)))
        }
        (a, b) => same(a, b),
    }
}

/// The same but for custom properties.
fn shown_alike(a: Option<&Rc<ComputedStyle>>, b: Option<&Rc<ComputedStyle>>) -> bool {
    match (a, b) {
        (Some(a), Some(b)) => {
            a.text == b.text && a.layout == b.layout && a.visual == b.visual && a.rare == b.rare
        }
        (None, None) => true,
        _ => false,
    }
}

/// The lines of the debug output that differ.
fn difference(a: Option<&Rc<ComputedStyle>>, b: Option<&Rc<ComputedStyle>>) -> String {
    let (a, b) = (format!("{a:#?}"), format!("{b:#?}"));
    let pairs = a.lines().zip(b.lines()).filter(|(a, b)| a != b).take(6);
    pairs
        .map(|(a, b)| format!("{} / {}; ", a.trim(), b.trim()))
        .collect()
}

type Snapshot = HashMap<NodeId, [Option<Rc<ComputedStyle>>; 5]>;

fn snapshot(page: &Page, map: &StyleMap) -> Snapshot {
    let all = page.elements();
    all.into_iter()
        .map(|n| {
            (
                n,
                [
                    map.get(n).cloned(),
                    map.before(n).cloned(),
                    map.after(n).cloned(),
                    map.marker(n).cloned(),
                    map.backdrop(n).cloned(),
                ],
            )
        })
        .collect()
}

fn check(page: &Page, map: &StyleMap, fresh: &StyleMap, what: &str) {
    for n in page.elements() {
        for (k, a, b) in [
            ("style", map.get(n), fresh.get(n)),
            ("before", map.before(n), fresh.before(n)),
            ("after", map.after(n), fresh.after(n)),
            ("marker", map.marker(n), fresh.marker(n)),
            ("backdrop", map.backdrop(n), fresh.backdrop(n)),
        ] {
            assert!(
                alike(a, b),
                "{k} of {n:?} <{:?} {:?}>: {}\n{what}",
                page.doc.tag_name(n),
                page.doc.attr_by_name(n, "class"),
                difference(a, b),
            );
        }
    }
    assert_eq!(map.element_count(), fresh.element_count(), "{what}");
    assert_eq!(map.top_layer(), fresh.top_layer(), "{what}");
}

/// Rules about the top layer.
fn top_rules(r: &mut Rng) -> String {
    let own = |r: &mut Rng| {
        r.pick(&[
            ":modal",
            ":popover-open",
            ":open",
            ":not(:modal)",
            ":fullscreen",
        ])
    };
    let rule = |r: &mut Rng, end: &str| {
        let (around, inside) = (complex(r, 1), complex(r, 1));
        let s = match r.below(5) {
            0 => format!("{around} {}", own(r)),
            1 => format!("{} {inside}", own(r)),
            2 => format!("{inside}:has({})", own(r)),
            3 => format!("{} + {inside}", own(r)),
            _ => own(r).into(),
        };
        format!("{s}{end} {{ {} }}\n", declarations(r))
    };
    let mut css: String = (0..4).map(|_| rule(r, "")).collect();
    css.push_str(&rule(r, "::backdrop"));
    css.push_str(&format!("::backdrop {{ {} }}\n", declarations(r)));
    css
}

/// Another top layer: some elements stay in it, others come and go.
fn change_top_layer(page: &mut Page, r: &mut Rng) -> Vec<StyleChange> {
    let mut changes = Vec::new();
    let mut top = page.states.top_layer().to_vec();
    match r.below(6) {
        0 => top.clear(),
        1 if !top.is_empty() => drop(top.remove(r.below(top.len()))),
        2 if !top.is_empty() => {
            let n = top.remove(r.below(top.len()));
            top.insert(r.below(top.len() + 1), n);
        }
        _ => {
            let n = page.some(r);
            if r.chance(80) {
                for name in ["popover", "open"] {
                    changes.push(StyleChange::attribute(&page.doc, n, name));
                    page.doc.set_attr(n, name, "").unwrap();
                }
            }
            if !top.contains(&n) {
                top.insert(r.below(top.len() + 1), n);
            }
        }
    }
    let all: Vec<_> = top
        .into_iter()
        .map(|n| match page.doc.tag_name(n) {
            _ if n.index() % 3 == 0 => (n, ElementState::FULLSCREEN),
            Some("dialog") => (n, ElementState::MODAL),
            _ => (n, ElementState::POPOVER_OPEN),
        })
        .collect();
    changes.extend(page.states.set_top_layer(&all));
    changes
}

fn run(seed: u64, steps: usize, quirks: bool, skip_hidden: bool) -> (usize, usize) {
    let mut r = Rng(seed.wrapping_mul(0x9e37_79b9_7f4a_7c15) | 1);
    let mut css = stylesheet(&mut r);
    // In some, the window gets another size now and then.
    let mut sizer = Rng(seed ^ 0x5151_5151 | 1);
    let resizes = seed % 3 == 1;
    if resizes {
        let rule = |r: &mut Rng, what: &str| format!("{} {{ {what} }}\n", complex(r, 0));
        css.push_str(&rule(&mut sizer, "width: 10vw; --a: 3vh"));
        css.push_str(&rule(&mut sizer, "font-size: 2vmin"));
        css.push_str(&rule(
            &mut sizer,
            "height: calc(1em + 2svh); vertical-align: 1cqw",
        ));
        css.push_str("p::before { content: 'x'; margin: 1vmax }");
        let media = rule(&mut sizer, "color: rgb(9,9,9)");
        css.push_str(&format!("@media (min-width: 650px) {{ {media} }}"));
    }
    // In some, elements enter and leave the top layer.
    let mut layer = Rng(seed ^ 0x7070_7070 | 1);
    let has_top = seed % 4 == 3;
    if has_top {
        css.push_str(&top_rules(&mut layer));
    }
    let mut html = String::from(if quirks { "" } else { "<!doctype html>" });
    html.push_str(&format!("<style>{css}</style><body>"));
    for _ in 0..12 {
        html.push_str(&subtree(&mut r, 0));
    }
    if has_top {
        for _ in 0..3 {
            html.push_str(&format!("<dialog>{}</dialog>", subtree(&mut layer, 3)));
        }
    }
    let mut page = Page {
        doc: parse_html(html.as_bytes(), Some("utf-8")),
        states: ElementStates::new(),
    };
    let mut base = StyleContext {
        skip_hidden,
        threads: 1,
        ..StyleContext::new(800.0, 600.0)
    };
    let mut cache = SheetCache::default();
    let mut sheets = cache.collect(&page.doc, &base, None);
    // In others, sheets come and go.
    let extra: Vec<String> = (0..if seed % 3 == 2 { 4 } else { 0 })
        .map(|i| {
            let rule = |r: &mut Rng| format!("{} {{ {} }}\n", list(r, 0), declarations(r));
            let layer = if i == 3 {
                "@layer x { p { top: 1px } }"
            } else {
                ""
            };
            let media = format!("@media (width > 1px) {{ {} }}", rule(&mut sizer));
            format!("{}{}{media}{layer}", rule(&mut sizer), rule(&mut sizer))
        })
        .collect();
    let mut kept = Vec::new();
    let mut map = compute_styles_with(&page.doc, &base.clone().with_states(&page.states), &sheets);
    let (mut matched, mut full) = (0, 0);
    let mut sizes: Vec<ContainerSize> = Vec::new();
    for step in 0..steps {
        let old = snapshot(&page, &map);
        if resizes && sizer.chance(50) {
            let size = |r: &mut Rng| 500.0 + 100.0 * r.below(4) as f32;
            base.viewport = (size(&mut sizer), size(&mut sizer));
        }
        let count = if r.chance(5) { 30 } else { 1 + r.below(3) };
        let mut changes: Vec<_> = (0..count).flat_map(|_| page.mutate(&mut r)).collect();
        let top_before = page.states.top_layer().to_vec();
        if has_top && layer.chance(60) {
            changes.extend(change_top_layer(&mut page, &mut layer));
        }
        if !extra.is_empty() && sizer.chance(40) {
            let last = extra.get(sizer.below(5)).map(|s| &**s);
            kept.push(std::mem::replace(
                &mut sheets,
                cache.collect(&page.doc, &base, last),
            ));
        }
        let cx = base.clone().with_states(&page.states);
        let result = map.restyle(&page.doc, &cx, &sheets, &changes);
        let parallel = StyleContext {
            threads: 3,
            ..cx.clone()
        };
        // As the map does: nodes may get their number again.
        for c in &changes {
            if let StyleChange::Removed { nodes, .. } = c {
                sizes.retain(|s| !nodes.contains(&s.node));
            }
        }
        let mut fresh = compute_styles_with(
            &page.doc,
            if step % 4 == 0 { &parallel } else { &cx },
            &sheets,
        );
        fresh.resize_containers(&page.doc, &cx, &sheets, &sizes);
        let what = format!("seed {seed} step {step} {changes:?}\n{css}");
        check(&page, &map, &fresh, &what);
        if result.full {
            full += 1;
        } else {
            matched += result.restyled * 100 / fresh.element_count();
        }

        // The result lists exactly what differs from before.
        let mut listed: HashMap<NodeId, Damage> = HashMap::new();
        for (n, d) in &result.changed {
            assert!(
                listed.insert(*n, *d).is_none(),
                "{n:?} listed twice, {what}"
            );
        }
        for (n, now) in snapshot(&page, &map) {
            let moved = changes.iter().any(|c| match c {
                StyleChange::Inserted { node } => {
                    *node == n || page.doc.ancestors(n).any(|a| a == *node)
                }
                _ => false,
            });
            if moved {
                continue;
            }
            let was = old.get(&n);
            let differs = was.is_none_or(|w| (0..5).any(|i| !same(w[i].as_ref(), now[i].as_ref())));
            let visible = now[0].is_some();
            if visible {
                // What asks for the size of a container may be listed though
                // it is as before.
                let is = listed.contains_key(&n);
                let asks = css.contains("cq") || css.contains("@container");
                let raised = top_before.contains(&n) && map.top_layer().contains(&n);
                // Below the top of the page, custom properties that nothing
                // looks at change without a word.
                let silent = was.is_some_and(|w| (0..5).all(|i| shown_alike(w[i].as_ref(), now[i].as_ref())));
                let fine = differs == is || is && (asks || raised) || silent && !is;
                assert!(fine, "{n:?} {what}");
            }
            if let (Some(Some(a)), Some(b), Some(d)) = (was.map(|w| &w[0]), &now[0], listed.get(&n))
            {
                if a.layout.display != b.layout.display || a.text.font_size != b.text.font_size {
                    assert_eq!(*d, Damage::Relayout);
                }
            }
        }

        // Now and then, layout finds other sizes.
        if r.chance(30) {
            let is = |n: &NodeId| {
                let s = map.get(*n);
                s.is_some_and(|s| s.rare.container_type != ContainerType::Normal)
            };
            let mut size = |node| ContainerSize {
                node,
                width: 100.0 * r.below(3) as f32,
                height: 100.0 * r.below(3) as f32,
            };
            sizes = page
                .elements()
                .into_iter()
                .filter(is)
                .map(&mut size)
                .collect();
            map.resize_containers(&page.doc, &cx, &sheets, &sizes);
            let mut fresh = compute_styles_with(&page.doc, &cx, &sheets);
            fresh.resize_containers(&page.doc, &cx, &sheets, &sizes);
            check(&page, &map, &fresh, &format!("resized, {what}"));
        }
    }
    (matched / (steps - full).max(1), full)
}

/// Another range of documents: `SEED=5000 cargo test ...`.
fn first_seed() -> u64 {
    std::env::var("SEED").map_or(1, |v| v.parse().unwrap())
}

fn seeds() -> u64 {
    if cfg!(debug_assertions) {
        60
    } else {
        600
    }
}

#[test]
fn random_changes_match_a_full_run() {
    let mut share = 0;
    for seed in first_seed()..first_seed() + seeds() {
        share += run(seed, 25, seed % 5 == 0, false).0;
    }
    println!(
        "{} % of the elements matched again on average",
        share / seeds() as usize
    );
}

#[test]
fn random_changes_with_hidden_elements_skipped() {
    for seed in first_seed()..first_seed() + seeds() / 2 {
        run(seed + 10_000, 25, seed % 5 == 0, true);
    }
}

#[test]
fn the_top_layer() {
    let css = "body { color: rgb(1,0,0); opacity: .5 } dialog { color: rgb(2,0,0) }
        ::backdrop { z-index: 3 } #m::backdrop { background-color: rgb(4,0,0) }
        #m:modal { top: 5px } :popover-open { left: 6px } :open { right: 7px }";
    let html = format!(
        "<!doctype html><style>{css}</style><body><dialog id=m><p id=in>x</dialog><dialog id=n open>y</dialog>\
         <div id=p popover style='display: contents; position: relative'>z</div><b id=b popover=manual>u</b><i>v</i>"
    );
    let mut doc = parse_html(html.as_bytes(), None);
    let sheets = collect_sheets(&doc, &context());
    let id = |doc: &Document, id: &str| {
        let mut all = doc.descendants(doc.root());
        all.find(|n| doc.attr_by_name(*n, "id") == Some(id))
            .unwrap()
    };
    let [m, n, p, b] = ["m", "n", "p", "b"].map(|i| id(&doc, i));
    let mut states = ElementStates::new();
    let mut map = compute_styles_with(&doc, &context().with_states(&states), &sheets);
    let display = |map: &StyleMap, n| map.get(n).unwrap().layout.display;
    assert_eq!(
        [m, n, b].map(|n| display(&map, n)),
        [Display::None, Display::Block, Display::None]
    );
    assert!([m, n, p, b].iter().all(|n| map.backdrop(*n).is_none()));
    let right = |map: &StyleMap, n| map.get(n).unwrap().layout.right.clone();
    assert_eq!(
        right(&map, n),
        LengthOrAuto::Length(LengthPercentage::Px(7.0))
    );

    // In they go.
    let (modal, popover) = (ElementState::MODAL, ElementState::POPOVER_OPEN);
    let mut changes = vec![StyleChange::attribute(&doc, m, "open")];
    doc.set_attr(m, "open", "").unwrap();
    let top = [(m, modal), (p, popover), (b, popover)];
    changes.extend(states.set_top_layer(&top));
    assert!(states.set_top_layer(&top).is_empty());
    let r = map.restyle(&doc, &context().with_states(&states), &sheets, &changes);
    assert!(!r.full && r.restyled <= 5, "{r:?}");
    assert_eq!(map.top_layer(), [m, p, b]);
    let style = |map: &StyleMap, n| map.get(n).unwrap().clone();
    let s = style(&map, m);
    assert_eq!(
        (s.layout.display, s.layout.position),
        (Display::Block, Position::Fixed)
    );
    assert_eq!(
        s.layout.top,
        LengthOrAuto::Length(LengthPercentage::Px(5.0))
    );
    assert!(s.layout.overlay && !style(&map, n).layout.overlay);
    // What is on top is out of flow and has a box.
    let s = style(&map, p);
    assert_eq!(
        (s.layout.display, s.layout.position),
        (Display::Block, Position::Absolute)
    );
    let back = map.backdrop(m).unwrap();
    assert_eq!(
        back.visual.background_color,
        Color::Rgba(Rgba::rgb(4, 0, 0))
    );
    assert_eq!(
        (back.layout.z_index, back.layout.position),
        (ZIndex::Index(3), Position::Fixed)
    );
    // It inherits from the element, and only what inherits.
    assert_eq!((back.text.color.r, back.rare.opacity), (2, 1.0));
    let back = map.backdrop(b).unwrap();
    assert_eq!(back.visual.background_color, Color::TRANSPARENT);
    assert_eq!(back.text.pointer_events, PointerEvents::None);

    // Another order is not a matter of style.
    let changes = states.set_top_layer(&[(p, popover), (m, modal), (b, popover)]);
    assert!(!changes.is_empty());
    let r = map.restyle(&doc, &context().with_states(&states), &sheets, &changes);
    assert_eq!((r.restyled, r.damage()), (0, Some(Damage::Repaint)));
    assert_eq!(map.top_layer(), [p, m, b]);

    // Out again.
    let changes = states.set_top_layer(&[(m, modal)]);
    let r = map.restyle(&doc, &context().with_states(&states), &sheets, &changes);
    assert!(!r.full && r.restyled <= 3, "{r:?}");
    assert!(map.backdrop(p).is_none() && map.backdrop(m).is_some());
    assert_eq!(display(&map, b), Display::None);
    let fresh = compute_styles_with(&doc, &context().with_states(&states), &sheets);
    let page = Page { doc, states };
    check(&page, &map, &fresh, "");
}

/// The page as a script left it, and what each change made the engine do.
struct Counted {
    doc: Document,
    sheets: SheetSet,
    map: StyleMap,
}

impl Counted {
    fn new(css: &str, body: &str) -> Counted {
        let html = format!("<!doctype html><style>{css}</style><body>{body}</body>");
        let doc = parse_html(html.as_bytes(), None);
        let sheets = collect_sheets(&doc, &context());
        let map = compute_styles_with(&doc, &context(), &sheets);
        Counted { doc, sheets, map }
    }
    fn id(&self, id: &str) -> NodeId {
        let mut all = self.doc.descendants(self.doc.root());
        all.find(|n| self.doc.attr_by_name(*n, "id") == Some(id))
            .unwrap()
    }
    fn set(&mut self, node: NodeId, name: &str, value: &str) -> RestyleResult {
        let change = StyleChange::attribute(&self.doc, node, name);
        self.doc.set_attr(node, name, value).unwrap();
        let r = self
            .map
            .restyle(&self.doc, &context(), &self.sheets, &[change]);
        self.compare();
        r
    }
    fn resize(&mut self, sizes: &[(&str, f32)]) -> RestyleResult {
        let size = |&(id, width): &(&str, f32)| ContainerSize {
            node: self.id(id),
            width,
            height: 10.0,
        };
        let sizes: Vec<_> = sizes.iter().map(size).collect();
        self.map
            .resize_containers(&self.doc, &context(), &self.sheets, &sizes)
    }
    fn compare(&self) {
        let fresh = compute_styles_with(&self.doc, &context(), &self.sheets);
        for n in self.doc.descendants(self.doc.root()) {
            assert_eq!(self.map.get(n), fresh.get(n), "{n:?}");
        }
    }
}

fn context() -> StyleContext<'static> {
    StyleContext::new(1000.0, 800.0)
}

#[test]
fn another_sheet_only_reaches_what_it_matches() {
    let list = "<p class=plain><b></b></p>".repeat(300);
    let base = "<style>.plain { color: red } #user { color: blue }</style>";
    let html = format!("{base}<style id=late></style><style>#user {{ top: 3px }}</style>{list}<p id=user><b></b></p>");
    let mut doc = parse_html(html.as_bytes(), None);
    let cx = context();
    let mut cache = SheetCache::default();
    let sheets = cache.collect(&doc, &cx, None);
    let mut map = compute_styles_with(&doc, &cx, &sheets);
    let late = doc
        .descendants(doc.root())
        .find(|n| doc.attr_by_name(*n, "id") == Some("late"))
        .unwrap();
    let text = doc.create_text("");
    doc.append_child(late, text).unwrap();
    let mut kept = vec![sheets];
    let mut go = |css: &str| {
        doc.set_text(text, css).unwrap();
        kept.push(cache.collect(&doc, &cx, None));
        let sheets = kept.last().unwrap();
        let r = map.restyle(&doc, &cx, sheets, &[]);
        check_resized(&doc, &cx, sheets, &map);
        (r.restyled, r.changed.len(), r.full)
    };
    assert_eq!(go("#user { height: 5px; color: green }"), (2, 2, false));
    assert_eq!(
        go("#user > b { width: 5px } #nobody { width: 9px }"),
        (2, 2, false)
    );
    assert_eq!(
        go("p b { width: 5px } @media print { * { height: 1px } }"),
        (301, 300, false)
    );
    assert_eq!(go(""), (301, 301, false));
    // Too much to look at one by one, or something for everybody.
    assert!(go("@layer base { p { top: 1px } }").2);
    assert!(go("@property --x { syntax: '*'; inherits: false; initial-value: 1px }").2);
    // These are in the styles of those that name them.
    go("#user { height: 5px }");
    assert!(go("@position-try --x { top: 1px }").2);
    assert!(go("#user { height: 5px }").2);
}

#[test]
fn another_window_only_reaches_what_refers_to_it() {
    let list = "<p class=plain><b></b></p>".repeat(300);
    let css = ".plain { color: red } #user { width: 10vw } #user::before { content: 'x'; top: 5vh }
        #inside { font-size: 2vh } @media (min-width: 500px) { .plain { height: 1px } }";
    let html = format!("<style>{css}</style>{list}<p id=user></p><p id=inside><b></b></p>");
    let doc = parse_html(html.as_bytes(), None);
    let mut cx = context();
    let sheets = collect_sheets(&doc, &cx);
    let mut map = compute_styles_with(&doc, &cx, &sheets);
    let mut go = |size| {
        cx.viewport = size;
        let r = map.restyle(&doc, &cx, &sheets, &[]);
        check_resized(&doc, &cx, &sheets, &map);
        (r.restyled, r.changed.len(), r.full)
    };
    assert_eq!(go((900.0, 800.0)), (2, 1, false));
    // With the one that inherits the font size.
    assert_eq!(go((900.0, 700.0)), (3, 3, false));
    assert_eq!(go((900.0, 700.0)), (0, 0, false));
    // The media query says something else.
    assert_eq!(go((400.0, 700.0)), (302, 301, false));
    assert_eq!(go((450.0, 700.0)), (2, 1, false));
}

#[test]
fn another_screen_is_noticed() {
    let css = "@media (device-width: 1000px) { p { height: 1px } }";
    let doc = parse_html(format!("<style>{css}</style><p>").as_bytes(), None);
    let mut cx = context();
    let sheets = collect_sheets(&doc, &cx);
    let mut map = compute_styles_with(&doc, &cx, &sheets);
    let mut go = |screen| {
        cx.screen = screen;
        let r = map.restyle(&doc, &cx, &sheets, &[]);
        check_resized(&doc, &cx, &sheets, &map);
        r.changed.len()
    };
    // As wide as the viewport, which stood for it.
    assert_eq!(go(Some((1000.0, 500.0))), 0);
    assert_eq!(go(Some((900.0, 500.0))), 1);
    assert_eq!(go(Some((900.0, 500.0))), 0);
    assert_eq!(go(None), 1);
}

fn check_resized(doc: &Document, cx: &StyleContext, sheets: &SheetSet, map: &StyleMap) {
    let fresh = compute_styles_with(doc, cx, sheets);
    for n in doc.descendants(doc.root()).filter(|n| doc.is_element(*n)) {
        assert!(alike(map.get(n), fresh.get(n)) && alike(map.before(n), fresh.before(n)));
    }
}

#[test]
fn variables_only_reach_those_that_use_them() {
    let list = "<p class=plain><b></b></p>".repeat(300);
    let css = "
        @property --local { syntax: '*'; inherits: false; initial-value: 1px }
        :root { --used: 1px; --other: 1px }
        .plain { color: red; --own: 2px; --local: 3px; margin-left: var(--own) }
        #user { width: var(--used) } #user::before { content: 'x'; top: var(--before) }
        .on { color: blue }";
    let mut p = Counted::new(css, &format!("{list}<p id=user></p>"));
    let html = p.doc.document_element().unwrap();
    // Nothing asks for the class: only the element itself.
    assert_eq!(p.set(html, "class", "unknown").restyled, 1);
    // The same value again.
    let r = p.set(html, "class", "unknown");
    assert!(r.restyled <= 1 && r.changed.is_empty());
    // Everything inherits the new set, but only the element is matched.
    assert_eq!(p.set(html, "style", "--nobody: 1px").restyled, 1);
    assert_eq!(p.set(html, "style", "--other: 5px").restyled, 1);
    // Both the element and one that uses it, by itself or in `::before`.
    assert_eq!(p.set(html, "style", "--used: 5px").restyled, 2);
    let user = p.id("user");
    let width = p.map.get(user).unwrap().layout.width.clone();
    assert_eq!(width, Size::Length(LengthPercentage::Px(5.0)));
    p.set(html, "style", "--used: 5px; --before: 1px");
    assert_eq!(
        p.set(html, "style", "--used: 5px; --before: 2px").restyled,
        2
    );
    // Those that declare it themselves.
    assert_eq!(p.set(html, "style", "--own: 5px").restyled, 302);
}

#[test]
fn variables_at_the_top_change_styles_and_not_elements() {
    let list = "<p class=plain><b style='--own: 1'></b><i></i></p>".repeat(300);
    let css = "
        .plain { color: red; transition: color 1s }
        i::before { content: 'x'; color: var(--before) }
        .late { width: var(--used); --made: calc(var(--used) * 2) }
        .late b { height: var(--made) }";
    let late = "<div class=late><p><b></b></p></div>";
    let mut p = Counted::new(css, &format!("<div>{late}{list}{late}</div>"));
    let html = p.doc.document_element().unwrap();
    let body = p.doc.descendants(html).find(|n| p.doc.tag_name(*n) == Some("body")).unwrap();
    for top in [html, body, html, body] {
        for i in 0..3 {
            let r = p.set(top, "style", &format!("--nobody: {i}px"));
            // The few that look just like the top are not told from it.
            assert!(r.restyled <= 8, "{}", r.restyled);
            // Not even listed, but known to those who ask.
            assert!(r.changed.len() <= 1 || i == 0, "{}", r.changed.len());
            let b = p.map.get(p.doc.descendants(body).last().unwrap()).unwrap();
            assert_eq!(b.custom_property("--nobody"), Some(&*format!("{i}px")));
        }
        for i in 1..4 {
            // The top, the two that ask, and what asks for what they make.
            let r = p.set(top, "style", &format!("--used: {i}px"));
            assert!(r.restyled <= 8, "{}", r.restyled);
            let r = p.set(top, "style", &format!("--used: {i}px; --more: 1"));
            assert!(r.restyled <= 8, "{}", r.restyled);
        }
    }
    // Many ask.
    let r = p.set(html, "style", "--before: blue");
    assert!(r.restyled >= 300);
    p.set(html, "style", "");
    p.set(body, "style", "");
}

#[test]
fn containers_only_reach_those_that_ask_them() {
    let list = "<p class=plain><b></b></p>".repeat(300);
    let css = "
        #a, #b { container-type: inline-size }
        @container (min-width: 300px) { .asks { color: red } }
        .unit { width: 10cqw }";
    let body = format!("<div id=a>{list}<p class=asks></p></div><div id=b>{list}</div>");
    let mut p = Counted::new(css, &body);
    // The answer is as without a container.
    let r = p.resize(&[("a", 200.0), ("b", 900.0)]);
    assert!(r.restyled <= 2 && r.changed.is_empty(), "{}", r.restyled);
    // Now it is not, but nobody asks the other one.
    let r = p.resize(&[("a", 400.0), ("b", 100.0)]);
    assert!(r.restyled <= 3, "{}", r.restyled);
    let r = p.resize(&[("a", 500.0), ("b", 200.0)]);
    assert!(r.restyled <= 2 && r.changed.is_empty(), "{}", r.restyled);
    // Units ask for the size itself.
    let b = p.id("b");
    let user = p.doc.first_element_child(b).unwrap();
    let change = StyleChange::attribute(&p.doc, user, "class");
    p.doc.set_attr(user, "class", "unit").unwrap();
    p.map.restyle(&p.doc, &context(), &p.sheets, &[change]);
    let width = |p: &Counted| p.map.get(user).unwrap().layout.width.clone();
    assert_eq!(width(&p), Size::Length(LengthPercentage::Px(20.0)));
    let r = p.resize(&[("a", 500.0), ("b", 300.0)]);
    assert!(r.restyled <= 3, "{}", r.restyled);
    assert_eq!(width(&p), Size::Length(LengthPercentage::Px(30.0)));
}

#[test]
fn backdrops_follow_names_only_they_use() {
    let html = "<style>.x::backdrop { z-index: 3 } [data-a]::backdrop { z-index: 4 }\
        .y #m::backdrop { z-index: 5 }</style><div id=o><dialog id=m open>x</dialog></div>";
    let mut doc = lean_dom::parse_html(html.as_bytes(), None);
    let find = |doc: &Document, id: &str| {
        let mut all = doc.descendants(doc.root());
        all.find(|n| doc.attr_by_name(*n, "id") == Some(id))
            .unwrap()
    };
    let (o, m) = (find(&doc, "o"), find(&doc, "m"));
    let mut states = ElementStates::new();
    states.set_top_layer(&[(m, ElementState::MODAL)]);
    let cx = StyleContext::new(800.0, 600.0).with_states(&states);
    let sheets = collect_sheets(&doc, &cx);
    let mut map = compute_styles_with(&doc, &cx, &sheets);
    let mut z = |doc: &mut Document, node, name, value| {
        let change = StyleChange::attribute(doc, node, name);
        doc.set_attr(node, name, value).unwrap();
        map.restyle(doc, &cx, &sheets, &[change]);
        format!("{:?}", map.backdrop(m).unwrap().layout.z_index)
    };
    assert_eq!(z(&mut doc, m, "class", "x"), "Index(3)");
    assert_eq!(z(&mut doc, m, "data-a", ""), "Index(4)");
    assert_eq!(z(&mut doc, o, "class", "y"), "Index(5)");
    assert_eq!(z(&mut doc, o, "class", ""), "Index(4)");
}

/// A map that is used for another document, as by a frame whose own one is gone,
/// keeps nothing of the first if that is seen to be larger.
#[test]
fn a_smaller_document_is_styled_from_scratch() {
    let large = "<html><body>".to_owned() + &"<p class=a style='color: red'>text".repeat(20);
    let large = parse_html(large.as_bytes(), None);
    let small = parse_html(b"<html><body><b id=x>text</b><i>more", None);
    let (cx, sheets) = (context(), SheetSet::default());
    for next in [&small, &Document::new()] {
        let mut map = compute_styles_with(&large, &cx, &sheets);
        map.restyle(&large, &cx, &sheets, &[]);
        assert_eq!(
            large.document_element().map(|n| n.index()),
            small.document_element().map(|n| n.index())
        );
        let result = map.restyle(next, &cx, &sheets, &[]);
        assert!(result.full);
        let fresh = compute_styles_with(next, &cx, &sheets);
        assert_eq!(map.element_count(), fresh.element_count());
        for i in 0..large.node_capacity() {
            let Some(n) = NodeId::from_index(i) else {
                continue;
            };
            assert!(alike(map.get(n), fresh.get(n)), "{i}");
        }
    }
}

#[test]
fn an_element_fills_the_screen() {
    let html =
        "<style>#a { width: 10px; margin: 5px !important; transform: scale(2); max-width: 3px;
            position: absolute; object-fit: cover } #a:-webkit-full-screen { color: red }</style>
        <div style='transform: scale(3)'><video id=a></video></div><dialog id=d open>x</dialog>";
    let doc = lean_dom::parse_html(html.as_bytes(), None);
    let find = |id: &str| {
        let mut all = doc.descendants(doc.root());
        all.find(|n| doc.attr_by_name(*n, "id") == Some(id))
            .unwrap()
    };
    let (a, d, root) = (find("a"), find("d"), doc.document_element().unwrap());
    let mut states = ElementStates::new();
    let cx = StyleContext::new(800.0, 600.0);
    let sheets = collect_sheets(&doc, &cx);
    let mut map = compute_styles_with(&doc, &cx.clone().with_states(&states), &sheets);
    let get = |map: &StyleMap, n, name: &str| property_value(map.get(n).unwrap(), name).unwrap();
    let full = ElementState::FULLSCREEN;

    let changes = states.set_top_layer(&[(a, full), (d, ElementState::MODAL | full)]);
    let r = map.restyle(&doc, &cx.clone().with_states(&states), &sheets, &changes);
    assert!(!r.full);
    for n in [a, d] {
        for (name, value) in [
            ("position", "fixed"),
            ("width", "100%"),
            ("max-width", "none"),
            ("margin-left", "0px"),
            ("top", "0px"),
            ("transform", "none"),
            ("box-sizing", "border-box"),
        ] {
            assert_eq!(get(&map, n, name), value, "{name}");
        }
        assert!(map.get(n).unwrap().layout.overlay);
        let back = map.backdrop(n).unwrap();
        assert_eq!(
            back.visual.background_color,
            Color::Rgba(Rgba::rgb(0, 0, 0))
        );
    }
    // Pages may say this.
    assert_eq!(get(&map, a, "object-fit"), "cover");
    assert_eq!(get(&map, a, "color"), "rgb(255, 0, 0)");

    // The root element fills it anyway.
    let changes = states.set_top_layer(&[(root, full)]);
    map.restyle(&doc, &cx.clone().with_states(&states), &sheets, &changes);
    let own = map.get(root).unwrap();
    assert!(!own.layout.overlay && own.layout.position == Position::Static);
    let back = map.backdrop(root);
    assert!(back.is_none_or(|b| b.layout.display == Display::None));
    assert_eq!(get(&map, a, "width"), "10px");
    assert!(!states.get(a).contains(full) && states.get(root).contains(full));
}

#[test]
fn a_thousand_popovers_one_by_one() {
    let html = "<i popover></i>".repeat(1000);
    let doc = lean_dom::parse_html(html.as_bytes(), None);
    let all: Vec<_> = doc
        .descendants(doc.root())
        .filter(|n| doc.attr(*n, lean_dom::atoms::POPOVER).is_some())
        .map(|n| (n, ElementState::POPOVER_OPEN))
        .collect();
    assert_eq!(all.len(), 1000);
    let mut states = ElementStates::new();
    for n in 1..=all.len() {
        // The new one, and nothing about the others.
        assert_eq!(states.set_top_layer(&all[..n]).len(), 1);
        assert_eq!(states.top_layer().len(), n);
    }
    states.remove(all[500].0);
    assert_eq!(states.top_layer().len(), 999);
    assert_eq!(states.set_top_layer(&[]).len(), 999);
}

/// What pseudo-classes of forms read, changed one by one.
#[test]
fn forms_follow_what_they_are_made_of() {
    let html = "<style>:invalid { top: 1px } :invalid + p { top: 2px } div:has(:invalid) { top: 3px }
         :indeterminate { left: 1px } :indeterminate + p { left: 2px } div:has(:indeterminate) { left: 3px }
         :placeholder-shown { right: 1px } :placeholder-shown + p { right: 2px }</style>
         <div><select id=s required><option id=o value=''>x<option value=1>y</select><p>x</div>
         <div><input id=c type=checkbox><p>x</div>
         <div><textarea id=t placeholder=x required></textarea><p>x</div>";
    let mut doc = parse_html(html.as_bytes(), None);
    let by_id = |doc: &Document, id: &str| {
        let mut all = doc.descendants(doc.root());
        all.find(|n| doc.attr_by_name(*n, "id") == Some(id))
            .unwrap()
    };
    let [s, o, c, t] = ["s", "o", "c", "t"].map(|id| by_id(&doc, id));
    let mut states = ElementStates::new();
    states.set(c, ElementState::INDETERMINATE);
    let sheets = collect_sheets(&doc, &context());
    let mut map = compute_styles_with(&doc, &context().with_states(&states), &sheets);
    let mut after = |doc: &Document, change: StyleChange| {
        let cx = context().with_states(&states);
        map.restyle(doc, &cx, &sheets, &[change]);
        check_resized(doc, &cx, &sheets, &map);
        let get = |n, name: &str| property_value(map.get(n).unwrap(), name).unwrap();
        [
            get(s, "top"),
            get(c, "left"),
            get(t, "top"),
            get(t, "right"),
        ]
    };
    let text = doc.create_text("");
    doc.append_child(t, text).unwrap();
    let now = after(&doc, StyleChange::Inserted { node: text });
    assert_eq!(now, ["1px", "1px", "1px", "1px"]);

    let mut set = |doc: &mut Document, n, name: &str, value: &str| {
        let change = StyleChange::attribute(doc, n, name);
        doc.set_attr(n, name, value).unwrap();
        after(doc, change)
    };
    // The first option is a choice as soon as it has a value.
    assert_eq!(set(&mut doc, o, "value", "x")[0], "auto");
    assert_eq!(set(&mut doc, o, "value", "")[0], "1px");
    // Only a checkbox shows that it is neither.
    assert_eq!(set(&mut doc, c, "type", "text")[1], "auto");
    assert_eq!(set(&mut doc, c, "type", "checkbox")[1], "1px");

    // Of a textarea only the text right in it counts.
    let (inner, more) = (doc.create_element("span"), doc.create_text("y"));
    doc.append_child(t, inner).unwrap();
    after(&doc, StyleChange::Inserted { node: inner });
    doc.append_child(inner, more).unwrap();
    let now = after(&doc, StyleChange::Inserted { node: more });
    assert_eq!(now[2..], ["1px", "1px"]);
    let own = doc.create_text("z");
    doc.append_child(t, own).unwrap();
    let now = after(&doc, StyleChange::Inserted { node: own });
    assert_eq!(now[2..], ["auto", "auto"]);
}

/// The value of an option without the attribute is its text.
#[test]
fn text_in_an_option_reaches_the_list() {
    let html = "<style>select:invalid { top: 1px } select:invalid + p { top: 2px } div:has(:invalid) { top: 3px }</style>
         <div><select id=s required><option id=o></option><option value=1>y</select><p>x</div>";
    let mut doc = parse_html(html.as_bytes(), None);
    let by_id = |doc: &Document, id: &str| {
        let mut all = doc.descendants(doc.root());
        all.find(|n| doc.attr_by_name(*n, "id") == Some(id))
            .unwrap()
    };
    let (s, o) = (by_id(&doc, "s"), by_id(&doc, "o"));
    let states = ElementStates::new();
    let cx = context().with_states(&states);
    let sheets = collect_sheets(&doc, &cx);
    let mut map = compute_styles_with(&doc, &cx, &sheets);
    let mut top = |doc: &Document, change: Option<StyleChange>| {
        map.restyle(doc, &cx, &sheets, change.as_slice());
        check_resized(doc, &cx, &sheets, &map);
        property_value(map.get(s).unwrap(), "top").unwrap()
    };
    assert_eq!(top(&doc, None), "1px");
    // A comment is no text, and white space is no value.
    let comment = doc.create_comment("x");
    doc.append_child(o, comment).unwrap();
    assert_eq!(
        top(&doc, Some(StyleChange::Inserted { node: comment })),
        "1px"
    );
    let text = doc.create_text(" ");
    doc.append_child(o, text).unwrap();
    assert_eq!(top(&doc, Some(StyleChange::Inserted { node: text })), "1px");
    doc.set_text(text, "x").unwrap();
    assert_eq!(top(&doc, Some(StyleChange::Text { node: text })), "auto");
    let more = doc.create_text("y");
    doc.append_child(o, more).unwrap();
    assert_eq!(
        top(&doc, Some(StyleChange::Inserted { node: more })),
        "auto"
    );
}

#[test]
fn a_comment_in_a_textarea_is_no_text() {
    let html = "<style>:placeholder-shown { top: 1px } :invalid { left: 1px }</style><textarea placeholder=a required></textarea>";
    let mut doc = parse_html(html.as_bytes(), None);
    let mut all = doc.descendants(doc.root());
    let t = all.find(|n| doc.tag_name(*n) == Some("textarea")).unwrap();
    let comment = doc.create_comment("x");
    doc.append_child(t, comment).unwrap();
    let states = ElementStates::new();
    let map = compute_styles(&doc, &context().with_states(&states));
    let get = |name: &str| property_value(map.get(t).unwrap(), name).unwrap();
    assert_eq!([get("top"), get("left")], ["1px"; 2]);
}

#[test]
fn what_is_typed_changes_states_and_no_attribute_selector() {
    let html = "<style>input:placeholder-shown { z-index: 1 } input:invalid { z-index: 2 }\
        input[value*=c] { z-index: 9 }</style><input type=email placeholder=x>";
    let mut doc = lean_dom::parse_html(html.as_bytes(), None);
    let input = doc.descendants(doc.root()).find(|n| doc.tag_name(*n) == Some("input")).unwrap();
    // Without them nobody knows the states of a form.
    let states = ElementStates::new();
    let cx = StyleContext::new(800.0, 600.0).with_states(&states);
    let sheets = collect_sheets(&doc, &cx);
    let mut map = compute_styles_with(&doc, &cx, &sheets);
    let mut z = |value: Option<&str>| {
        doc.set_typed_value(input, value).unwrap();
        map.restyle(&doc, &cx, &sheets, &[StyleChange::value(input)]);
        format!("{:?}", map.get(input).unwrap().layout.z_index)
    };
    assert_eq!(z(Some("c")), "Index(2)");
    assert_eq!(z(Some("c@d")), "Auto");
    assert_eq!(z(Some("")), "Index(1)");
    assert_eq!(z(Some("c")), "Index(2)");
    assert_eq!(z(None), "Index(1)");
}
