//! Tree operations, attributes, slot reuse.

use lean_dom::{atoms, serialize, Document, DomError, Namespace, NodeId, NodeKind};

/// `<div><a></a>t<b></b></div>` attached to the document.
fn sample() -> (Document, NodeId, [NodeId; 3]) {
    let mut d = Document::new();
    let div = d.create_element("DIV");
    let kids = [
        d.create_element("a"),
        d.create_text("t"),
        d.create_element("b"),
    ];
    d.append_child(d.root(), div).unwrap();
    for k in kids {
        d.append_child(div, k).unwrap();
    }
    (d, div, kids)
}

#[test]
fn links_and_iterators() {
    let (mut d, div, [a, t, b]) = sample();
    assert_eq!(d.tag(div), Some(atoms::DIV));
    assert_eq!(d.namespace(div), Some(Namespace::Html));
    assert_eq!(d.kind(t), Some(NodeKind::Text));
    assert_eq!((d.first_child(div), d.last_child(div)), (Some(a), Some(b)));
    assert_eq!((d.prev_sibling(t), d.next_sibling(t)), (Some(a), Some(b)));
    assert_eq!(d.children(div).collect::<Vec<_>>(), [a, t, b]);
    assert_eq!(d.children(div).rev().collect::<Vec<_>>(), [b, t, a]);
    let inner = d.create_text("x");
    d.append_child(a, inner).unwrap();
    assert_eq!(
        d.descendants(d.root()).collect::<Vec<_>>(),
        [div, a, inner, t, b]
    );
    assert_eq!(d.descendants(a).collect::<Vec<_>>(), [inner]);
    assert_eq!(d.ancestors(inner).collect::<Vec<_>>(), [a, div, d.root()]);
    let mut it = d.descendants(d.root());
    it.next();
    let first = it.next().unwrap();
    it.skip_subtree(first);
    assert_eq!(it.next(), Some(t));
    assert_eq!(d.text_content(div), "xt");
}

#[test]
fn element_queries_for_selectors() {
    let (mut d, div, [a, t, b]) = sample();
    assert!(d.is_root_element(div) && !d.is_root_element(a));
    assert_eq!(d.document_element(), Some(div));
    assert_eq!(
        (d.parent_element(a), d.parent_element(div)),
        (Some(div), None)
    );
    assert_eq!(
        (d.next_element_sibling(a), d.prev_element_sibling(b)),
        (Some(b), Some(a))
    );
    assert_eq!(
        (d.first_element_child(div), d.last_element_child(div)),
        (Some(a), Some(b))
    );
    assert_eq!((d.element_index(a), d.element_index(b)), (1, 2));
    let mut ix = d.sibling_indexer();
    assert_eq!((ix.index(b), ix.index(a), ix.index(b)), (2, 1, 2));
    assert_eq!((ix.index_from_end(a), ix.index_from_end(b)), (2, 1));
    assert_eq!(ix.index(div), 1);
    assert!(d.is_empty(a) && !d.is_empty(div));
    let c = d.create_comment("c");
    let e = d.create_text("");
    d.append_child(a, c).unwrap();
    d.append_child(a, e).unwrap();
    assert!(d.is_empty(a));
    assert!(d.is_html_document());
    assert_eq!(d.tag(t), None);
}

#[test]
fn insert_and_move() {
    let (mut d, div, [a, t, b]) = sample();
    d.insert_before(div, b, Some(a)).unwrap();
    assert_eq!(serialize(&d, div), "<div><b></b><a></a>t</div>");
    d.insert_before(div, b, Some(b)).unwrap();
    d.append_child(div, b).unwrap();
    d.append_child(b, t).unwrap();
    assert_eq!(serialize(&d, div), "<div><a></a><b>t</b></div>");
    d.detach(a).unwrap();
    assert!(d.is_alive(a) && d.parent(a).is_none());
    assert_eq!(d.first_child(div), Some(b));

    let f = d.create_fragment();
    let x = d.create_text("x");
    d.append_child(f, a).unwrap();
    d.append_child(f, x).unwrap();
    d.insert_before(div, f, Some(b)).unwrap();
    assert_eq!(serialize(&d, div), "<div><a></a>x<b>t</b></div>");
    assert_eq!(d.first_child(f), None);
}

#[test]
fn refused_mutations_change_nothing() {
    let (mut d, div, [a, t, b]) = sample();
    let before = serialize(&d, d.root());
    assert_eq!(d.append_child(a, div), Err(DomError::Hierarchy));
    assert_eq!(d.append_child(a, a), Err(DomError::Hierarchy));
    assert_eq!(d.append_child(t, a), Err(DomError::Hierarchy));
    assert_eq!(d.append_child(d.root(), t), Err(DomError::Hierarchy));
    assert_eq!(d.append_child(a, d.root()), Err(DomError::Hierarchy));
    assert_eq!(d.insert_before(a, b, Some(t)), Err(DomError::NotAChild));
    assert_eq!(d.remove(d.root()), Err(DomError::Hierarchy));
    assert_eq!(d.set_text(a, "x"), Err(DomError::WrongKind));
    assert_eq!(d.set_attr(t, "x", "y"), Err(DomError::WrongKind));
    assert_eq!(serialize(&d, d.root()), before);

    // A template must not end up inside its own contents.
    let tpl = d.create_element("template");
    let contents = d.template_contents(tpl).unwrap();
    assert_eq!(d.append_child(contents, tpl), Err(DomError::Hierarchy));
    assert_eq!(d.remove(contents), Err(DomError::Hierarchy));
}

#[test]
fn attributes_and_classes() {
    let mut d = Document::new();
    let e = d.create_element("p");
    assert_eq!(
        (d.attrs(e).count(), d.id(e), d.classes(e).len()),
        (0, None, 0)
    );
    d.set_attr(e, "ID", "Main").unwrap();
    d.set_attr(e, "class", " a  b\ta\nlong-class ").unwrap();
    d.set_attr(e, "title", "one & two").unwrap();
    d.set_attr(e, "type", "hidden").unwrap();
    let names: Vec<_> = d.attrs(e).map(|a| (d.atom_str(a.name), a.value)).collect();
    let class = ("class", " a  b\ta\nlong-class ");
    assert_eq!(
        names,
        [
            ("id", "Main"),
            class,
            ("title", "one & two"),
            ("type", "hidden")
        ]
    );
    assert_eq!(d.id(e), d.atom("Main"));
    let classes: Vec<_> = d.classes(e).iter().map(|&c| d.atom_str(c)).collect();
    assert_eq!(classes, ["a", "b", "long-class"]);
    assert!(d.has_class(e, d.atom("b").unwrap()));
    assert!(d.has_class_ignore_case(e, "LONG-class") && !d.has_class_ignore_case(e, "c"));

    d.set_attr(e, "class", "z").unwrap();
    assert_eq!(d.classes(e), [d.atom("z").unwrap()]);
    assert_eq!(d.attr(e, atoms::CLASS), Some("z"));
    d.set_attr(e, "id", "").unwrap();
    assert_eq!((d.id(e), d.attr(e, atoms::ID)), (None, Some("")));
    assert_eq!(d.remove_attr(e, "CLASS"), Ok(true));
    assert_eq!(d.remove_attr(e, "class"), Ok(false));
    assert_eq!(d.remove_attr(e, "never-seen"), Ok(false));
    assert!(d.classes(e).is_empty() && d.attr(e, atoms::CLASS).is_none());
    assert_eq!(d.attr_by_name(e, "title"), Some("one & two"));

    let href = atoms::HREF;
    d.set_attr_ns(e, Namespace::XLink, href, "#x").unwrap();
    assert_eq!(
        (d.attr(e, href), d.attr_ns(e, Namespace::XLink, href)),
        (None, Some("#x"))
    );
    assert_eq!(d.attrs(e).last().unwrap().namespace, Namespace::XLink);
}

#[test]
fn many_attributes_and_classes() {
    let mut d = Document::new();
    let e = d.create_element("p");
    for i in 0..300 {
        d.set_attr(e, &format!("k{i}"), &format!("value {i}"))
            .unwrap();
    }
    for i in (0..300).step_by(2) {
        d.remove_attr(e, &format!("k{i}")).unwrap();
    }
    assert_eq!(d.attrs(e).count(), 150);
    assert_eq!(d.attr_by_name(e, "k299"), Some("value 299"));
    let list: String = (0..100_000).map(|i| format!("c{} ", i % 70_000)).collect();
    d.set_attr(e, "class", &list).unwrap();
    assert_eq!(d.classes(e).len(), 65_535);
}

#[test]
fn text_updates() {
    let mut d = Document::new();
    let (a, b) = (d.create_text("a"), d.create_comment("b"));
    for i in 0..1000 {
        d.append_text(if i % 2 == 0 { a } else { b }, "é").unwrap();
    }
    assert_eq!(d.text(a).unwrap(), format!("a{}", "é".repeat(500)));
    assert_eq!(d.text(b).unwrap(), format!("b{}", "é".repeat(500)));
    d.set_text(a, "short").unwrap();
    d.append_text(a, "er").unwrap();
    assert_eq!(d.text(a), Some("shorter"));
    d.shrink_to_fit();
    assert_eq!(
        (d.text(a), d.text(b).unwrap().len()),
        (Some("shorter"), 1001)
    );
    assert_eq!(d.text(d.root()), None);
}

#[test]
fn removed_nodes_are_recycled() {
    let mut d = Document::new();
    let body = d.create_element("body");
    d.append_child(d.root(), body).unwrap();
    let mut after_first = None;
    for round in 0..200 {
        let list = d.create_element("ul");
        d.append_child(body, list).unwrap();
        for i in 0..100 {
            let li = d.create_element("li");
            d.set_attr(li, "class", "item odd").unwrap();
            d.set_attr(
                li,
                "title",
                &format!("a fairly long title for item {i} of {round}"),
            )
            .unwrap();
            let t = d.create_text(&format!(
                "text of item {i} in round {round}, long enough to count"
            ));
            d.append_child(li, t).unwrap();
            d.append_child(list, li).unwrap();
        }
        let tpl = d.create_element("template");
        let contents = d.template_contents(tpl).unwrap();
        let inner = d.create_element("p");
        d.append_child(contents, inner).unwrap();
        d.append_child(list, tpl).unwrap();
        d.remove(list).unwrap();
        assert_eq!(d.node_count(), 2);
        for dead in [list, tpl, contents, inner] {
            assert!(!d.is_alive(dead));
        }
        let cap = d.node_capacity();
        assert_eq!(*after_first.get_or_insert(cap), cap, "slots must be reused");
    }
    let m = d.memory_usage();
    assert!(
        m.text < 300_000 && m.attributes < 300_000 && m.elements < 20_000,
        "{m:?}"
    );
    d.shrink_to_fit();
    assert_eq!(d.node_capacity(), 3);
    assert!(d.memory_usage().text == 0);
}

#[test]
fn compaction_keeps_live_data() {
    let mut d = Document::new();
    let keep = d.create_element("p");
    let text = d.create_text("kept text");
    d.append_child(keep, text).unwrap();
    d.set_attr(keep, "title", "kept value").unwrap();
    for i in 0..20_000 {
        d.set_text(text, &format!("kept text {i}")).unwrap();
        d.set_attr(
            keep,
            "style",
            &format!("left: {i}px; top: {i}px; color: red"),
        )
        .unwrap();
        let pin = d.create_comment("pin the arena tail");
        d.set_attr(keep, "data-pin", &format!("pin {i}")).unwrap();
        d.remove(pin).unwrap();
    }
    assert_eq!(d.text(text), Some("kept text 19999"));
    assert_eq!(d.attr(keep, atoms::TITLE), Some("kept value"));
    assert_eq!(
        d.attr(keep, atoms::STYLE),
        Some("left: 19999px; top: 19999px; color: red")
    );
    let m = d.memory_usage();
    assert!(m.text < 300_000 && m.attributes < 300_000, "{m:?}");
}

#[test]
fn stale_ids_are_harmless() {
    let (mut d, div, [a, t, _]) = sample();
    d.remove(div).unwrap();
    assert_eq!(
        (d.kind(a), d.parent(a), d.first_child(div)),
        (None, None, None)
    );
    assert_eq!(
        (d.next_sibling(a), d.text(t), d.tag(a), d.attr(a, atoms::ID)),
        (None, None, None, None)
    );
    assert_eq!(d.append_child(d.root(), a), Err(DomError::StaleNode));
    assert_eq!(d.remove(a), Err(DomError::StaleNode));
    assert_eq!(d.set_attr(a, "x", ""), Err(DomError::StaleNode));
    let far = NodeId::from_index(1 << 30).unwrap();
    assert_eq!(
        (d.kind(far), d.detach(far)),
        (None, Err(DomError::StaleNode))
    );
    assert_eq!(serialize(&d, a), "");
}

#[test]
fn ids_that_are_held_are_not_given_out() {
    let mut doc = Document::new();
    let [early, held, after] = [(); 3].map(|()| doc.create_element("i"));
    doc.remove(early).unwrap();
    doc.hold_ids(true);
    doc.remove(held).unwrap();
    // What was free before can be used, what goes now cannot.
    assert_eq!(doc.create_element("b"), early);
    let new = doc.create_element("b");
    assert_ne!(new, held);
    doc.remove(new).unwrap();
    assert_eq!((doc.held_count(), doc.is_alive(held)), (2, false));
    doc.shrink_to_fit();
    assert!(doc.create_element("b").index() > new.index());
    doc.hold_ids(false);
    assert_eq!(doc.held_count(), 0);
    let mut again = [doc.create_element("b"), doc.create_element("b")];
    again.sort();
    assert_eq!(again, [held, new]);
    assert!(doc.is_alive(after));
}

#[test]
fn a_namespace_without_a_prefix_does_not_hide_an_attribute() {
    let mut doc = Document::new();
    let e = doc.create_element("i");
    doc.set_attr_qualified(e, "http://www.w3.org/2000/svg", "title", "x").unwrap();
    // Whoever looks by its name alone has to look closer.
    assert!(doc.has_rare_names(e));
}

#[test]
fn an_input_that_was_for_a_password_still_is() {
    let mut doc = Document::new();
    let input = |doc: &mut Document, kind: &str| {
        let e = doc.create_element("input");
        doc.set_attr(e, "type", kind).unwrap();
        e
    };
    let (shown, bare, plain) = (input(&mut doc, " PassWord"), input(&mut doc, "password"), input(&mut doc, "text"));
    assert!(doc.holds_password(shown) && doc.holds_password(bare) && !doc.holds_password(plain));
    doc.set_attr(shown, "TYPE", "text").unwrap();
    doc.set_attr(shown, "type", "search").unwrap();
    doc.remove_attr(bare, "type").unwrap();
    doc.set_attr(plain, "type", "email").unwrap();
    assert!(doc.holds_password(shown) && doc.holds_password(bare) && !doc.holds_password(plain));
    // So are copies, here and elsewhere.
    let copy = doc.clone_node(shown, true);
    assert!(doc.holds_password(copy));
    let mut other = Document::new();
    let there = other.import_node(&doc, copy, true);
    assert!(other.holds_password(there));
    // But not what comes into its place.
    doc.remove(shown).unwrap();
    assert!(!doc.holds_password(shown));
    let next = doc.create_element("input");
    assert!(!doc.holds_password(next));
    // Other elements have types too.
    let button = doc.create_element("button");
    doc.set_attr(button, "type", "password").unwrap();
    assert!(!doc.holds_password(button));
}
