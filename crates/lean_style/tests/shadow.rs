//! Styles in shadow trees, after CSS Scoping, CSS Shadow Parts, Selectors 4
//! and the cascade.

use std::cell::RefCell;
use std::collections::HashSet;

use lean_dom::{Document, HtmlParser, NodeId, ParseLimits, ParseOptions};
use lean_style::*;

fn parse(html: &str) -> Document {
    let html = format!("<!DOCTYPE html>{html}");
    let mut p = HtmlParser::new(&ParseOptions::default(), &ParseLimits::default());
    p.allow_shadow_roots(true);
    p.feed(html.as_bytes());
    let mut doc = p.finish();
    doc.update_slots();
    doc
}

fn cx() -> StyleContext<'static> {
    let mut cx = StyleContext::new(800.0, 600.0);
    cx.threads = 1;
    cx
}

fn styles(doc: &Document) -> StyleMap {
    let one = compute_styles(doc, &cx());
    // Several threads find the same.
    let mut many = cx();
    many.threads = 3;
    let many = compute_styles(doc, &many);
    for n in all(doc) {
        assert_eq!(one.get(n), many.get(n), "threads differ at {n:?}");
        assert_eq!(one.before(n), many.before(n));
    }
    one
}

/// All nodes, also in shadow trees.
fn all(doc: &Document) -> Vec<NodeId> {
    let mut out = vec![doc.root()];
    let mut next = 0;
    while let Some(&n) = out.get(next) {
        out.extend(doc.children(n));
        out.extend(doc.shadow_root(n));
        next += 1;
    }
    out
}

fn id(doc: &Document, id: &str) -> NodeId {
    let mut found = all(doc)
        .into_iter()
        .filter(|n| doc.attr_by_name(*n, "id") == Some(id));
    found.next().unwrap_or_else(|| panic!("no #{id}"))
}

/// The red part of an element's colour, by which most tests tell rules apart.
fn red(doc: &Document, name: &str) -> u8 {
    let s = styles(doc);
    let s = s
        .get(id(doc, name))
        .unwrap_or_else(|| panic!("no style for {name}"));
    s.text.color.r
}

fn check(html: &str, expected: &[(&str, u8)]) {
    // Whether scripts can see a root makes no difference.
    for mode in ["open", "closed"] {
        let doc = parse(&html.replace("<template>", &format!("<template shadowrootmode={mode}>")));
        for (name, want) in expected {
            assert_eq!(red(&doc, name), *want, "#{name} ({mode}) in {html}");
        }
    }
}

#[test]
fn rules_stay_in_their_tree() {
    check(
        "<style>p { color: rgb(1 0 0) } * > b { color: rgb(9 0 0) }</style>\
         <p id=out>x</p>\
         <x-a><template><style>p { color: rgb(2 0 0) }</style><p id=in>x</p><i id=no>y</i></template>\
         <p id=light slot=none>x</p></x-a><i id=after>z</i>",
        &[("out", 1), ("in", 2), ("no", 0), ("after", 0)],
    );
}

#[test]
fn combinators_and_positions_do_not_cross() {
    check(
        "<style>x-a b, x-a > b, div b { color: rgb(1 0 0) }</style>\
         <div><x-a><template><style>\
           x-a b { color: rgb(2 0 0) }\
           b:first-child { background: red }\
           style + b { color: rgb(3 0 0) }\
           b ~ b { color: rgb(4 0 0) }\
           </style><b id=one>x</b><b id=two>y</b></template></x-a></div>",
        &[("one", 3), ("two", 4)],
    );
}

#[test]
fn values_are_inherited_along_the_flat_tree() {
    let doc = parse(
        "<style>#wrap { color: rgb(1 0 0); --v: 7 }</style>\
         <div id=wrap><x-a id=host><template shadowrootmode=open><style>\
         .box { color: rgb(2 0 0); --w: 8 } i { z-index: var(--v); position: relative }\
         </style><i id=in>x</i><div class=box><slot id=slot></slot></div></template>\
         <span id=light>y</span></x-a></div>\
         <style>#light { z-index: var(--w); position: relative }</style>",
    );
    let s = styles(&doc);
    let get = |n: &str| s.get(id(&doc, n)).unwrap();
    assert_eq!(get("in").text.color.r, 1);
    assert_eq!(get("slot").text.color.r, 2);
    assert_eq!(get("slot").layout.display, Display::Contents);
    assert_eq!(get("light").text.color.r, 2);
    assert_eq!(
        format!("{:?}", get("in").layout.z_index),
        format!("{:?}", {
            let d = parse("<p id=a style='z-index:7;position:relative'>");
            styles(&d).get(id(&d, "a")).unwrap().layout.z_index
        })
    );
    assert_eq!(
        format!("{:?}", get("light").layout.z_index),
        format!("{:?}", {
            let d = parse("<p id=a style='z-index:8;position:relative'>");
            styles(&d).get(id(&d, "a")).unwrap().layout.z_index
        })
    );
}

#[test]
fn host_selectors() {
    check(
        "<x-a id=a class=on><template><style>:host { color: rgb(1 0 0) }</style></template></x-a>\
         <x-a id=b class=on><template><style>:host(.on) { color: rgb(2 0 0) } :host(.off) { color: rgb(3 0 0) }</style></template></x-a>\
         <x-a id=c class=on><template><style>:host(.on) i { color: rgb(4 0 0) } :host(.off) i { color: rgb(5 0 0) }</style><i id=ci>x</i></template></x-a>\
         <x-a id=d><template><style>:host > i { color: rgb(6 0 0) } :host(:not(.on)) > u { color: rgb(7 0 0) }</style><i id=di>x</i><u id=du>x</u></template></x-a>\
         <x-a id=e><template><style>x-a { color: rgb(8 0 0) } :host x-a { color: rgb(8 0 0) } .on:host { color: rgb(8 0 0) } :is(:host, i) { color: rgb(9 0 0) }</style><i id=ei>x</i></template></x-a>\
         <style>:host { color: rgb(99 0 0) }</style><p id=p>x</p>",
        &[("a", 1), ("b", 2), ("ci", 4), ("di", 6), ("du", 7), ("e", 9), ("ei", 9), ("p", 0)],
    );
}

#[test]
fn host_context_looks_through_all_trees() {
    check(
        "<body class=dark><section><x-a><template><style>\
           :host-context(.dark) { color: rgb(1 0 0) }\
           :host-context(.dark) u { color: rgb(2 0 0) }\
           :host-context(.light) u { color: rgb(3 0 0) }\
           :host-context(.outer) s { color: rgb(4 0 0) }\
           </style><u id=u>x</u>\
           <div class=outer><y-b><template><style>:host-context(.outer) s, :host-context(.none) s { color: rgb(5 0 0) }\
             :host-context(section) i { color: rgb(6 0 0) }</style><s id=s>x</s><i id=i>x</i></template></y-b></div>\
         </template></x-a></section>",
        &[("u", 2), ("s", 5), ("i", 6)],
    );
}

#[test]
fn host_context_counts_as_a_pseudo_class_and_its_argument() {
    check(
        "<body class=dark id=body><x-a class=a><template><style>\
         :host-context(.dark) u { color: rgb(1 0 0) }\
         :host u.u.u { color: rgb(2 0 0) }\
         :host-context(.dark) i { color: rgb(3 0 0) }\
         i.u { color: rgb(4 0 0) }\
         :host-context(#body) s { color: rgb(5 0 0) }\
         s.u.u.u.u { color: rgb(6 0 0) }\
         </style><u id=u class=u>x</u><i id=i class=u>x</i><s id=s class=u>x</s></template></x-a>",
        &[("u", 2), ("i", 3), ("s", 5)],
    );
}

#[test]
fn slotted() {
    check(
        "<style>.lit { color: rgb(9 0 0) }</style>\
         <x-a><template><style>\
           ::slotted(b) { color: rgb(1 0 0) }\
           .box ::slotted(i) { color: rgb(2 0 0) }\
           slot[name=n]::slotted(*) { color: rgb(3 0 0) }\
           ::slotted(.lit) { color: rgb(4 0 0) }\
           ::slotted(b b) { color: rgb(5 0 0) }\
           ::slotted(b) u { color: rgb(5 0 0) }\
           b { color: rgb(6 0 0) }\
           </style><div class=box><slot></slot></div><slot name=n><b id=fallback>f</b></slot></template>\
         <b id=b>x<b id=deep>y</b></b><i id=i>x</i><u id=u slot=n>x</u><b id=lit class=lit>x</b></x-a>",
        &[("b", 1), ("deep", 1), ("i", 2), ("u", 3), ("lit", 9)],
    );
}

#[test]
fn fallback_content_is_not_slotted() {
    check(
        "<x-a><template><style>::slotted(b) { color: rgb(1 0 0) } b { color: rgb(2 0 0) }</style>\
         <slot><b id=f>x</b></slot></template></x-a>",
        &[("f", 2)],
    );
    let doc = parse(
        "<x-a><template shadowrootmode=open><slot><b id=f>x</b></slot></template><i id=i>y</i></x-a>\
         <x-b><template shadowrootmode=open></template><i id=lost>y</i></x-b>",
    );
    let s = styles(&doc);
    assert!(s.get(id(&doc, "i")).is_some());
    // Not in the flat tree.
    assert!(s.get(id(&doc, "f")).is_none());
    assert!(s.get(id(&doc, "lost")).is_none());
}

#[test]
fn slots_in_slots() {
    // The node goes from the outer slot into the inner one; both can style it.
    check(
        "<x-a><template><style>::slotted(b) { color: rgb(1 0 0) } ::slotted(i) { color: rgb(2 0 0) }</style>\
           <y-b><template><style>::slotted(*) { color: rgb(3 0 0) } ::slotted(slot) { color: rgb(8 0 0) }\
             ::slotted(u) { color: rgb(4 0 0) !important }</style><slot></slot></template>\
             <slot></slot></y-b></template>\
         <b id=b>x</b><i id=i>x</i><s id=s>x</s><u id=u>x</u></x-a>",
        // The tree further out wins.
        &[("b", 1), ("i", 2), ("s", 3), ("u", 4)],
    );
}

#[test]
fn parts() {
    check(
        "<style>x-a::part(label) { color: rgb(1 0 0) } x-a.z::part(label) { color: rgb(2 0 0) }\
           x-a::part(one two) { color: rgb(3 0 0) } x-a::part(label)::before { content: 'x'; color: rgb(4 0 0) }\
           ::part(any) { color: rgb(5 0 0) } x-a::part(label) b { color: rgb(6 0 0) } x-b::part(label) { color: rgb(7 0 0) }</style>\
         <x-a><template><i id=a part='label foo'>x<b id=ab>y</b></i><i id=o part=one>x</i><i id=t part='two one'>x</i><i id=n part=any>x</i></template></x-a>\
         <x-a class=z><template><i id=z part=label>x</i></template></x-a><i id=light part=label>x</i>",
        &[("a", 1), ("ab", 1), ("z", 2), ("o", 0), ("t", 3), ("n", 5), ("light", 0)],
    );
}

#[test]
fn parts_are_exported_along_chains() {
    let inner =
        "<z-c exportparts='p: q, r: q, own'><template><i id=p part=p>x</i><i id=r part=r>x</i>\
                 <i id=own part=own>x</i><i id=hid part=hid>x</i></template></z-c>";
    check(
        &format!(
            "<style>x-a::part(top) {{ color: rgb(1 0 0) }} x-a::part(q) {{ color: rgb(2 0 0) }}\
               x-a::part(hid) {{ color: rgb(2 0 0) }} x-a::part(own) {{ color: rgb(3 0 0) }}</style>\
             <x-a><template><y-b exportparts='q: top, own'><template><style>z-c::part(hid) {{ color: rgb(4 0 0) }}\
               z-c::part(p) {{ color: rgb(5 0 0) }}</style>{inner}</template></y-b></template></x-a>"
        ),
        &[("p", 1), ("r", 1), ("own", 3), ("hid", 4)],
    );
}

#[test]
fn parts_of_the_own_tree() {
    check(
        "<x-a><template><style>:host::part(a) { color: rgb(1 0 0) } :host(.no)::part(b) { color: rgb(2 0 0) }</style>\
         <i id=a part=a>x</i><i id=b part=b>x</i></template></x-a>",
        &[("a", 1), ("b", 0)],
    );
}

#[test]
fn outer_trees_win_unless_important() {
    // Whatever the specificity.
    check(
        "<style>x-a { color: rgb(1 0 0) } x-b { color: rgb(2 0 0) !important } x-c { color: rgb(3 0 0) }\
           ::part(p) { color: rgb(4 0 0) } ::part(q) { color: rgb(5 0 0) !important } b { color: rgb(6 0 0) } </style>\
         <x-a id=a class=k><template><style>:host(.k.k.k) { color: rgb(11 0 0) }</style></template></x-a>\
         <x-b id=b><template><style>:host { color: rgb(12 0 0) !important }</style></template></x-b>\
         <x-c id=c><template><style>:host { color: rgb(13 0 0) !important }</style></template></x-c>\
         <x-a id=d style='color: rgb(7 0 0) !important'><template><style>:host { color: rgb(14 0 0) !important }</style></template></x-a>\
         <x-a id=e style='color: rgb(8 0 0)'><template><style>:host { color: rgb(15 0 0) }</style></template></x-a>\
         <x-a><template><style>#p { color: rgb(16 0 0) } #q { color: rgb(17 0 0) !important }</style>\
           <i id=p part=p>x</i><i id=q part=q>x</i><i id=r part=p style='color: rgb(18 0 0)'>x</i>\
           <i id=t part=p style='color: rgb(19 0 0) !important'>x</i></template></x-a>\
         <x-a><template><style>::slotted(#s1) { color: rgb(20 0 0) } ::slotted(#s2) { color: rgb(21 0 0) !important }</style>\
           <slot></slot></template><b id=s1>x</b><b id=s2>x</b></x-a>",
        &[
            ("a", 1), ("b", 12), ("c", 13), ("d", 14), ("e", 8), ("p", 4), ("q", 17), ("r", 4),
            ("t", 19), ("s1", 6), ("s2", 21),
        ],
    );
}

#[test]
fn the_own_shadow_tree_is_the_innermost() {
    // `y-b` is a host in a slot: its own tree comes after that of the slot.
    check(
        "<x-a><template><style>::slotted(y-b) { color: rgb(1 0 0); } ::slotted(.i) { color: rgb(2 0 0) !important }</style><slot></slot></template>\
         <y-b id=a><template><style>:host { color: rgb(3 0 0) }</style></template></y-b>\
         <y-b id=b class=i><template><style>:host { color: rgb(4 0 0) !important }</style></template></y-b></x-a>",
        &[("a", 1), ("b", 4)],
    );
}

#[test]
fn layers_are_per_tree() {
    check(
        "<style>@layer b, a; @layer a { x-a { color: rgb(1 0 0) } } @layer b { x-a { color: rgb(2 0 0) } }</style>\
         <x-a id=h><template><style>@layer a, b; :host { color: rgb(9 0 0) }\
           @layer b { i { color: rgb(3 0 0); background: rgb(3 0 0) !important } } @layer a { i { color: rgb(4 0 0); background: rgb(4 0 0) !important } }\
           u { color: rgb(5 0 0) } @layer b { #u { color: rgb(6 0 0) } }</style>\
         <i id=i>x</i><u id=u>x</u></template></x-a>",
        &[("h", 1), ("i", 3), ("u", 5)],
    );
}

#[test]
fn reverting() {
    check(
        "<style>x-a { color: revert-layer } #r { color: revert }</style>\
         <x-a id=a><template><style>:host { color: rgb(1 0 0) }</style></template></x-a>\
         <div style='color: rgb(7 0 0)'><x-a id=r><template><style>:host { color: rgb(1 0 0) }</style></template></x-a></div>",
        &[("a", 1), ("r", 7)],
    );
}

#[test]
fn root_and_has_stay_in_the_tree() {
    check(
        "<style>x-a:has(i) { color: rgb(1 0 0) } x-a:has(u) { color: rgb(2 0 0) }</style>\
         <x-a id=a><template><style>:root i, html i { color: rgb(3 0 0) } :host(:has(u)) b { color: rgb(4 0 0) }\
           :host(:has(i)) b { color: rgb(5 0 0) } div:has(u) { color: rgb(6 0 0) } div:has(slot) { color: rgb(7 0 0) }</style>\
           <i id=i>x</i><b id=b>x</b><div id=d><slot></slot></div></template><u>x</u></x-a>",
        &[("a", 2), ("i", 2), ("b", 4), ("d", 7)],
    );
}

#[test]
fn media_and_container_queries() {
    let doc = parse(
        "<x-a><template shadowrootmode=open><style>\
         @media (min-width: 700px) { i { color: rgb(1 0 0) } } @media (min-width: 900px) { i { color: rgb(2 0 0) } }\
         @container (min-width: 100px) { b { color: rgb(3 0 0) } } ::slotted(u) { width: 50cqw }\
         .c { container-type: inline-size }</style>\
         <i id=i>x</i><div id=c class=c><b id=b>x</b><slot></slot></div></template><u id=u>x</u></x-a>",
    );
    let mut scoped = ScopedSheets::new();
    scoped.collect(&doc, &cx(), None);
    let cx = cx().with_shadow(&scoped);
    let sheets = collect_sheets(&doc, &cx);
    let mut s = compute_styles_with(&doc, &cx, &sheets);
    assert_eq!(s.get(id(&doc, "i")).unwrap().text.color.r, 1);
    assert_eq!(s.get(id(&doc, "b")).unwrap().text.color.r, 0);
    for (width, color) in [(200.0, 3), (90.0, 0), (100.0, 3)] {
        let node = id(&doc, "c");
        let size = ContainerSize {
            node,
            width,
            height: 10.0,
        };
        s.resize_containers(&doc, &cx, &sheets, &[size]);
        assert_eq!(s.get(id(&doc, "b")).unwrap().text.color.r, color);
        let half = format!("{:?}", s.get(id(&doc, "u")).unwrap().layout.width);
        assert!(half.contains(&format!("{:?}", width / 2.0)), "{half}");
    }
}

#[test]
fn defined() {
    let doc = parse(
        "<style>x-a:not(:defined) { color: rgb(1 0 0) } x-a:defined { color: rgb(2 0 0) } p:defined { color: rgb(3 0 0) }</style>\
         <x-a id=a><template shadowrootmode=open><style>:host(:defined) i { color: rgb(4 0 0) } y-b:not(:defined) { color: rgb(5 0 0) }</style>\
         <i id=i>x</i><y-b id=b></y-b></template></x-a><x-a id=c></x-a><p id=p>",
    );
    // Without a test everything is.
    assert_eq!(red(&doc, "a"), 2);
    assert_eq!(red(&doc, "i"), 4);
    let known = RefCell::new(HashSet::new());
    let is_defined = |n: NodeId| known.borrow().contains(&n);
    let mut scoped = ScopedSheets::new();
    scoped.collect(&doc, &cx(), None);
    let cx = cx().with_shadow(&scoped).with_defined(&is_defined);
    let sheets = collect_sheets(&doc, &cx);
    let mut s = compute_styles_with(&doc, &cx, &sheets);
    let get =
        |s: &StyleMap| ["a", "i", "b", "c", "p"].map(|n| s.get(id(&doc, n)).unwrap().text.color.r);
    assert_eq!(get(&s), [1, 1, 5, 1, 3]);
    known.borrow_mut().insert(id(&doc, "a"));
    let r = s.restyle(
        &doc,
        &cx,
        &sheets,
        &[StyleChange::Defined {
            node: id(&doc, "a"),
        }],
    );
    assert!(!r.full);
    assert_eq!(get(&s), [2, 4, 5, 1, 3]);
    known.borrow_mut().insert(id(&doc, "b"));
    s.restyle(
        &doc,
        &cx,
        &sheets,
        &[StyleChange::Defined {
            node: id(&doc, "b"),
        }],
    );
    assert_eq!(get(&s), [2, 4, 2, 1, 3]);
}

#[test]
fn three_levels_and_pseudo_elements() {
    check(
        "<x-a><template><style>:host { color: rgb(1 0 0) } i { color: rgb(2 0 0) }</style><i id=i1>x</i>\
           <x-b><template><style>i { color: rgb(3 0 0) }</style><i id=i2>x</i>\
             <x-c><template><i id=i3>x</i><b id=b3>x</b></template></x-c></template></x-b></template></x-a>",
        &[("i1", 2), ("i2", 3), ("i3", 1), ("b3", 1)],
    );
    let doc = parse(
        "<x-a id=a><template shadowrootmode=open><style>:host::before { content: 'h' } ::slotted(b)::after { content: 's' }</style><slot></slot></template><b id=b>x</b></x-a>",
    );
    let s = styles(&doc);
    assert!(s.before(id(&doc, "a")).is_some());
    assert!(s.after(id(&doc, "b")).is_some());
}

#[test]
fn language_and_direction_come_through_the_host() {
    check(
        "<div lang=de dir=rtl><x-a><template><style>i:lang(de) { color: rgb(1 0 0) } b:dir(rtl) { color: rgb(2 0 0) }</style>\
         <i id=i>x</i><b id=b>x</b></template></x-a></div>",
        &[("i", 1), ("b", 2)],
    );
}

#[test]
fn text_decides_about_the_direction_in_a_shadow_tree() {
    let mut doc = parse(
        "<div dir=auto><i id=t>x</i><x-a><template shadowrootmode=open><style>b:dir(rtl) { color: rgb(2 0 0) }</style>\
         <b id=b>x</b></template></x-a></div>",
    );
    let mut scoped = ScopedSheets::new();
    scoped.collect(&doc, &cx(), None);
    let cx = cx().with_shadow(&scoped);
    let sheets = collect_sheets(&doc, &cx);
    let mut s = compute_styles_with(&doc, &cx, &sheets);
    let is = |doc: &Document, s: &StyleMap| s.get(id(doc, "b")).unwrap().text.color.r;
    assert_eq!(is(&doc, &s), 0);
    let text = doc.first_child(id(&doc, "t")).unwrap();
    doc.set_text(text, "\u{5d0}").unwrap();
    s.restyle(&doc, &cx, &sheets, &[StyleChange::text(text)]);
    assert_eq!(is(&doc, &s), 2);
}

#[test]
fn slots_with_something_in_them() {
    let css = "<style>slot { color: rgb(1 0 0) } :has-slotted { color: rgb(2 0 0) }</style>";
    check(
        &format!(
            "<x-a><template>{css}<slot id=a>fallback</slot><slot id=b name=n></slot></template><p slot=n></p></x-a>\
             <x-b><template><x-a><template>{css}<slot id=c></slot></template><slot><p></p></slot></x-a></template></x-b>\
             <x-b><template><x-a><template>{css}<slot id=d></slot></template><slot></slot></x-a></template></x-b>"
        ),
        &[("a", 1), ("b", 2), ("c", 2), ("d", 1)],
    );
}

fn component(i: usize) -> String {
    format!(
        "<x-card id=c{i}><template shadowrootmode=open><style>:host {{ display: block; color: rgb(1 0 0) }}\
         h2 {{ font-size: 20px }} .body {{ padding: 4px }} ::slotted(p) {{ margin: 0 }}</style>\
         <h2 part=title>t</h2><div class=body><slot></slot></div></template><p>text</p></x-card>"
    )
}

#[test]
fn instances_share_everything() {
    let page = |n: usize| {
        let all: String = (0..n).map(component).collect();
        parse(&format!(
            "<style>x-card::part(title) {{ color: rgb(2 0 0) }}</style>{all}"
        ))
    };
    let measure = |n: usize| {
        let doc = page(n);
        let mut scoped = ScopedSheets::new();
        scoped.collect(&doc, &cx(), None);
        assert_eq!(scoped.count(), (n, 1), "one scope");
        assert_eq!(scoped.sheets().count(), 1, "one sheet");
        let with = cx().with_shadow(&scoped);
        let sheets = collect_sheets(&doc, &with);
        let mut s = compute_styles_with(&doc, &with, &sheets);
        s.restyle(&doc, &with, &sheets, &[]);
        let m = s.memory_usage();
        (scoped.memory_usage(), m, s.styles().len())
    };
    let (few, many) = (measure(100), measure(1100));
    assert_eq!(few.2, many.2, "the same styles");
    let per = |a: usize, b: usize| (b as f64 - a as f64) / 1000.0;
    let sheets = per(few.0, many.0);
    let index = per(few.1.index_bytes, many.1.index_bytes);
    let rest = per(
        few.1.total() - few.1.index_bytes,
        many.1.total() - many.1.index_bytes,
    );
    println!("per instance: sheets {sheets} B, style index {index} B, styles and rules {rest} B");
    assert!(sheets < 64.0, "{sheets}");
    assert!(rest < 32.0, "{rest}");
}

#[test]
fn adopted_sheets() {
    let doc = parse(
        "<x-a id=a><template shadowrootmode=open><style>i { color: rgb(1 0 0) }</style><i id=i>x</i></template></x-a>\
         <x-a id=b><template shadowrootmode=open><i id=j>x</i></template></x-a>",
    );
    let text = RefCell::new("i { color: rgb(2 0 0) }".to_string());
    let give = |_: NodeId, add: &mut dyn FnMut(u32, &str)| add(1, &text.borrow());
    let mut scoped = ScopedSheets::new();
    scoped.collect(
        &doc,
        &cx(),
        Some(&Adopted {
            version: 1,
            sheets: &give,
        }),
    );
    let sheets = collect_sheets(&doc, &cx());
    let mut s = compute_styles_with(&doc, &cx().with_shadow(&scoped), &sheets);
    let get = |s: &StyleMap| ["i", "j"].map(|n| s.get(id(&doc, n)).unwrap().text.color.r);
    // After those in the tree.
    assert_eq!(get(&s), [2, 2]);
    *text.borrow_mut() = "i { color: rgb(3 0 0) } :host { color: rgb(4 0 0) }".into();
    let version = scoped.version();
    let again = Adopted {
        version: 1,
        sheets: &give,
    };
    assert!(
        !scoped.update(&doc, &cx(), &[], Some(&again)),
        "same version"
    );
    assert!(scoped.update(
        &doc,
        &cx(),
        &[],
        Some(&Adopted {
            version: 2,
            sheets: &give
        })
    ));
    assert_ne!(scoped.version(), version);
    let r = s.restyle(&doc, &cx().with_shadow(&scoped), &sheets, &[]);
    assert!(!r.full);
    assert_eq!(get(&s), [3, 3]);
    assert_eq!(s.get(id(&doc, "a")).unwrap().text.color.r, 4);
}

#[test]
fn hosts_nested_10000_deep() {
    let mut doc = parse("<style>:host-context(p) { color: red }</style><body><div id=top></div>");
    let mut at = id(&doc, "top");
    for i in 0..10_000 {
        let root = doc.attach_shadow(at, Default::default()).unwrap();
        let next = doc.create_element("div");
        if i % 100 == 0 {
            let style = doc.create_element("style");
            let css = doc.create_text(":host(.x) div { color: rgb(9 0 0) } div { color: rgb(5 0 0) } ::slotted(*) { margin: 0 }");
            doc.append_child(style, css).unwrap();
            doc.append_child(root, style).unwrap();
        }
        doc.append_child(root, next).unwrap();
        at = next;
    }
    doc.update_slots();
    let mut scoped = ScopedSheets::new();
    scoped.collect(&doc, &cx(), None);
    let cx = cx().with_shadow(&scoped);
    let sheets = collect_sheets(&doc, &cx);
    let mut s = compute_styles_with(&doc, &cx, &sheets);
    assert_eq!(s.get(at).unwrap().text.color.r, 5);
    let top = id(&doc, "top");
    let change = StyleChange::attribute(&doc, top, "class");
    doc.set_attr(top, "class", "x").unwrap();
    s.restyle(&doc, &cx, &sheets, &[change]);
    let removed = StyleChange::removed(&doc, top).unwrap();
    doc.detach(top).unwrap();
    scoped.update(
        &doc,
        &StyleContext::new(800.0, 600.0),
        std::slice::from_ref(&removed),
        None,
    );
}

#[test]
fn has_next_to_host_looks_into_the_tree() {
    check(
        "<x-a id=a class=x><template><style>\
           :host:has(.in) { color: rgb(1 0 0) } :host:has(.out) { color: rgb(2 0 0) }\
           :host(.x):has(> .in > u) b { color: rgb(3 0 0) } :host:has(> u) b { color: rgb(4 0 0) }\
           :host:not(:has(.none), :has(~ i)) s { color: rgb(5 0 0) } :host:not(:has(.in)) s { color: rgb(6 0 0) }\
           :host:has(:is(.x .in)) s { color: rgb(7 0 0) } :host:HAS(.none, .in) i { color: rgb(8 0 0) }\
           :host:has(.in) q { color: rgb(1 0 0) } :host q { color: rgb(2 0 0) }</style>\
           <div class=in><u>x</u></div><b id=b>x</b><s id=s>x</s><i id=i>x</i><q id=q>x</q></template>\
         <div class=out>x</div></x-a><i class=in>x</i>",
        &[("a", 1), ("b", 3), ("s", 5), ("i", 8), ("q", 1)],
    );
    // Pages cannot write what stands for it.
    assert!(!supports_selector(":host(:-host-has(a))"));
    assert!(supports_selector(":host:has(> a, b)"));
    assert!(!supports_selector(":host:has(:has(a))"));
}

// ----- random changes -----

struct Rng(u64);

impl Rng {
    fn below(&mut self, n: usize) -> usize {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        (self.0 % n as u64) as usize
    }
    fn pick(&mut self, all: &[&'static str]) -> &'static str {
        all[self.below(all.len())]
    }
    fn chance(&mut self, percent: usize) -> bool {
        self.below(100) < percent
    }
}

const TAGS: &[&str] = &["div", "div", "x-a", "x-b", "slot", "slot", "p", "b", "li"];
const CLASSES: &[&str] = &["c0", "c1", "c2"];
const PARTS: &[&str] = &["p", "q", "p q", "r"];
const EXPORTS: &[&str] = &["p", "p: q", "q: p, r", "r: p, r: q", "p, q, r"];

fn compound(r: &mut Rng, depth: usize) -> String {
    let mut s = String::new();
    if r.chance(35) {
        s.push_str(r.pick(TAGS));
    }
    if r.chance(45) || s.is_empty() {
        s.push_str(&format!(".{}", r.pick(CLASSES)));
    }
    if r.chance(35) {
        let more = match r.below(if depth > 1 { 9 } else { 12 }) {
            0 => ":first-child",
            1 => ":last-child",
            2 => ":nth-child(2n)",
            3 => ":empty",
            4 => ":hover",
            5 => ":defined",
            6 => ":not(:defined)",
            7 => ":root",
            8 => r.pick(&[":lang(de)", ":has-slotted", ":not(:has-slotted)"]),
            9 => return format!("{s}:has({})", complex(r, 2)),
            10 => return format!("{s}:not({})", complex(r, 2)),
            _ => return format!("{s}:is({}, {})", complex(r, 2), compound(r, 2)),
        };
        s.push_str(more);
    }
    s
}

fn complex(r: &mut Rng, depth: usize) -> String {
    let mut s = compound(r, depth);
    while r.chance(35) {
        s = format!(
            "{s}{}{}",
            r.pick(&[" ", " ", " > ", " + ", " ~ "]),
            compound(r, depth)
        );
    }
    s
}

fn selector(r: &mut Rng) -> String {
    let host = |r: &mut Rng| match r.below(6) {
        3 => format!(":host:has({})", complex(r, 2)),
        4 => format!(
            ":host({}):not(:has({}{}))",
            compound(r, 2),
            r.pick(&["", "> ", "~ "]),
            complex(r, 2)
        ),
        0 => ":host".to_string(),
        1 => format!(":host({})", compound(r, 0)),
        2 => format!(":host({}:hover)", compound(r, 1)),
        _ => format!(":host-context({})", compound(r, 1)),
    };
    let s = match r.below(12) {
        0..=3 => complex(r, 0),
        4 | 5 => host(r),
        6 => format!("{} {}", host(r), complex(r, 1)),
        7 => format!("::slotted({})", compound(r, 1)),
        8 => format!("{}::slotted({})", complex(r, 1), compound(r, 1)),
        9 => format!("{}{}::slotted(*)", host(r), r.pick(&[" ", " > "])),
        10 => format!(
            "{}::part({}){}",
            complex(r, 1),
            r.pick(PARTS),
            r.pick(&["", ":hover"])
        ),
        _ => format!("::part({})", r.pick(PARTS)),
    };
    match r.chance(10) {
        true => format!("{s}::before"),
        false => s,
    }
}

fn sheet(r: &mut Rng) -> String {
    let mut css = String::new();
    for _ in 0..1 + r.below(7) {
        let decl = match r.below(6) {
            0 => format!("color: rgb({} 0 0)", r.below(9)),
            1 => format!("color: rgb({} 0 0) !important", r.below(9)),
            2 => format!("--v: {}px", r.below(9)),
            3 => format!("margin-left: var(--v, {}px)", r.below(9)),
            4 => format!("content: 'x'; padding-top: {}px", r.below(9)),
            _ => format!("width: {}px; font-size: {}px", r.below(9), 10 + r.below(3)),
        };
        let rule = format!("{} {{ {decl} }}", selector(r));
        css.push_str(&match r.below(10) {
            0 => format!("@layer {} {{ {rule} }}", r.pick(&["a", "b"])),
            1 => format!(
                "@media (min-width: {}px) {{ {rule} }}",
                r.pick(&["500", "900"])
            ),
            2 | 3 => format!(
                "@scope {} {{ {rule} }}",
                r.pick(&[
                    "",
                    "(:host)",
                    "(:host(.a))",
                    "(div)",
                    "(.a) to (.b)",
                    "to (:scope > *)"
                ])
            ),
            _ => rule,
        });
    }
    css
}

struct Page {
    doc: Document,
    states: ElementStates,
    known: RefCell<HashSet<NodeId>>,
    adopted: Vec<String>,
    version: u64,
    sheets: Vec<String>,
}

impl Page {
    fn new(r: &mut Rng) -> Page {
        let sheets: Vec<String> = (0..5).map(|_| sheet(r)).collect();
        let html = format!("<style>{}{}</style><body><div></div>", sheet(r), sheet(r));
        let mut p = Page {
            doc: parse(&html),
            states: ElementStates::new(),
            known: RefCell::default(),
            adopted: (0..3).map(|_| sheet(r)).collect(),
            version: 1,
            sheets,
        };
        let body = p.body();
        for _ in 0..4 {
            let n = p.build(r, 0);
            p.doc.append_child(body, n).unwrap();
        }
        p.doc.update_slots();
        p.doc.take_slot_changes();
        p.doc.set_mutation_tracking(true);
        p
    }

    fn body(&self) -> NodeId {
        let mut nodes = self.doc.descendants(self.doc.root());
        nodes
            .find(|n| self.doc.tag_name(*n) == Some("body"))
            .unwrap()
    }

    fn attrs(&mut self, r: &mut Rng, n: NodeId) {
        if r.chance(60) {
            self.doc.set_attr(n, "class", r.pick(CLASSES)).unwrap();
        }
        if r.chance(15) {
            self.doc.set_attr(n, "slot", r.pick(&["n", "m"])).unwrap();
        }
        if r.chance(20) {
            self.doc.set_attr(n, "part", r.pick(PARTS)).unwrap();
        }
        if r.chance(20) {
            self.doc
                .set_attr(n, "exportparts", r.pick(EXPORTS))
                .unwrap();
        }
        if self.doc.tag_name(n) == Some("slot") && r.chance(40) {
            self.doc.set_attr(n, "name", r.pick(&["n", "m"])).unwrap();
        }
    }

    fn build(&mut self, r: &mut Rng, depth: usize) -> NodeId {
        let n = self.doc.create_element(r.pick(TAGS));
        self.attrs(r, n);
        if depth < 4 {
            for _ in 0..r.below(4) {
                let c = self.build(r, depth + 1);
                self.doc.append_child(n, c).unwrap();
            }
            if r.chance(40) {
                self.attach(r, n, depth);
            }
        }
        n
    }

    fn attach(&mut self, r: &mut Rng, n: NodeId, depth: usize) -> bool {
        let Ok(root) = self.doc.attach_shadow(n, Default::default()) else {
            return false;
        };
        for _ in 0..r.below(3) {
            let style = self.style(r);
            self.doc.append_child(root, style).unwrap();
        }
        for _ in 0..1 + r.below(3) {
            let c = self.build(r, depth + 1);
            self.doc.append_child(root, c).unwrap();
        }
        true
    }

    fn style(&mut self, r: &mut Rng) -> NodeId {
        let style = self.doc.create_element("style");
        let css = self.sheets[r.below(self.sheets.len())].clone();
        let text = self.doc.create_text(&css);
        self.doc.append_child(style, text).unwrap();
        style
    }

    /// Any element but those above the body, or a shadow root if asked for.
    fn some(&self, r: &mut Rng, roots: bool) -> NodeId {
        let of = |n: &NodeId| {
            if self.doc.is_shadow_root(*n) {
                return roots;
            }
            let tag = self.doc.tag_name(*n);
            tag.is_some_and(|t| !["html", "head", "body", "style"].contains(&t))
        };
        let all: Vec<NodeId> = all(&self.doc).into_iter().filter(of).collect();
        match all.len() {
            0 => self.body(),
            n => all[r.below(n)],
        }
    }

    fn mutate(&mut self, r: &mut Rng) -> Vec<StyleChange> {
        let body = self.body();
        let n = self.some(r, false);
        let into = self.some(r, true);
        match r.below(20) {
            0..=7 => {
                let name = r.pick(&[
                    "class",
                    "class",
                    "slot",
                    "name",
                    "part",
                    "exportparts",
                    "lang",
                ]);
                let c = StyleChange::attribute(&self.doc, n, name);
                let v = match name {
                    "class" => r.pick(CLASSES),
                    "part" => r.pick(PARTS),
                    "exportparts" => r.pick(EXPORTS),
                    "lang" => r.pick(&["de", "en"]),
                    _ => r.pick(&["n", "m"]),
                };
                match r.chance(30) {
                    true => drop(self.doc.remove_attr(n, name)),
                    false => self.doc.set_attr(n, name, v).unwrap(),
                }
                vec![c]
            }
            8..=10 => {
                let new = self.build(r, 2);
                let first = self.doc.first_child(into).filter(|_| r.chance(50));
                self.doc.insert_before(into, new, first).unwrap();
                vec![StyleChange::inserted(new)]
            }
            11 | 12 if n != body => {
                let c = StyleChange::removed(&self.doc, n).unwrap();
                if let StyleChange::Removed { nodes, .. } = &c {
                    nodes.iter().for_each(|n| self.states.remove(*n));
                    self.known.borrow_mut().retain(|n| !nodes.contains(n));
                }
                self.doc.remove(n).unwrap();
                vec![c]
            }
            13 if n != body => {
                let c = StyleChange::removed(&self.doc, n).unwrap();
                if self.doc.append_child(into, n).is_err() {
                    return vec![];
                }
                vec![c, StyleChange::inserted(n)]
            }
            14 => {
                self.attach(r, n, 2);
                vec![]
            }
            15 => {
                self.known.borrow_mut().insert(n);
                vec![StyleChange::Defined { node: n }]
            }
            16 => self.states.set_hovered(&self.doc, Some(n)),
            17 => {
                let css = sheet(r);
                let i = r.below(self.adopted.len());
                self.adopted[i] = css;
                self.version += 1;
                vec![]
            }
            // Style sheets in shadow trees come, go and change.
            _ => {
                let roots = |n: &NodeId| self.doc.is_shadow_root(*n);
                let Some(root) = all(&self.doc).into_iter().rfind(roots) else {
                    return vec![];
                };
                let mut kids = self.doc.children(root);
                let old = kids.find(|c| self.doc.tag_name(*c) == Some("style"));
                match old.filter(|_| r.chance(70)) {
                    Some(s) if r.chance(50) => {
                        let text = self.doc.first_child(s).unwrap();
                        let css = sheet(r);
                        self.doc.set_text(text, &css).unwrap();
                        vec![StyleChange::text(text)]
                    }
                    Some(s) => {
                        let c = StyleChange::removed(&self.doc, s).unwrap();
                        self.doc.remove(s).unwrap();
                        vec![c]
                    }
                    None => {
                        let s = self.style(r);
                        self.doc.append_child(root, s).unwrap();
                        vec![StyleChange::inserted(s)]
                    }
                }
            }
        }
    }
}

fn run(seed: u64, steps: usize) -> (usize, usize, usize) {
    let r = &mut Rng(seed.wrapping_mul(0x9e37_79b9_7f4a_7c15) | 1);
    let mut page = Page::new(r);
    // In some, elements enter and leave the top layer.
    let layer = &mut Rng(seed ^ 0x7070_7070 | 1);
    if seed % 3 == 0 {
        for s in page.sheets.iter_mut().chain(&mut page.adopted) {
            let of = [
                ":host(:popover-open)",
                ":popover-open",
                "::slotted(:popover-open)",
                "::part(p):popover-open",
                ":host",
                "",
                "::slotted(*)",
                "::part(q)",
                ":not(:popover-open)",
            ];
            let end = layer.pick(&["", "::backdrop", "::backdrop"]);
            let of = layer.pick(&of);
            s.push_str(&format!(
                "{of}{end} {{ color: rgb({} 0 0) }}",
                layer.below(9)
            ));
        }
    }
    let mut scoped = ScopedSheets::new();
    let mut map: Option<StyleMap> = None;
    // Those of the document stay.
    let sheets = collect_sheets(&page.doc, &cx());
    let (mut matched, mut all_of, mut full) = (0, 0, 0);
    for step in 0..=steps {
        let mut changes = Vec::new();
        if step > 0 {
            for _ in 0..1 + r.below(3) {
                changes.extend(page.mutate(r));
            }
            if seed % 3 == 0 && layer.chance(60) {
                let all: Vec<NodeId> = all(&page.doc)
                    .into_iter()
                    .filter(|n| page.doc.is_element(*n))
                    .collect();
                let mut top = page.states.top_layer().to_vec();
                top.retain(|_| layer.chance(70));
                let n = all[layer.below(all.len())];
                if !top.contains(&n) {
                    changes.push(StyleChange::attribute(&page.doc, n, "popover"));
                    page.doc.set_attr(n, "popover", "").unwrap();
                    top.insert(layer.below(top.len() + 1), n);
                }
                let top: Vec<_> = top
                    .into_iter()
                    .map(|n| (n, ElementState::POPOVER_OPEN))
                    .collect();
                changes.extend(page.states.set_top_layer(&top));
            }
        }
        for m in page.doc.take_mutations() {
            match m.kind {
                lean_dom::MutationKind::ShadowAttached => {
                    changes.push(StyleChange::ShadowAttached { host: m.target })
                }
                lean_dom::MutationKind::SlotChanged => {
                    changes.push(StyleChange::SlotChanged { slot: m.target })
                }
                _ => {}
            }
        }
        page.doc.take_slot_changes();
        let doc = &page.doc;
        let give = |root: NodeId, add: &mut dyn FnMut(u32, &str)| {
            // Which ones depends on the host only.
            let i = doc.shadow_host(root).map_or(0, |h| h.index() % 5);
            if let Some(css) = page.adopted.get(i) {
                add(i as u32 + 10 * page.version as u32, css);
            }
        };
        let adopted = Adopted {
            version: page.version,
            sheets: &give,
        };
        let is_defined = |n: NodeId| page.known.borrow().contains(&n);
        let plain = cx().with_states(&page.states).with_defined(&is_defined);
        if map.is_none() {
            scoped.collect(doc, &plain, Some(&adopted));
        } else {
            scoped.update(doc, &plain, &changes, Some(&adopted));
        }
        let with = plain.clone().with_shadow(&scoped);
        let mut listed = 0;
        let map = match &mut map {
            None => map.insert(compute_styles_with(doc, &with, &sheets)),
            Some(m) => {
                let result = m.restyle(doc, &with, &sheets, &changes);
                full += result.full as usize;
                listed = result.restyled;
                m
            }
        };
        let mut again = ScopedSheets::new();
        again.collect(doc, &plain, Some(&adopted));
        let mut with = plain.with_shadow(&again);
        with.threads = 1 + 2 * (step % 2);
        let fresh = compute_styles_with(doc, &with, &sheets);
        for n in all(doc) {
            let both = |m: &StyleMap| {
                [
                    m.get(n),
                    m.before(n),
                    m.after(n),
                    m.marker(n),
                    m.backdrop(n),
                ]
                .map(|s| s.cloned())
            };
            let (a, b) = (both(map), both(&fresh));
            if a != b {
                let lines = |s| {
                    format!("{s:#?}")
                        .lines()
                        .map(String::from)
                        .collect::<Vec<_>>()
                };
                let (a, b) = (lines(a), lines(b));
                let diff: Vec<_> = a.iter().zip(&b).filter(|(a, b)| a != b).take(5).collect();
                let mut around = String::new();
                let up = |n: &NodeId| doc.flat_parent(*n).or_else(|| doc.parent(*n));
                for n in std::iter::successors(Some(n), up) {
                    let attrs = ["class", "slot", "name", "part", "exportparts"];
                    let attrs = attrs.map(|a| doc.attr_by_name(n, a).unwrap_or("-"));
                    let root = doc.containing_shadow_root(n);
                    let tag = doc.tag_name(n);
                    around += &format!("  {n:?} {tag:?} {attrs:?} in {root:?}\n");
                    let mut css = |_, css: &str| around += &format!("    adopts {css}\n");
                    if let Some(own) = doc.shadow_root(n) {
                        give(own, &mut css);
                        let is_style = |c: &NodeId| doc.tag_name(*c) == Some("style");
                        for c in doc.children(own).filter(is_style) {
                            around += &format!("    sheet {}\n", doc.text_content(c));
                        }
                    }
                }
                let main = doc
                    .descendants(doc.root())
                    .find(|c| doc.tag_name(*c) == Some("style"));
                let main = main.map(|c| doc.text_content(c));
                panic!("seed {seed} step {step}: {n:?} differs {diff:?}\n{changes:?}\n{around}{main:?}");
            }
        }
        assert_eq!(
            map.element_count(),
            fresh.element_count(),
            "seed {seed} step {step}"
        );
        matched += listed;
        all_of += fresh.element_count();
    }
    (matched, all_of, full)
}

#[test]
fn random_changes_match_a_full_run() {
    let first: u64 = std::env::var("SEED").map_or(1, |v| v.parse().unwrap());
    let default = if cfg!(debug_assertions) { 150 } else { 2_000 };
    let rounds: u64 = std::env::var("ROUNDS").map_or(default, |v| v.parse().unwrap());
    let (mut matched, mut all, mut full) = (0, 0, 0);
    for seed in first..first + rounds {
        let (m, a, f) = run(seed, 20);
        (matched, all, full) = (matched + m, all + a, full + f);
    }
    assert!(full < rounds as usize, "{full} full runs");
    println!(
        "{} % matched again, {full} full runs in {}",
        matched * 100 / all,
        rounds * 20
    );
}

#[test]
fn sheets_follow_what_happens_to_style_elements() {
    let mut doc = parse(
        "<x-a id=host><template shadowrootmode=open><style id=s>p { color: rgb(2 0 0) }</style>\
         <p id=in>x</p></template></x-a>",
    );
    let mut scoped = ScopedSheets::new();
    scoped.collect(&doc, &cx(), None);
    let color = |doc: &Document, scoped: &ScopedSheets| {
        let map = compute_styles_with(doc, &cx().with_shadow(scoped), &collect_sheets(doc, &cx()));
        map.get(id(doc, "in")).unwrap().text.color.r
    };
    assert_eq!(color(&doc, &scoped), 2);
    // Only its text goes, the element stays.
    let style = id(&doc, "s");
    let text = doc.first_child(style).unwrap();
    let gone = StyleChange::removed(&doc, text).unwrap();
    doc.remove(text).unwrap();
    assert!(scoped.update(&doc, &cx(), &[gone], None));
    assert_eq!(color(&doc, &scoped), 0);
    assert!(!scoped.update(&doc, &cx(), &[], None));
}

#[test]
fn sheets_fit_until_a_media_query_answers_otherwise() {
    let doc = parse(
        "<style media='(max-width: 500px)'>p { color: red }</style><style>p { top: 0 }</style>\
         <x-a><template shadowrootmode=open><style media='(max-width: 300px)'>p { left: 0 }</style></template></x-a>",
    );
    let sized = |w| StyleContext::new(w, 600.0);
    let sheets = collect_sheets(&doc, &sized(800.0));
    assert!(sheets.depends_on_media());
    assert!(
        sheets.fits(&sized(800.0)) && sheets.fits(&sized(501.0)) && !sheets.fits(&sized(400.0))
    );
    let mut scoped = ScopedSheets::new();
    scoped.collect(&doc, &sized(800.0), None);
    assert!(scoped.fits(&sized(400.0)) && !scoped.fits(&sized(200.0)));
}

#[test]
fn a_cache_gives_the_same_sheets_again() {
    let mut doc = parse(
        "<style>p { color: rgb(1 0 0) }</style><style>i { color: rgb(2 0 0) }</style><p id=p>x</p>",
    );
    let mut cache = SheetCache::default();
    let first = cache.collect(&doc, &cx(), None);
    let again = cache.collect(&doc, &cx(), None);
    let at = |s: &SheetSet| {
        s.sheets()
            .map(|s| std::ptr::from_ref(s) as usize)
            .collect::<Vec<_>>()
    };
    assert_eq!(at(&first), at(&again));
    assert!(first.memory_usage() > 0);
    // One more, and one behind all others.
    let head = doc.parent(id(&doc, "p")).unwrap();
    let style = doc.create_element("style");
    let text = doc.create_text("p { top: 1px }");
    doc.append_child(style, text).unwrap();
    doc.append_child(head, style).unwrap();
    let more = cache.collect(&doc, &cx(), Some("p { color: rgb(9 0 0) }"));
    assert_eq!(at(&more)[..2], at(&first)[..]);
    assert_eq!(at(&more).len(), 4);
    let map = compute_styles_with(&doc, &cx(), &more);
    assert_eq!(map.get(id(&doc, "p")).unwrap().text.color.r, 9);
}

#[test]
fn paint_of_drawings_is_carried_by_custom_properties() {
    let doc = parse(
        "<style>:root { --c: teal } path { fill: var(--c); stroke:red!important } #b { fill: inherit }</style>\
         <svg><path id=a></path><g><path id=b style='stroke:blue'></path></g></svg>",
    );
    let map = styles(&doc);
    let of = |name: &str, property| {
        let s = map.get(id(&doc, name)).unwrap();
        s.custom_property(PAINT_PROPERTIES.iter().find(|p| p.0 == property).unwrap().1)
            .map(|v| v.trim().to_owned())
    };
    assert_eq!(of("a", "fill").as_deref(), Some("teal"));
    assert_eq!(of("a", "stroke").as_deref(), Some("red"));
    assert_eq!(of("b", "fill"), None);
}

/// The same question about a host has another answer for another `:scope`.
#[test]
fn what_a_host_has_depends_on_the_scope() {
    check(
        "<x-a><template><style>\
           @scope (.r) { :host:has(:scope > .x) .t { color: rgb(1 0 0) } }\
           </style><div class=r><b class=x>x</b><i class=t id=one>x</i></div>\
           <div class=r><i class=t id=two>x</i></div>\
           <div class=r><b class=x>x</b><i class=t id=three>x</i></div></template></x-a>",
        &[("one", 1), ("two", 0), ("three", 1)],
    );
}

#[test]
fn webstates_part_styles_follow_the_control() {
    let doc = parse(
        "<style>x-a::part(key) { color: rgb(1 0 0) }
          x-a::part(key):disabled { color: rgb(2 0 0) }
          x-a::part(key):checked { color: rgb(3 0 0) }
          x-a::part(key):where(:hover) { color: rgb(4 0 0) }
          x-a::part(key):is(:focus) { color: rgb(5 0 0) }
          x-a::part(key):is(button, [id]) { color: rgb(9 0 0) }</style>
         <x-a><template shadowrootmode=open>
          <button part=key id=a disabled></button><button part=key id=b></button>
          <input type=checkbox part=key id=c checked></template></x-a>",
    );
    let mut states = ElementStates::new();
    let colors = |states: &ElementStates| {
        let map = compute_styles(&doc, &cx().with_states(states));
        ["a", "b", "c"].map(|name| map.get(id(&doc, name)).unwrap().text.color.r)
    };
    assert_eq!(colors(&states), [2, 1, 3]);
    states.set_hovered(&doc, Some(id(&doc, "b")));
    assert_eq!(colors(&states), [2, 4, 3]);
    states.set_focused(&doc, Some(id(&doc, "b")), true);
    assert_eq!(colors(&states), [2, 5, 3]);
    states.set_hovered(&doc, None);
    states.set_focused(&doc, None, false);
    assert_eq!(colors(&states), [2, 1, 3]);
}
