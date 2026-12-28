//! Wave 3 additions: identity, atoms, clone, fragments, mutation log, depth cap.

use lean_dom::{
    atoms, parse_html, parse_html_limited, serialize, Atom, Document, MutationKind, NodeId,
    NodeKind, ParseLimits, ParseOptions,
};

fn find(d: &Document, name: &str) -> NodeId {
    d.descendants(d.root())
        .find(|&n| d.tag_name(n) == Some(name))
        .unwrap()
}

#[test]
fn atom_from_index_is_checked() {
    let mut d = Document::new();
    let custom = d.intern("my-custom-name");
    assert_eq!(Atom::from_index(atoms::DIV.index()), Some(atoms::DIV));
    assert_eq!(Atom::from_index(custom.index()), None);
    assert_eq!(d.atom_from_index(custom.index()), Some(custom));
    assert_eq!(d.atom_from_index(atoms::SPAN.index()), Some(atoms::SPAN));
    assert_eq!(d.atom_from_index(custom.index() + 1), None);
    assert_eq!(d.atom_from_index(u32::MAX), None);
}

#[test]
fn node_identity_is_unique_and_stable() {
    let d = parse_html(b"<p>a</p><p>b</p>", None);
    let ids: Vec<NodeId> = d.descendants(d.root()).collect();
    let mut addrs: Vec<usize> = ids.iter().map(|&n| d.node_address(n)).collect();
    let again: Vec<usize> = ids.iter().map(|&n| d.node_address(n)).collect();
    assert_eq!(addrs, again);
    addrs.sort_unstable();
    addrs.dedup();
    assert_eq!(addrs.len(), ids.len());
    let stale = NodeId::from_index(d.node_capacity() + 10).unwrap();
    assert!(!addrs.contains(&d.node_address(stale)));
    assert!(std::ptr::eq(d.node_identity(ids[0]), d.node_identity(ids[0])));
    // The reference form is what `selectors::OpaqueElement::new` takes.
    let _: &lean_dom::NodeRecord = d.node_identity(ids[0]);
}

#[test]
fn legacy_body_attribute_atoms_exist() {
    for (a, s) in [
        (atoms::LINK, "link"),
        (atoms::VLINK, "vlink"),
        (atoms::ALINK, "alink"),
        (atoms::TEXT, "text"),
        (atoms::BGCOLOR, "bgcolor"),
        (atoms::BACKGROUND, "background"),
    ] {
        let d = Document::new();
        assert_eq!(d.atom_str(a), s);
        assert_eq!(d.atom(s), Some(a));
    }
    let d = parse_html(b"<body vlink=red bgcolor=blue>", None);
    let body = find(&d, "body");
    assert_eq!(d.attr(body, atoms::VLINK), Some("red"));
    assert_eq!(d.attr(body, atoms::BGCOLOR), Some("blue"));
}

#[test]
fn clone_node_shallow_and_deep() {
    let mut d = parse_html(
        b"<div id=a class='x y' data-k=v><p>one<!--c--></p><template><b>t</b></template></div>",
        None,
    );
    let div = find(&d, "div");
    let shallow = d.clone_node(div, false);
    assert!(d.parent(shallow).is_none() && d.first_child(shallow).is_none());
    assert_eq!(d.attr_by_name(shallow, "data-k"), Some("v"));
    assert_eq!(d.id(shallow), d.id(div));
    assert_eq!(d.classes(shallow), d.classes(div));
    let deep = d.clone_node(div, true);
    assert_ne!(deep, div);
    assert_eq!(serialize(&d, deep), serialize(&d, div));
    // Independent copy.
    d.set_attr(deep, "data-k", "changed").unwrap();
    assert_eq!(d.attr_by_name(div, "data-k"), Some("v"));
    let tpl = find(&d, "template");
    assert_eq!(d.text_content(d.template_contents(tpl).unwrap()), "t");
    // Text, comment, doctype, document, stale.
    let text = d.descendants(div).find(|&n| d.is_text(n)).unwrap();
    let t2 = d.clone_node(text, true);
    assert_eq!(d.text(t2), Some("one"));
    let doc = d.clone_node(d.root(), true);
    assert_eq!(d.kind(doc), Some(NodeKind::DocumentFragment));
    assert_eq!(d.children(doc).count(), d.children(d.root()).count());
    let dead = d.create_element("i");
    d.remove(dead).unwrap();
    let f = d.clone_node(dead, true);
    assert_eq!(d.kind(f), Some(NodeKind::DocumentFragment));
    // Very deep clone does not overflow.
    let top = d.create_element("div");
    let mut cur = top;
    for _ in 0..100_000 {
        let c = d.create_element("i");
        d.append_child(cur, c).unwrap();
        cur = c;
    }
    let copy = d.clone_node(top, true);
    assert_eq!(d.descendants(copy).count(), 100_000);
}

#[test]
fn parse_fragment_follows_the_context() {
    let mut d = parse_html(b"<!DOCTYPE html><div id=host></div><table id=t></table>", None);
    let host = find(&d, "div");
    let before = d.node_count();
    let nodes = d.parse_fragment(host, "<p>a<b>b</b></p>text<!--c-->");
    assert_eq!(nodes.len(), 3);
    assert!(nodes.iter().all(|&n| d.parent(n).is_none()));
    for &n in &nodes {
        d.append_child(host, n).unwrap();
    }
    assert_eq!(serialize(&d, host), "<div id=\"host\"><p>a<b>b</b></p>text<!--c--></div>");
    // Nothing leaked: only the 6 new nodes (p, a, b, b-text, text, comment).
    assert_eq!(d.node_count(), before + 6);
    assert_eq!(d.children(d.root()).count(), 2); // doctype + html

    // Context decides the tokenizer and the insertion mode.
    let table = find(&d, "table");
    let rows = d.parse_fragment(table, "<tr><td>x</td></tr>");
    assert_eq!(d.tag_name(rows[0]), Some("tbody"));
    let tr = d.parse_fragment(find(&d, "div"), "<tr><td>x</td></tr>");
    assert_eq!(serialize(&d, tr[0]), "x"); // `tr`/`td` are ignored in a div
    let style = d.create_element("style");
    let css = d.parse_fragment(style, "a<b>c</b>");
    assert_eq!(css.len(), 1);
    assert_eq!(d.text(css[0]), Some("a<b>c</b>"));
    let tpl = d.create_element("template");
    let t = d.parse_fragment(tpl, "<tr><td>x</td></tr>");
    assert_eq!(d.tag_name(t[0]), Some("tr"));
    // Scripts parse but do not run; entities decode; empty input is empty.
    assert!(d.parse_fragment(host, "").is_empty());
    let amp = d.parse_fragment(host, "&amp;&lt;");
    assert_eq!(d.text(amp[0]), Some("&<"));
    // Bad contexts.
    assert!(d.parse_fragment(d.root(), "<p>").is_empty());
    let dead = d.create_element("i");
    d.remove(dead).unwrap();
    assert!(d.parse_fragment(dead, "<p>").is_empty());
}

#[test]
fn detach_advances_revisions_without_collecting_mutations() {
    let mut doc = Document::new();
    let node = doc.create_element("input");
    doc.append_child(doc.root(), node).unwrap();
    let (changes, structure) = doc.revisions();
    doc.detach(node).unwrap();
    assert_eq!(doc.revisions(), (changes + 1, structure + 1));
    assert!(doc.take_mutations().is_empty());
}

#[test]
fn mutation_log_records_and_costs_nothing_when_off() {
    let mut d = Document::new();
    let div = d.create_element("div");
    d.append_child(d.root(), div).unwrap();
    assert!(!d.mutation_tracking());
    d.set_attr(div, "a", "1").unwrap();
    assert!(d.take_mutations().is_empty());

    d.set_mutation_tracking(true);
    let (p, t) = (d.create_element("p"), d.create_text("x"));
    d.append_child(div, p).unwrap();
    d.append_child(p, t).unwrap();
    d.set_attr(div, "Class", "k").unwrap();
    let class = d.atom("class").unwrap();
    d.set_text(t, "y").unwrap();
    d.append_text(t, "z").unwrap();
    assert!(d.remove_attr(div, "class").unwrap());
    assert!(!d.remove_attr(div, "class").unwrap());
    let other = d.create_element("section");
    d.append_child(d.root(), other).unwrap();
    d.append_child(other, p).unwrap(); // a move: removed + inserted
    d.detach(p).unwrap();
    d.remove(other).unwrap();
    let log = d.take_mutations();
    let kinds: Vec<_> = log.iter().map(|m| (m.kind, m.target, m.node, m.attr)).collect();
    use MutationKind::*;
    assert_eq!(
        kinds,
        [
            (ChildInserted, div, Some(p), Atom::EMPTY),
            (ChildInserted, p, Some(t), Atom::EMPTY),
            (AttributeChanged, div, None, class),
            (TextChanged, t, None, Atom::EMPTY),
            (TextChanged, t, None, Atom::EMPTY),
            (AttributeChanged, div, None, class),
            (ChildInserted, d.root(), Some(other), Atom::EMPTY),
            (ChildRemoved, div, Some(p), Atom::EMPTY),
            (ChildInserted, other, Some(p), Atom::EMPTY),
            (ChildRemoved, other, Some(p), Atom::EMPTY),
            (ChildRemoved, d.root(), Some(other), Atom::EMPTY),
        ]
    );
    assert!(d.take_mutations().is_empty());
    // A fragment insert logs each child; parse_fragment itself logs nothing.
    let nodes = d.parse_fragment(div, "<i></i><b></b>");
    assert!(d.take_mutations().is_empty());
    let frag = d.create_fragment();
    for n in nodes {
        d.append_child(frag, n).unwrap();
    }
    d.take_mutations();
    d.append_child(div, frag).unwrap();
    assert_eq!(d.take_mutations().len(), 2);
    d.set_mutation_tracking(false);
    d.set_attr(div, "a", "2").unwrap();
    assert!(d.take_mutations().is_empty());
    assert_eq!(std::mem::size_of::<lean_dom::Mutation>(), 16);
}

#[test]
fn depth_cap_reparents_without_losing_nodes() {
    let src = "<div>".repeat(2000);
    let d = parse_html(src.as_bytes(), None);
    assert_eq!(d.node_count(), 2004); // document, html, head, body, 2000 divs
    let max = d
        .descendants(d.root())
        .map(|n| d.ancestors(n).count())
        .max()
        .unwrap();
    // Ancestors include the document node, so level 512 has 513 of them.
    assert!(max <= 513, "{max}");
    assert!(max >= 512, "{max}");
    // Levels: html 1, body 2, then the divs. Everything below level 4 becomes
    // a child of the level-4 div, in document order.
    let c = parse_html_limited(
        b"<div><div><div><p>1</p><p>2</p><span>3</span></div></div></div>",
        &ParseOptions::default(),
        &ParseLimits { max_depth: 4, ..Default::default() },
    );
    assert_eq!(
        serialize(&c, c.root()),
        "<html><head></head><body><div><div><div></div><p></p>1<p></p>2<span></span>3</div></div></body></html>"
    );
    assert_eq!(c.node_count(), 4 + 3 + 3 + 3);
    let off = parse_html_limited(
        src.as_bytes(),
        &ParseOptions::default(),
        &ParseLimits { max_depth: 0, ..Default::default() },
    );
    assert_eq!(off.descendants(off.root()).last().map(|n| off.ancestors(n).count()), Some(2002));
    // Fragments obey the limit too.
    let mut d = Document::new();
    d.set_max_depth(8);
    let host = d.create_element("div");
    let nodes = d.parse_fragment(host, &"<span>".repeat(100));
    assert_eq!(nodes.len(), 1);
    let depth = d.descendants(nodes[0]).map(|n| d.ancestors(n).count()).max().unwrap();
    assert!(depth <= 8, "{depth}");
    assert_eq!(d.descendants(nodes[0]).count(), 99);
}

#[test]
fn positions_by_type() {
    let doc = lean_dom::parse_html(b"<div><i></i>x<b></b><i></i><b></b><i></i></div>", None);
    let mut indexer = doc.sibling_indexer();
    let div = doc.descendants(doc.root()).find(|&n| doc.tag_name(n) == Some("div")).unwrap();
    let all: Vec<(usize, usize)> = doc
        .children(div)
        .filter(|&n| doc.is_element(n))
        .map(|n| (indexer.index_of_type(n), indexer.index_of_type_from_end(n)))
        .collect();
    assert_eq!(all, [(1, 3), (1, 2), (2, 2), (2, 1), (3, 1)]);
}

#[test]
fn what_is_typed_is_no_attribute() {
    let mut d = parse_html(b"<p><input value=markup><b>x</b></p>", None);
    let (p, input, b) = (find(&d, "p"), find(&d, "input"), find(&d, "b"));
    let markup = serialize(&d, p);
    assert_eq!((d.current_value(input), d.typed_value(input)), (Some("markup"), None));
    d.set_typed_value(input, Some("typed")).unwrap();
    assert_eq!((d.current_value(input), d.attr(input, atoms::VALUE)), (Some("typed"), Some("markup")));
    assert_eq!(serialize(&d, p), markup);
    // Another default does not change it.
    d.set_attr(input, "value", "other").unwrap();
    assert_eq!(d.current_value(input), Some("typed"));

    let input_in = |d: &Document, top| d.descendants(top).find(|&n| d.tag(n) == Some(atoms::INPUT)).unwrap();
    let copy = d.clone_node(p, true);
    let copied = input_in(&d, copy);
    let mut other = Document::new();
    let there = other.import_node(&d, p, true);
    let there = input_in(&other, there);
    assert_eq!((d.current_value(copied), other.current_value(there)), (Some("typed"), Some("typed")));
    d.set_typed_value(input, None).unwrap();
    assert_eq!((d.current_value(input), d.current_value(copied)), (Some("other"), Some("typed")));

    assert!(d.set_typed_value(b, Some("x")).is_err());
    // Whoever gets the id next has nothing of it.
    d.remove(copy).unwrap();
    assert_eq!(d.typed_value(copied), None);
    for _ in 0..8 {
        let new = d.create_element("input");
        assert_eq!(d.current_value(new), None);
    }
}
