//! Shadow trees, slots, the flat tree and event paths, against the DOM and
//! HTML standards.

use std::collections::HashSet;

use lean_dom::{
    atoms, serialize, Document, DomError, HtmlOptions, HtmlParser, MutationKind, NodeId, NodeKind,
    ParseLimits, ParseOptions, ShadowRootInit, ShadowRootMode, SlotAssignment,
};

const OPEN: ShadowRootInit = ShadowRootInit {
    mode: ShadowRootMode::Open,
    delegates_focus: false,
    slot_assignment: SlotAssignment::Named,
    clonable: false,
    serializable: false,
};
const CLOSED: ShadowRootInit = ShadowRootInit { mode: ShadowRootMode::Closed, ..OPEN };
const MANUAL: ShadowRootInit = ShadowRootInit { slot_assignment: SlotAssignment::Manual, ..OPEN };
const ALL: HtmlOptions = HtmlOptions { serializable_shadow_roots: true, shadow_roots: &[] };

fn page(html: &str) -> Document {
    let mut p = HtmlParser::new(&ParseOptions::default(), &ParseLimits::default());
    p.allow_shadow_roots(true);
    p.feed(html.as_bytes());
    p.finish()
}

/// The element with this id, in any tree.
fn el(d: &Document, id: &str) -> NodeId {
    (1..d.node_capacity())
        .filter_map(NodeId::from_index)
        .find(|&n| d.id(n).is_some_and(|a| d.atom_str(a) == id))
        .unwrap_or_else(|| panic!("no {id}"))
}

fn fill(d: &mut Document, root: NodeId, html: &str) {
    let context = d.create_element("div");
    for n in d.parse_fragment(context, html) {
        d.append_child(root, n).unwrap();
    }
}

fn attach(d: &mut Document, host: &str, init: ShadowRootInit, html: &str) -> NodeId {
    let host = el(d, host);
    let root = d.attach_shadow(host, init).unwrap();
    fill(d, root, html);
    root
}

fn name(d: &Document, n: NodeId) -> String {
    match d.id(n) {
        Some(id) => d.atom_str(id).to_owned(),
        None if d.is_shadow_root(n) => format!("#{}", name(d, d.shadow_host(n).unwrap())),
        None => d.text(n).or(d.tag_name(n)).unwrap_or("document").to_owned(),
    }
}

fn names(d: &Document, nodes: &[NodeId]) -> String {
    nodes.iter().map(|&n| name(d, n)).collect::<Vec<_>>().join(" ")
}

/// The flat tree as nested names.
fn flat(d: &Document, n: NodeId) -> String {
    let inner: Vec<String> = d.flat_children(n).map(|c| flat(d, c)).collect();
    if inner.is_empty() { name(d, n) } else { format!("{}({})", name(d, n), inner.join(" ")) }
}

fn changes(d: &mut Document) -> String {
    let c = d.take_slot_changes();
    names(d, &c)
}

#[test]
fn attaching() {
    let mut d = page("<div id=a></div><img id=b><x-y id=c></x-y><svg id=e></svg><font-face id=f></font-face>");
    let a = el(&d, "a");
    let nodes = d.node_count();
    assert!(!d.has_shadow_roots());
    let root = d.attach_shadow(a, CLOSED).unwrap();
    assert_eq!(d.node_count(), nodes + 1);
    assert_eq!((d.shadow_root(a), d.shadow_host(root)), (Some(root), Some(a)));
    assert_eq!((d.kind(root), d.parent(root)), (Some(NodeKind::DocumentFragment), None));
    assert!(d.is_shadow_root(root) && d.template_host(root).is_none());
    let info = d.shadow_root_info(root).unwrap();
    assert_eq!((info.host, info.init, info.declarative), (a, CLOSED, false));
    assert_eq!(d.attach_shadow(a, CLOSED), Err(DomError::Hierarchy));
    for bad in ["b", "e", "f"] {
        assert_eq!(d.attach_shadow(el(&d, bad), OPEN), Err(DomError::WrongKind), "{bad}");
    }
    assert_eq!(d.attach_shadow(root, OPEN), Err(DomError::WrongKind));
    assert!(d.attach_shadow(el(&d, "c"), OPEN).is_ok());

    // Trees: neither contains the other, yet there are no cycles.
    let p = d.create_element("p");
    d.append_child(root, p).unwrap();
    assert_eq!(d.root_node(p), root);
    assert_eq!(d.composed_root_node(p), d.root());
    assert!(d.is_connected(p));
    assert_eq!(d.containing_shadow_root(p), Some(root));
    assert_eq!(d.containing_shadow_root(a), None);
    assert_eq!(d.append_child(p, a), Err(DomError::Hierarchy));
    assert!(d.descendants(d.root()).all(|n| n != p));
    // A shadow root goes with its host only.
    assert_eq!(d.remove(root), Err(DomError::Hierarchy));
    d.detach(a).unwrap();
    assert!(!d.is_connected(p));
    d.remove(a).unwrap();
    assert!(!d.is_alive(root) && !d.is_alive(p));
    assert_eq!(d.shadow_root(a), None);
}

#[test]
fn named_slots() {
    let mut d = page("<div id=h>t<b id=x slot=s></b><!--c--><i id=y></i><u id=z slot=none></u></div>");
    assert_eq!(flat(&d, el(&d, "h")), "h(t x c y z)");
    attach(&mut d, "h", CLOSED, "<p id=p><slot id=s1 name=s>f</slot><slot id=s2></slot><slot id=s3 name=s>g</slot></p>");
    let (h, x, y, z) = (el(&d, "h"), el(&d, "x"), el(&d, "y"), el(&d, "z"));
    let [s1, s2, s3] = ["s1", "s2", "s3"].map(|s| el(&d, s));
    // The same before and after the update.
    for _ in 0..2 {
        assert_eq!(flat(&d, h), "h(p(s1(x) s2(t y) s3(g)))");
        assert_eq!(names(&d, &d.assigned_nodes(s2)), "t y");
        assert_eq!((d.assigned_slot(x), d.assigned_slot(z)), (Some(s1), None));
        assert_eq!(d.open_assigned_slot(x), None);
        assert_eq!((d.flat_parent(x), d.flat_parent(z)), (Some(s1), None));
        assert_eq!(d.flat_parent(d.first_child(s1).unwrap()), None);
        assert_eq!(d.flat_parent(d.first_child(s3).unwrap()), Some(s3));
        assert_eq!(d.flat_parent_element(el(&d, "p")), Some(h));
        d.update_slots();
    }
    let all: Vec<NodeId> = d.flat_descendants(h).collect();
    assert_eq!(names(&d, &all), "p s1 x s2 t y s3 g");
    let back: Vec<NodeId> = d.flat_children(s2).rev().collect();
    assert_eq!(names(&d, &back), "y t");
    assert_eq!(changes(&mut d), "s1 s2");
    assert_eq!(changes(&mut d), "");

    // Attributes.
    d.set_attr(y, "slot", "s").unwrap();
    assert_eq!(changes(&mut d), "s2 s1");
    d.set_attr(y, "slot", "s").unwrap();
    assert_eq!(changes(&mut d), "");
    d.set_attr(s1, "name", "other").unwrap();
    assert_eq!(flat(&d, h), "h(p(s1(f) s2(t) s3(x y)))");
    assert_eq!(changes(&mut d), "s1 s3");
    d.remove_attr(y, "slot").unwrap();
    assert_eq!(changes(&mut d), "s3 s2");
    // No name and an empty name are the same.
    d.set_attr(y, "slot", "").unwrap();
    d.set_attr(s2, "name", "").unwrap();
    assert_eq!(changes(&mut d), "");

    // Order counts, and so does leaving and coming back.
    d.insert_before(h, y, d.first_child(h)).unwrap();
    assert_eq!(names(&d, &d.assigned_nodes(s2)), "y t");
    assert_eq!(changes(&mut d), "s2");
    d.detach(x).unwrap();
    d.append_child(h, x).unwrap();
    assert_eq!(changes(&mut d), "s3");
    // Nodes without a slot and comments change nothing.
    d.detach(z).unwrap();
    let c = d.create_comment("x");
    d.append_child(h, c).unwrap();
    assert_eq!(changes(&mut d), "");

    // Removing and moving slots.
    d.detach(s3).unwrap();
    assert_eq!((d.assigned_slot(x), d.assigned_nodes(s3).len()), (None, 0));
    assert_eq!(changes(&mut d), "s3");
    let first = d.create_element("slot");
    d.set_attr(first, "id", "new").unwrap();
    let p = el(&d, "p");
    d.insert_before(p, first, d.first_child(p)).unwrap();
    assert_eq!(flat(&d, h), "h(p(new(y t) s1(f) s2))");
    assert_eq!(changes(&mut d), "new s2");
    // A freed slot is not reported.
    d.remove(first).unwrap();
    assert_eq!(changes(&mut d), "s2");
}

#[test]
fn fallback_content() {
    let mut d = page("<div id=h></div>");
    attach(&mut d, "h", OPEN, "<slot id=s><b id=f></b></slot>");
    let s = el(&d, "s");
    changes(&mut d);
    let t = d.create_text("t");
    d.append_child(s, t).unwrap();
    assert_eq!(changes(&mut d), "s");
    let x = d.create_text("x");
    d.append_child(el(&d, "h"), x).unwrap();
    assert_eq!(changes(&mut d), "s");
    // Not shown now.
    d.detach(t).unwrap();
    assert_eq!(changes(&mut d), "");
    assert_eq!(flat(&d, el(&d, "h")), "h(s(x))");
    // A slot outside of shadow trees is an ordinary element.
    let mut d = page("<slot id=s>x</slot>");
    let s = el(&d, "s");
    assert_eq!(flat(&d, s), "s(x)");
    assert_eq!(changes(&mut d), "");
    assert!(d.flattened_assigned_nodes(s).is_empty());
}

#[test]
fn nested_slots() {
    let mut d = page("<div id=o>1<b id=x></b></div>");
    attach(&mut d, "o", OPEN, "<div id=i><slot id=so>f</slot><i id=y></i></div>");
    attach(&mut d, "i", CLOSED, "<p id=p><slot id=si></slot></p>");
    let (so, si) = (el(&d, "so"), el(&d, "si"));
    assert_eq!(flat(&d, el(&d, "o")), "o(i(p(si(so(1 x) y))))");
    assert_eq!(names(&d, &d.assigned_nodes(si)), "so y");
    assert_eq!(names(&d, &d.flattened_assigned_nodes(si)), "1 x y");
    // The slots that show a node, for `::slotted`.
    let x = el(&d, "x");
    let shown: Vec<NodeId> = std::iter::successors(d.assigned_slot(x), |&s| d.assigned_slot(s)).collect();
    assert_eq!(names(&d, &shown), "so si");
    d.detach(x).unwrap();
    d.detach(d.first_child(el(&d, "o")).unwrap()).unwrap();
    assert_eq!(names(&d, &d.flattened_assigned_nodes(si)), "f y");
    assert_eq!(names(&d, &d.flattened_assigned_nodes(so)), "f");
}

#[test]
fn manual_slots() {
    let mut d = page("<div id=h><b id=x slot=n></b><b id=y></b></div><b id=far></b>");
    attach(&mut d, "h", MANUAL, "<slot id=s1 name=n></slot><slot id=s2></slot>");
    let [h, x, y, far, s1, s2] = ["h", "x", "y", "far", "s1", "s2"].map(|s| el(&d, s));
    assert_eq!(flat(&d, h), "h(s1 s2)");
    d.assign_slot_nodes(s1, &[y, far, x, y]).unwrap();
    for _ in 0..2 {
        assert_eq!(names(&d, &d.assigned_nodes(s1)), "y x");
        assert_eq!((d.assigned_slot(y), d.assigned_slot(far)), (Some(s1), None));
        d.update_slots();
    }
    assert_eq!(changes(&mut d), "s1");
    d.assign_slot_nodes(s2, &[x]).unwrap();
    assert_eq!(flat(&d, h), "h(s1(y) s2(x))");
    assert_eq!(changes(&mut d), "s1 s2");
    // It counts from when the node is a child of the host.
    d.append_child(h, far).unwrap();
    assert_eq!(names(&d, &d.assigned_nodes(s1)), "y far");
    d.detach(y).unwrap();
    assert_eq!(names(&d, &d.assigned_nodes(s1)), "far");
    d.remove(far).unwrap();
    assert_eq!(changes(&mut d), "s1");
    // The id is used again, but this is another node.
    let new = d.create_element("b");
    assert_eq!(new, far);
    d.append_child(h, new).unwrap();
    assert_eq!((d.assigned_slot(new), d.assigned_nodes(s1).len()), (None, 0));
    d.assign_slot_nodes(s2, &[]).unwrap();
    assert_eq!(d.assigned_slot(x), None);
    assert_eq!(changes(&mut d), "s2");
    assert_eq!(d.assign_slot_nodes(h, &[]), Err(DomError::WrongKind));
    assert_eq!(d.assign_slot_nodes(s1, &[d.root()]), Err(DomError::WrongKind));
    assert_eq!(d.assign_slot_nodes(s1, &[y, NodeId::from_index(9999).unwrap()]), Err(DomError::StaleNode));
}

#[test]
fn declarative_shadow_roots() {
    let html = "<div id=h><template shadowrootmode=open shadowrootdelegatesfocus shadowrootclonable \
                shadowrootserializable><b id=in><slot></slot></b><script></script></template>light<i></i></div>";
    let mut d = page(html);
    let h = el(&d, "h");
    let root = d.shadow_root(h).unwrap();
    let info = d.shadow_root_info(root).unwrap();
    assert!(info.declarative && info.init.delegates_focus && info.init.clonable && info.init.serializable);
    assert_eq!(flat(&d, h), "h(in(slot(light i)) script)");
    assert_eq!(serialize(&d, h), "<div id=\"h\">light<i></i></div>");
    assert_eq!(serialize(&d, root), "<b id=\"in\"><slot></slot></b><script></script>");
    // Nothing is left of the template itself: document, html, head, body,
    // div, text, i, the root and what is in it.
    assert_eq!(d.node_count(), 7 + 1 + 3);
    // `attachShadow` takes it over once, empty, if the mode is the same.
    assert_eq!(d.attach_shadow(h, CLOSED), Err(DomError::Hierarchy));
    assert_eq!(d.attach_shadow(h, OPEN), Ok(root));
    assert_eq!(d.first_child(root), None);
    assert!(!d.shadow_root_info(root).unwrap().declarative);
    assert_eq!(d.attach_shadow(h, OPEN), Err(DomError::Hierarchy));

    // Not unless asked for.
    let d = lean_dom::parse_html(html.as_bytes(), None);
    assert!(!d.has_shadow_roots() && d.shadow_root(el(&d, "h")).is_none());

    // The second one, one with another mode, and one in an element that
    // cannot be a host stay templates.
    let d = page(
        "<p id=a><template shadowrootmode=closed>1</template><template shadowrootmode=open>2</template></p>\
         <p id=b><template shadowrootmode=x>3</template></p><ul id=c><template shadowrootmode=open>4</template></ul>",
    );
    let inner = |id| serialize(&d, el(&d, id));
    assert_eq!(inner("a"), "<p id=\"a\"><template shadowrootmode=\"open\">2</template></p>");
    assert_eq!(d.text_content(d.shadow_root(el(&d, "a")).unwrap()), "1");
    assert_eq!(inner("b"), "<p id=\"b\"><template shadowrootmode=\"x\">3</template></p>");
    assert_eq!(inner("c"), "<ul id=\"c\"><template shadowrootmode=\"open\">4</template></ul>");

    // Fragments: `setHTMLUnsafe`, but not `innerHTML`.
    let mut d = Document::new();
    let div = d.create_element("div");
    let html = "<p><template shadowrootmode=open><p><template shadowrootmode=closed>x</template></template></p>";
    let limits = ParseLimits::default();
    let f = d.parse_fragment_with_shadow_roots(div, html, &limits);
    let root = d.shadow_root(f.nodes[0]).unwrap();
    let nested = d.shadow_root(d.first_child(root).unwrap()).unwrap();
    assert_eq!(d.text_content(nested), "x");
    let f = d.parse_fragment(div, html);
    assert!(d.shadow_root(f[0]).is_none());
}

#[test]
fn unfinished_and_streamed_shadow_roots() {
    let html = "<div id=h><template shadowrootmode=open><p id=p>a<slot></slot><table>x<tr><td>y</table></template>z</div>";
    let whole = page(html);
    let expected = whole.get_html(whole.root(), &HtmlOptions {
        shadow_roots: &[whole.shadow_root(el(&whole, "h")).unwrap()],
        ..ALL
    });
    assert!(expected.contains("<template shadowrootmode=\"open\"><p id=\"p\">a<slot></slot>x<table>"), "{expected}");
    let mut p = HtmlParser::new(&ParseOptions::default(), &ParseLimits::default());
    p.allow_shadow_roots(true);
    for b in html.bytes() {
        p.feed(&[b]);
    }
    let d = p.finish();
    let root = d.shadow_root(el(&d, "h")).unwrap();
    assert_eq!(d.get_html(d.root(), &HtmlOptions { shadow_roots: &[root], ..ALL }), expected);
    // Cut off inside.
    for end in 0..html.len() {
        let d = page(&html[..end]);
        assert!(d.document_element().is_some());
    }
}

#[test]
fn get_html() {
    let html = "<div id=\"h\"><template shadowrootmode=\"closed\" shadowrootdelegatesfocus=\"\" \
                shadowrootserializable=\"\" shadowrootclonable=\"\"><slot></slot>&lt;<div>\
                <template shadowrootmode=\"open\"></template>w</div></template><b>1</b></div>\
                <template><i></i></template>";
    let mut d = page(html);
    let body = d.last_child(d.document_element().unwrap()).unwrap();
    let h = el(&d, "h");
    let root = d.shadow_root(h).unwrap();
    // The inner one is not serializable.
    let only_outer = html.replace("<template shadowrootmode=\"open\"></template>", "");
    assert_eq!(d.get_html(body, &ALL), only_outer);
    let inner = d.children(root).find_map(|c| d.shadow_root(c)).unwrap();
    let both = HtmlOptions { serializable_shadow_roots: false, shadow_roots: &[root, inner] };
    assert_eq!(d.get_html(body, &both), html);
    assert_eq!(d.get_html(body, &HtmlOptions::default()), "<div id=\"h\"><b>1</b></div><template><i></i></template>");
    // The node itself is a host or a shadow root.
    assert!(d.get_html(h, &ALL).starts_with("<template shadowrootmode=\"closed\""));
    assert_eq!(d.get_html(root, &ALL), "<slot></slot>&lt;<div>w</div>");
    let img = d.create_element("img");
    assert_eq!(d.get_html(img, &ALL), "");
    // Parsed again it is the same.
    let again = page(&d.get_html(d.root(), &both));
    let roots: Vec<NodeId> = (1..again.node_capacity())
        .filter_map(NodeId::from_index)
        .filter(|&n| again.is_shadow_root(n))
        .collect();
    let options = HtmlOptions { serializable_shadow_roots: false, shadow_roots: &roots };
    let body = again.last_child(again.document_element().unwrap()).unwrap();
    assert_eq!(again.get_html(body, &options), html);
}

#[test]
fn cloning() {
    let mut d = page(
        "<div id=h><template shadowrootmode=open shadowrootclonable shadowrootserializable><p id=p>\
         <template shadowrootmode=open>no</template></p><slot id=s></slot></template><b id=x></b></div>",
    );
    let h = el(&d, "h");
    d.set_mutation_tracking(true);
    let shallow = d.clone_node(h, false);
    let deep = d.clone_node(h, true);
    assert_eq!(flat(&d, shallow), "h(p s)");
    assert_eq!(flat(&d, deep), "h(p s(x))");
    let root = d.shadow_root(deep).unwrap();
    assert!(d.shadow_root_info(root).unwrap().declarative);
    // One that is not clonable is not cloned.
    assert!(d.shadow_root(d.first_child(root).unwrap()).is_none());
    // Copies of a shadow root are not possible, only a fragment of its nodes.
    let copy = d.clone_node(root, true);
    assert!(!d.is_shadow_root(copy) && d.children(copy).count() == 2);

    // Another document.
    let mut other = Document::new();
    other.create_element("filler");
    let copy = other.import_node(&d, h, true);
    assert_eq!(flat(&other, copy), "h(p s(x))");
    assert_eq!(serialize(&other, copy), serialize(&d, h));
    assert_eq!(flat(&d, h), "h(p(no) s(x))");
}

#[test]
fn adopting() {
    let mut d = page("<div id=h class='a b' xlink:x=y><b id=x></b><template id=t><i id=i></i></template></div>");
    attach(&mut d, "h", MANUAL, "<p id=p></p><slot id=s></slot>");
    attach(&mut d, "p", CLOSED, "deep");
    let (h, s, x) = (el(&d, "h"), el(&d, "s"), el(&d, "x"));
    d.assign_slot_nodes(s, &[x]).unwrap();
    let html = serialize(&d, h);
    let before = d.node_count();
    let mut other = Document::new();
    let own = other.node_count();
    let root = d.shadow_root(h).unwrap();
    assert_eq!(other.adopt_node(&mut d, root), Err(DomError::Hierarchy));
    let pairs = other.adopt_node(&mut d, h).unwrap();
    let new = pairs[0].1;
    assert_eq!(pairs.len(), before - d.node_count());
    assert_eq!(pairs.len(), other.node_count() - own);
    assert!(pairs.iter().all(|&(old, new)| !d.is_alive(old) && other.is_alive(new)));
    assert_eq!(flat(&other, new), "h(p(deep) s(x))");
    assert_eq!(serialize(&other, new), html);
    assert_eq!(other.shadow_root_info(other.shadow_root(new).unwrap()).unwrap().init, MANUAL);
    assert_eq!(pairs.iter().find(|p| p.0 == x).unwrap().1, el(&other, "x"));
}

#[test]
fn mutation_log() {
    let mut d = page("<div id=h><b id=x></b></div>");
    let h = el(&d, "h");
    d.set_mutation_tracking(true);
    let root = d.attach_shadow(h, OPEN).unwrap();
    let log = d.take_mutations();
    assert_eq!(log.len(), 1);
    assert_eq!((log[0].kind, log[0].target, log[0].node), (MutationKind::ShadowAttached, h, Some(root)));
    let slot = d.create_element("slot");
    d.append_child(root, slot).unwrap();
    let kinds = |d: &mut Document| d.take_mutations().iter().map(|m| (m.kind, m.target)).collect::<Vec<_>>();
    assert_eq!(kinds(&mut d), [(MutationKind::ChildInserted, root), (MutationKind::SlotChanged, slot)]);
    d.detach(el(&d, "x")).unwrap();
    let log = kinds(&mut d);
    assert!(log.contains(&(MutationKind::SlotChanged, slot)) && log.contains(&(MutationKind::ChildRemoved, h)));
}

#[test]
fn parts() {
    let mut d = page("<x-a id=a exportparts='t'></x-a>");
    attach(&mut d, "a", OPEN, "<x-b id=b exportparts=' t : t , u:v,u:w, bad name, :x,y: '></x-b>");
    attach(&mut d, "b", OPEN, "<p id=p part='t  u'></p>");
    let [a, b, p] = ["a", "b", "p"].map(|s| el(&d, s));
    assert_eq!(d.part_names(p).collect::<Vec<_>>(), ["t", "u"]);
    assert_eq!(d.exported_parts(b).collect::<Vec<_>>(), [("t", "t"), ("u", "v"), ("u", "w")]);
    assert_eq!(d.part_names_at(p, b), ["t", "u"]);
    assert_eq!(d.part_names_at(p, a), ["t", "v", "w"]);
    assert!(d.part_names_at(p, d.document_element().unwrap()).is_empty());
    assert!(d.part_names_at(b, a).is_empty());
}

/// `target` of the entries as `node[target]`.
fn path(d: &Document, target: &str, composed: bool, related: Option<&str>) -> String {
    let p = d.event_path(el(d, target), composed, related.map(|r| el(d, r)));
    let step = |e: &lean_dom::EventPathEntry| {
        let mut s = name(d, e.node);
        if let Some(t) = e.target {
            s += &format!("[{}]", name(d, t));
        }
        if let Some(r) = e.related_target {
            s += &format!("/{}", name(d, r));
        }
        s
    };
    p.entries.iter().map(step).collect::<Vec<_>>().join(" ")
}

#[test]
fn event_paths() {
    let mut d = page("<div id=h><b id=x></b><b id=y></b></div>");
    assert_eq!(path(&d, "x", false, None), "x[x] h body html document");
    attach(&mut d, "h", CLOSED, "<p id=p><slot id=s></slot></p><i id=i></i>");
    // Through the slot. The target stays the target, inside and outside.
    assert_eq!(path(&d, "x", false, None), "x[x] s p #h h body html document");
    // Out of the shadow tree, if composed.
    assert_eq!(path(&d, "i", false, None), "i[i] #h");
    assert_eq!(path(&d, "i", true, None), "i[i] #h h[h] body html document");
    // Moves within the shadow tree are not seen outside.
    assert_eq!(path(&d, "i", true, Some("p")), "i[i]/p #h/p");
    assert_eq!(path(&d, "i", true, Some("x")), "i[i]/x #h/x h[h]/x body/x html/x document/x");
    assert_eq!(path(&d, "x", true, Some("i")), "x[x]/h s/i p/i #h/i h/h body/h html/h document/h");
    // From the host into its own shadow tree: nothing happens outside.
    assert_eq!(path(&d, "h", true, Some("i")), "");
    assert_eq!(path(&d, "i", true, Some("i")), "i[i]/i #h/i");

    let ids = |s: &[&str]| s.iter().map(|s| el(&d, s)).collect::<Vec<_>>();
    let root = d.shadow_root(el(&d, "h")).unwrap();
    let html = d.document_element().unwrap();
    let body = d.last_child(html).unwrap();
    let outer = [el(&d, "h"), body, html, d.root()];
    let p = d.event_path(el(&d, "x"), true, None);
    // Outside, the closed tree is hidden.
    assert_eq!(p.composed_path(0), [&ids(&["x"])[..], &outer].concat());
    assert_eq!(p.composed_path(4), [&ids(&["x"])[..], &outer].concat());
    // Inside, all is seen.
    assert_eq!(p.composed_path(2), [&ids(&["x", "s", "p"])[..], &[root], &outer].concat());
    assert!(!p.clear_targets && p.composed_path(99).is_empty());
    let p = d.event_path(el(&d, "i"), true, None);
    assert_eq!(p.composed_path(2), outer);
    assert_eq!(p.composed_path(0), [&ids(&["i"])[..], &[root], &outer].concat());
    assert!(!p.clear_targets);
    assert!(d.event_path(el(&d, "i"), false, None).clear_targets);
    assert_eq!(d.retarget(el(&d, "i"), el(&d, "x")), el(&d, "h"));
    assert_eq!(d.retarget(el(&d, "i"), el(&d, "s")), el(&d, "i"));
}

// ----- comparison with the text of the standard, on random trees -----

struct Random(u64);

impl Random {
    fn below(&mut self, n: usize) -> usize {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        ((self.0 >> 20) % n as u64) as usize
    }
}

/// The algorithms of the DOM standard, word for word and without any lists
/// but the ones of `assign`.
struct Standard<'a> {
    d: &'a Document,
    manual: &'a [(NodeId, Vec<NodeId>)],
}

impl Standard<'_> {
    fn root(&self, n: NodeId) -> NodeId {
        self.d.parent(n).map_or(n, |p| self.root(p))
    }

    fn slottable(&self, n: NodeId) -> bool {
        matches!(self.d.kind(n), Some(NodeKind::Element | NodeKind::Text))
    }

    fn find_slot(&self, n: NodeId) -> Option<NodeId> {
        let d = self.d;
        let shadow = d.shadow_root(d.parent(n)?)?;
        if !self.slottable(n) {
            return None;
        }
        let mut slots = d.descendants(shadow).filter(|&s| d.tag(s) == Some(atoms::SLOT));
        if d.shadow_root_info(shadow)?.init.slot_assignment == SlotAssignment::Manual {
            let assigned = |s: &NodeId| self.manual.iter().any(|(m, nodes)| m == s && nodes.contains(&n));
            return slots.find(assigned);
        }
        let name = d.attr(n, atoms::SLOT).unwrap_or("");
        slots.find(|&s| d.attr(s, atoms::NAME).unwrap_or("") == name)
    }

    fn slottables(&self, slot: NodeId) -> Vec<NodeId> {
        let root = self.root(slot);
        let Some(host) = self.d.shadow_host(root) else {
            return Vec::new();
        };
        if self.d.shadow_root_info(root).unwrap().init.slot_assignment == SlotAssignment::Manual {
            let list = self.manual.iter().find(|m| m.0 == slot).map_or(&[][..], |m| &m.1);
            return list.iter().copied().filter(|&n| self.d.parent(n) == Some(host)).collect();
        }
        self.d.children(host).filter(|&c| self.find_slot(c) == Some(slot)).collect()
    }

    fn flattened(&self, slot: NodeId) -> Vec<NodeId> {
        if !self.d.is_shadow_root(self.root(slot)) {
            return Vec::new();
        }
        let mut nodes = self.slottables(slot);
        if nodes.is_empty() {
            nodes = self.d.children(slot).filter(|&c| self.slottable(c)).collect();
        }
        let slotted = |n: NodeId| self.d.is_slot(n) && self.d.is_shadow_root(self.root(n));
        nodes.into_iter().flat_map(|n| if slotted(n) { self.flattened(n) } else { vec![n] }).collect()
    }

    /// *Shadow-including inclusive ancestor*.
    fn includes(&self, a: NodeId, b: NodeId) -> bool {
        a == b || self.d.parent(b).or(self.d.shadow_host(b)).is_some_and(|p| self.includes(a, p))
    }

    fn retarget(&self, a: NodeId, b: NodeId) -> NodeId {
        let root = self.root(a);
        match self.d.shadow_host(root) {
            Some(host) if !self.includes(root, b) => self.retarget(host, b),
            _ => a,
        }
    }

    fn path(&self, target: NodeId, composed: bool, related: Option<NodeId>) -> Vec<lean_dom::EventPathEntry> {
        let d = self.d;
        let closed = |n: NodeId| d.shadow_root_info(n).is_some_and(|i| i.init.mode == ShadowRootMode::Closed);
        let start = self.root(target);
        let parent_of = |n: NodeId| {
            if d.is_shadow_root(n) {
                return if !composed && n == start { None } else { d.shadow_host(n) };
            }
            self.find_slot(n).or(d.parent(n))
        };
        let mut path = Vec::new();
        let mut target = target;
        let mut rel = related.map(|r| self.retarget(r, target));
        if rel == Some(target) && related != Some(target) {
            return path;
        }
        let entry = |node, target, related_target, slot_in_closed_tree| lean_dom::EventPathEntry {
            node,
            target,
            related_target,
            root_of_closed_tree: closed(node),
            slot_in_closed_tree,
        };
        path.push(entry(target, Some(target), rel, false));
        let mut slottable = self.find_slot(target).map(|_| target);
        let mut parent = parent_of(target);
        while let Some(p) = parent {
            let mut in_closed = false;
            if slottable.take().is_some() {
                in_closed = closed(self.root(p));
            }
            if self.find_slot(p).is_some() {
                slottable = Some(p);
            }
            rel = related.map(|r| self.retarget(r, p));
            if self.includes(self.root(target), p) {
                path.push(entry(p, None, rel, in_closed));
            } else if rel == Some(p) {
                break;
            } else {
                target = p;
                path.push(entry(p, Some(p), rel, in_closed));
            }
            parent = parent_of(p);
        }
        path
    }
}

#[test]
fn random_trees_behave_as_the_standard_says() {
    const NAMES: [&str; 4] = ["", "a", "b", "c"];
    let rounds = if cfg!(debug_assertions) { 150 } else { 20_000 };
    for seed in 1..=rounds {
        let mut r = Random(0x9E37_79B9_7F4A_7C15 ^ (seed << 32));
        let mut d = Document::new();
        let body = d.create_element("body");
        d.append_child(d.root(), body).unwrap();
        let mut nodes = vec![body];
        let mut manual: Vec<(NodeId, Vec<NodeId>)> = Vec::new();
        // What `slotchange` has told, and what was signaled right away.
        let mut told: Vec<(NodeId, Vec<NodeId>)> = Vec::new();
        for _ in 0..80 {
            let n = nodes[r.below(nodes.len())];
            match r.below(14) {
                0..=3 => {
                    let new = match r.below(8) {
                        0 => d.create_text("t"),
                        1 => d.create_comment("c"),
                        2..=4 => d.create_element("slot"),
                        _ => d.create_element("div"),
                    };
                    let _ = d.append_child(n, new);
                    nodes.push(new);
                }
                4 | 5 if n != body => {
                    let to = nodes[r.below(nodes.len())];
                    let before = d.first_child(to).filter(|_| r.below(2) == 0);
                    let _ = d.insert_before(to, n, before);
                }
                6 if n != body => d.detach(n).unwrap(),
                7 if n != body && r.below(3) == 0 && !d.is_shadow_root(n) => {
                    d.remove(n).unwrap();
                    nodes.retain(|&n| d.is_alive(n));
                    manual.retain(|m| d.is_alive(m.0));
                    manual.iter_mut().for_each(|m| m.1.retain(|&n| d.is_alive(n)));
                    told.retain(|m| d.is_alive(m.0));
                }
                8 | 9 => {
                    let mode = if r.below(2) == 0 { ShadowRootMode::Closed } else { ShadowRootMode::Open };
                    let kind = if r.below(4) == 0 { SlotAssignment::Manual } else { SlotAssignment::Named };
                    nodes.extend(d.attach_shadow(n, ShadowRootInit { mode, slot_assignment: kind, ..OPEN }));
                }
                10 if d.is_element(n) => d.set_attr(n, "slot", NAMES[r.below(4)]).unwrap(),
                11 if d.is_slot(n) => d.set_attr(n, "name", NAMES[r.below(4)]).unwrap(),
                12 if d.is_element(n) => {
                    d.remove_attr(n, if r.below(2) == 0 { "slot" } else { "name" }).unwrap();
                }
                13 if d.is_slot(n) => {
                    let mut list: Vec<NodeId> = (0..r.below(4)).map(|_| nodes[r.below(nodes.len())]).collect();
                    if d.assign_slot_nodes(n, &list).is_ok() {
                        let mut seen = HashSet::new();
                        list.retain(|&x| seen.insert(x));
                        manual.retain(|m| m.0 != n);
                        manual.iter_mut().for_each(|m| m.1.retain(|x| !list.contains(x)));
                        manual.push((n, list));
                    }
                }
                _ => {}
            }
            // Once as it is, sometimes once more when it is up to date.
            for updated in [false, true] {
                if updated {
                    if r.below(3) > 0 {
                        break;
                    }
                    let signals = d.take_slot_changes();
                    let set: HashSet<NodeId> = signals.iter().copied().collect();
                    assert_eq!(set.len(), signals.len());
                    let standard = Standard { d: &d, manual: &manual };
                    for &s in nodes.iter().filter(|&&n| d.is_slot(n)) {
                        let now = standard.slottables(s);
                        let old = told.iter().position(|t| t.0 == s);
                        let old = old.map(|i| told.swap_remove(i).1).unwrap_or_default();
                        // Those that lost a node because it was freed are
                        // signaled as well; `old` still has it.
                        assert!(old == now || set.contains(&s), "seed {seed}: no signal for {s:?}: {old:?} {now:?}, {:?}", d.containing_shadow_root(s).map(|r| d.shadow_root_info(r)));
                        told.push((s, now));
                    }
                }
                let standard = Standard { d: &d, manual: &manual };
                for &n in &nodes {
                    assert_eq!(d.assigned_slot(n), standard.find_slot(n), "seed {seed} {n:?} {updated}");
                    if d.is_slot(n) {
                        assert_eq!(*d.assigned_nodes(n), standard.slottables(n)[..], "seed {seed}");
                        assert_eq!(d.flattened_assigned_nodes(n), standard.flattened(n), "seed {seed}");
                    }
                    // The flat tree is a tree.
                    for c in d.flat_children(n).filter(|&c| d.kind(c) != Some(NodeKind::Comment)) {
                        let expected = d.shadow_host(n).unwrap_or(n);
                        // The children of a shadow root are those of the host.
                        assert_eq!(d.flat_parent(c), Some(expected), "seed {seed}");
                    }
                    if let Some(p) = d.flat_parent(n) {
                        assert!(d.is_shadow_root(n) || d.flat_children(p).any(|c| c == n), "seed {seed}");
                    }
                }
                let (a, b) = (nodes[r.below(nodes.len())], nodes[r.below(nodes.len())]);
                assert_eq!(d.retarget(a, b), standard.retarget(a, b), "seed {seed}");
                for related in [None, Some(b)] {
                    let composed = r.below(3) > 0;
                    let path = d.event_path(a, composed, related);
                    assert_eq!(path.entries, standard.path(a, composed, related), "seed {seed}");
                }
            }
        }
        // Nothing is left behind.
        while let Some(&n) = nodes.iter().find(|&&n| d.is_alive(n) && !d.is_shadow_root(n)) {
            d.remove(n).unwrap();
        }
        assert_eq!(d.node_count(), 1);
        assert!(d.take_slot_changes().is_empty());
    }
}

#[test]
fn large_shadow_trees_take_linear_time() {
    let n = if cfg!(debug_assertions) { 3_000 } else { 100_000 };
    let start = std::time::Instant::now();
    // Many children, many slots, many hosts, and deep nesting of all.
    let mut d = page(&format!(
        "<div id=h><template shadowrootmode=open>{}</template>{}</div>{}",
        (0..n).map(|i| format!("<slot name=s{i}></slot>")).collect::<String>(),
        (0..n).map(|i| format!("<b slot=s{i}></b>")).collect::<String>(),
        "<p><template shadowrootmode=open><slot></slot></template>x</p>".repeat(n),
    ));
    d.update_slots();
    assert_eq!(d.take_slot_changes().len(), 2 * n);
    let h = el(&d, "h");
    assert_eq!(d.flat_descendants(h).count(), 2 * n);
    let mut host = h;
    for _ in 0..n {
        let next = d.create_element("div");
        let slot = d.create_element("slot");
        d.append_child(host, next).unwrap();
        let root = d.shadow_root(host).unwrap_or_else(|| d.attach_shadow(host, OPEN).unwrap());
        d.append_child(root, slot).unwrap();
        host = next;
    }
    d.update_slots();
    let last = d.flat_descendants(h).last().unwrap();
    assert_eq!(d.event_path(host, true, Some(last)).entries.len(), 3 * n + 4);
    let deep = d.create_element("i");
    d.append_child(host, deep).unwrap();
    assert_eq!(d.flattened_assigned_nodes(d.assigned_slot(host).unwrap()), [host]);
    let moved = d.limit_depth(d.root(), 100);
    assert!(moved > 0 && d.ancestors(deep).count() <= 101, "{moved} {}", d.ancestors(deep).count());
    d.remove(h).unwrap();
    let limit = if cfg!(debug_assertions) { 20 } else { 2 };
    assert!(start.elapsed().as_secs() < limit, "{:?}", start.elapsed());
}

#[test]
fn slots_of_many_shadow_trees_are_signaled_in_the_order_of_the_changes() {
    let host = |i: usize| {
        format!("<div id=h{i}><template shadowrootmode=open><slot id=s{i}></slot></template></div>")
    };
    let mut d = page(&(1..=5).map(host).collect::<String>());
    d.take_slot_changes();
    for order in [[1, 2, 3, 4, 5], [4, 1, 5, 3, 2]] {
        for i in order {
            let (host, new) = (el(&d, &format!("h{i}")), d.create_element("b"));
            d.append_child(host, new).unwrap();
        }
        assert_eq!(d.take_slot_changes(), order.map(|i| el(&d, &format!("s{i}"))));
    }
}
