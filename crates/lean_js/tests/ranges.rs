//! Ranges, the selection, node iterators and tree walkers, and what else of a
//! tree only script sees.

mod common;
use common::{check, page};
use lean_dom::{Boundary, Document, RangeId};
use lean_js::JsRuntime;

const PAGE: &str = "<!DOCTYPE html><body><p>Hello <b>big</b> world</p><p>two</p></body>";

fn run(source: &str) -> String {
    let (mut js, _) = page(PAGE);
    js.eval(source, "test").expect("no exception").to_string()
}

/// The name of the exception that `source` throws.
fn error(source: &str) -> String {
    run(&format!(
        "(() => {{ const range = document.createRange(), p = document.querySelector('p'), text = p.firstChild; \
         try {{ {source}; return 'none'; }} catch (e) {{ return e.name; }} }})()"
    ))
}

fn path(doc: &Document, point: Boundary) -> String {
    let mut out = format!(":{}", point.offset);
    let mut node = point.node;
    while let Some(parent) = doc.parent(node) {
        out = format!("/{}{out}", doc.node_index(node));
        node = parent;
    }
    out
}

/// The same in script, and random changes of the tree.
const RANDOM: &str = r#"
  let seed = 11;
  const random = (n) => (seed = (seed * 1103515245 + 12345) % 2147483648) % n;
  const all = () => { const out = []; const go = (n) => { out.push(n); n.childNodes.forEach(go); }; go(document.body); return out; };
  const pick = (list) => list[random(list.length)];
  const length = (n) => n.data?.length ?? n.childNodes.length;
  const path = (n, offset) => { let out = `:${offset}`; for (; n.parentNode; n = n.parentNode) out = `/${[...n.parentNode.childNodes].indexOf(n)}${out}`; return out; };
  const make = () => {
    const kind = random(5);
    if (kind === 0) return document.createComment('a comment');
    if (kind < 3) return document.createTextNode('some text');
    const e = document.createElement('i');
    for (let i = random(4); i > 0; i--) e.append(make());
    return e;
  };
  const ranges = Array.from({ length: 12 }, () => new Range());
  const place = () => ranges.forEach((r) => {
    const [a, b] = [pick(all()), pick(all())];
    r.setStart(a, random(length(a) + 1)); r.setEnd(b, random(length(b) + 1));
  });
  let last;
  const change = () => {
    const nodes = all(), n = pick(nodes);
    const parents = nodes.filter((e) => e.nodeType === 1);
    const outside = (e) => parents.filter((p) => !e.contains(p));
    last = random(9);
    switch (last) {
      case 0: pick(parents).append(make(), make()); break;
      case 1: { const p = pick(parents); p.insertBefore(make(), pick([...p.childNodes, null])); break; }
      case 2: if (n !== document.body && nodes.length > 30) n.remove(); break;
      case 3: if (n !== document.body) { const p = pick(outside(n)); p.insertBefore(n, pick([...p.childNodes, null])); } break;
      case 4: n.replaceData?.(random(5), random(9), 'xyz'.slice(random(3))); break;
      case 5: if (n.data !== undefined) n.data = 'all new text'; break;
      case 6: if (n !== document.body) { const p = pick(outside(n)); p.moveBefore(n, pick([...p.childNodes, null])); } break;
      case 7: if (n !== document.body && nodes.length > 60) n.replaceWith(make(), make()); break;
      case 8: { const f = document.createDocumentFragment(); f.append(make(), make(), make()); const p = pick(parents); p.insertBefore(f, pick([...p.childNodes, null])); }
    }
  };
  const report = () => ranges.map((r) => `${path(r.startContainer, r.startOffset)} ${path(r.endContainer, r.endOffset)}`).join('\n');
  undefined
"#;

fn point(doc: &Document, path: &str) -> Boundary {
    let (nodes, offset) = path.split_once(':').expect("a path");
    let mut node = doc.root();
    for index in nodes.split('/').skip(1) {
        let index = index.parse().expect("an index");
        node = doc.children(node).nth(index).expect("a child");
    }
    Boundary::new(node, offset.parse().expect("an offset"))
}

/// Our ranges move with the tree as those of `lean_dom` do.
#[test]
fn ranges_follow_random_changes() {
    let (mut js, _) = page(PAGE);
    js.eval(RANDOM, "test").expect("no exception");
    let mut theirs: Vec<RangeId> = Vec::new();
    js.with_document_mut(|doc| theirs.extend((0..12).map(|_| doc.create_range())));
    for step in 0..1500 {
        if step % 15 == 0 {
            let ours = js.eval("place(); report()", "test").expect("placed").to_string();
            js.with_document_mut(|doc| {
                for (line, &range) in ours.lines().zip(&theirs) {
                    let (start, end) = line.split_once(' ').expect("two points");
                    let (start, end) = (point(doc, start), point(doc, end));
                    doc.set_range_start(range, start).expect("a point");
                    doc.set_range_end(range, end).expect("a point");
                }
            });
        }
        let ours = js.eval("change(); report()", "test").expect("changed").to_string();
        let right = js.with_document(|doc| {
            let range = |&r: &RangeId| {
                let at = doc.range(r).expect("a range");
                format!("{} {}", path(doc, at.start), path(doc, at.end))
            };
            theirs.iter().map(range).collect::<Vec<_>>().join("\n")
        });
        let last = js.eval("last", "test").expect("a number");
        assert_eq!(ours, right, "step {step}, change {last}");
    }
}

#[test]
fn contents_of_ranges() {
    let set = "const r = new Range(), p = document.querySelector('p'), html = (f) => { const d = document.createElement('div'); d.append(f); return d.innerHTML; };\
               r.setStart(p.firstChild, 2); r.setEnd(document.body.lastChild.firstChild, 1);";
    assert_eq!(
        run(&format!("{set} html(r.cloneContents()) + '|' + document.body.innerHTML")),
        "<p>llo <b>big</b> world</p><p>t</p>|<p>Hello <b>big</b> world</p><p>two</p>"
    );
    assert_eq!(
        run(&format!("{set} html(r.extractContents()) + '|' + document.body.innerHTML + '|' + [r.startContainer.nodeName, r.startOffset, r.collapsed]")),
        "<p>llo <b>big</b> world</p><p>t</p>|<p>He</p><p>wo</p>|BODY,1,true"
    );
    assert_eq!(
        run(&format!("{set} r.deleteContents(); document.body.innerHTML")),
        "<p>He</p><p>wo</p>"
    );
    assert_eq!(
        run("const r = new Range(), t = document.querySelector('p').firstChild; r.setStart(t, 1); r.setEnd(t, 3); r.surroundContents(document.createElement('i')); document.body.innerHTML + r"),
        "<p>H<i>el</i>lo <b>big</b> world</p><p>two</p>el"
    );
    assert_eq!(
        run("const r = new Range(), t = document.querySelector('p').firstChild; r.setStart(t, 5); r.insertNode(document.createElement('br')); document.body.innerHTML + r.endOffset + r.endContainer.nodeName"),
        "<p>Hello<br> <b>big</b> world</p><p>two</p>2P"
    );
    // One side only.
    assert_eq!(
        run("const r = new Range(), p = document.querySelector('p'); r.setStart(p, 0); r.setEnd(p.children[0].firstChild, 1); r.deleteContents(); document.body.innerHTML"),
        "<p><b>ig</b> world</p><p>two</p>"
    );
    // Depth costs no stack.
    assert_eq!(
        run("let d = document.body; for (let i = 0; i < 20000; i++) d = d.appendChild(document.createElement('i')); d.append('abc'); const r = new Range(); r.setStart(document.body, 0); r.setEnd(d.firstChild, 1); const f = r.extractContents(); f.textContent.length + d.textContent"),
        "19bc"
    );
}

#[test]
fn errors_of_ranges() {
    for (source, name) in [
        ("range.setStart(text, 99)", "IndexSizeError"),
        ("range.setStart(document.doctype, 0)", "InvalidNodeTypeError"),
        ("range.selectNode(document)", "InvalidNodeTypeError"),
        ("range.setStart({}, 0)", "TypeError"),
        ("range.setStart(p, 0); range.setEnd(p.children[0].firstChild, 1); range.surroundContents(document.createElement('i'))", "InvalidStateError"),
        ("range.selectNodeContents(p); range.insertNode(document.body)", "HierarchyRequestError"),
        ("range.selectNodeContents(p); range.surroundContents(document.createDocumentFragment())", "InvalidNodeTypeError"),
        ("range.selectNodeContents(document); range.extractContents()", "HierarchyRequestError"),
        ("const other = new Range(); other.selectNodeContents(document.createElement('p')); range.compareBoundaryPoints(0, other)", "WrongDocumentError"),
        ("range.compareBoundaryPoints(4, range)", "NotSupportedError"),
        ("range.comparePoint(document.createElement('p'), 0)", "WrongDocumentError"),
        ("getSelection().getRangeAt(0)", "IndexSizeError"),
        ("getSelection().extend(p)", "InvalidStateError"),
        ("getSelection().removeRange(range)", "NotFoundError"),
        ("text.splitText(99)", "IndexSizeError"),
        ("text.replaceData(99, 1, '')", "IndexSizeError"),
        ("p.moveBefore(document.body, null)", "HierarchyRequestError"),
        ("p.moveBefore(document.createElement('i'), null)", "HierarchyRequestError"),
        ("document.createElementNS('', 'a:b')", "NamespaceError"),
        ("document.createElementNS('urn:x', 'xmlns')", "NamespaceError"),
        ("document.createElementNS('urn:x', 'a:b c')", "InvalidCharacterError"),
        ("p.setAttributeNS(null, 'a:b', '')", "NamespaceError"),
        ("document.createProcessingInstruction('x', '?>')", "InvalidCharacterError"),
        ("document.createCDATASection('x')", "NotSupportedError"),
        ("new StaticRange({ startContainer: document.doctype, startOffset: 0, endContainer: p, endOffset: 0 })", "InvalidNodeTypeError"),
        ("new AbstractRange()", "TypeError"),
    ] {
        assert_eq!(error(source), name, "{source}");
    }
}

#[test]
fn comparing_points() {
    assert_eq!(
        run("const a = new Range(), b = new Range(), [p, q] = document.querySelectorAll('p'); a.selectNode(p); b.selectNode(q); \
             [a.compareBoundaryPoints(Range.START_TO_START, b), a.compareBoundaryPoints(Range.START_TO_END, b), a.compareBoundaryPoints(Range.END_TO_END, b), b.compareBoundaryPoints(Range.END_TO_START, a), \
              a.comparePoint(q, 0), a.isPointInRange(p, 1), a.isPointInRange(q, 0), a.isPointInRange(document.createElement('p'), 0), a.intersectsNode(p), a.intersectsNode(q)].join()"),
        "-1,0,-1,0,1,true,false,false,true,false"
    );
}

#[test]
fn splitting_and_joining_text() {
    assert_eq!(
        run("const p = document.querySelector('p'), t = p.firstChild, a = new Range(), b = new Range(); a.setStart(t, 4); a.setEnd(p, 1); b.setStart(t, 1); b.setEnd(t, 5); \
             const rest = t.splitText(3); const split = [t.data, rest.data, a.startContainer === rest, a.startOffset, a.endOffset, b.startContainer === t, b.endContainer === rest, b.endOffset]; \
             p.normalize(); [...split, p.childNodes.length, a.startContainer === t, a.startOffset, a.endOffset, b.endOffset, a + '|' + b].join()"),
        "Hel,lo ,true,1,2,true,true,2,3,true,4,1,5,o |ello"
    );
    assert_eq!(
        run("const p = document.createElement('p'); p.append('', 'a', '', 'b', document.createElement('i'), ''); p.normalize(); [...p.childNodes].map((n) => n.data ?? n.nodeName).join()"),
        "ab,I"
    );
    assert_eq!(
        run("const t = document.createTextNode('a\u{1F600}bc'); t.insertData(3, 'X'); t.deleteData(0, 1); t.appendData('!'); t.data + t.substringData(2, 2)"),
        "\u{1F600}Xbc!Xb"
    );
}

#[test]
fn the_selection() {
    let (mut js, _) = page(PAGE);
    let mut run = |source: &str| js.eval(source, "test").expect("no exception").to_string();
    run("let changes = 0; document.onselectionchange = () => changes++; const s = getSelection(), [p, q] = document.querySelectorAll('p'); 0");
    assert_eq!(run("[s === document.getSelection(), s.type, s.rangeCount, s.anchorNode, s.isCollapsed, s.direction].join()"), "true,None,0,,true,none");
    assert_eq!(
        run("s.setBaseAndExtent(q.firstChild, 2, p.firstChild, 1); [s, s.direction, s.anchorNode === q.firstChild, s.anchorOffset, s.focusOffset, s.containsNode(p.children[0]), s.containsNode(q), s.containsNode(q, true)].join()"),
        "ello big worldtw,backward,true,2,1,true,false,true"
    );
    assert_eq!(run("s.extend(q.firstChild, 3); [s, s.direction].join()"), "o,forward");
    assert_eq!(run("s.collapse(p, 1); [s.type, s.getRangeAt(0) === s.getRangeAt(0)].join()"), "Caret,true");
    assert_eq!(run("s.selectAllChildren(q); const r = s.getRangeAt(0); r.setStart(q.firstChild, 1); s + (r === s.getRangeAt(0))"), "wotrue");
    // Only ranges of the document can be selected.
    assert_eq!(run("const d = document.createElement('p'); d.append('x'); s.collapse(d, 0); s + ''"), "wo");
    assert_eq!(run("r.setStart(d, 0); [s.rangeCount, s.anchorNode].join()"), "0,");
    assert_eq!(run("s.removeAllRanges(); s.addRange(r); s.rangeCount"), "0");
    run("s.selectAllChildren(q); q.remove(); 0");
    assert_eq!(run("[s.anchorNode === document.body, s.anchorOffset, changes].join()"), "true,1,0");
    js.run_until_idle(std::time::Duration::from_secs(1));
    assert_eq!(js.eval("changes", "test").expect("a number").to_string(), "1");
    // From outside.
    let text = js.with_document(|d| {
        let p = d.descendants(d.root()).find(|&n| d.tag_name(n) == Some("p"));
        d.first_child(p.expect("a paragraph")).expect("a text")
    });
    assert!(js.select(Some((Boundary::new(text, 4), Boundary::new(text, 1)))));
    assert!(!js.select(Some((Boundary::new(text, 4), Boundary::new(text, 99)))));
    assert_eq!(js.eval("[changes, s, s.anchorOffset].join()", "test").expect("text").to_string(), "2,ell,4");
    let shown = |js: &JsRuntime| js.with_document(|d| {
            let s = d.selection()?;
            Some(d.range_text(&d.range(s.range)?))
        });
    assert_eq!(shown(&js).as_deref(), Some("ell"));
    js.eval("p.firstChild.insertData(2, '--')", "test").expect("changed");
    assert_eq!(shown(&js).as_deref(), Some("e--ll"));
    js.eval("p.firstChild.splitText(3); p.normalize()", "test").expect("changed");
    assert_eq!(shown(&js).as_deref(), Some("e--ll"));
    assert!(js.select(None));
    assert_eq!(shown(&js), None);
}

#[test]
fn walkers_and_iterators() {
    assert_eq!(
        run("const w = document.createTreeWalker(document.body, NodeFilter.SHOW_ALL, (n) => n.nodeName === 'B' ? NodeFilter.FILTER_REJECT : n.nodeName === 'P' ? NodeFilter.FILTER_SKIP : 1), out = []; while (w.nextNode()) out.push(w.currentNode.data); \
             out.push(w.previousNode().data, w.previousSibling()?.data, w.parentNode()); out.join('|')"),
        "Hello | world|two| world|Hello |[object HTMLBodyElement]"
    );
    assert_eq!(
        run("const it = document.createNodeIterator(document.body, NodeFilter.SHOW_ELEMENT), out = []; it.nextNode(); it.nextNode(); out.push(it.referenceNode.nodeName, it.pointerBeforeReferenceNode); \
             it.referenceNode.remove(); out.push(it.referenceNode.nodeName, it.nextNode().textContent, it.nextNode(), it.previousNode().textContent); out.join('|')"),
        "P|false|BODY|two||two"
    );
}

/// Filters are script: they may throw, ask the same walker and take the tree
/// apart.
#[test]
fn hostile_filters() {
    assert_eq!(
        run("const w = document.createTreeWalker(document.body, -1, () => w.nextNode()); let e1; try { w.nextNode(); } catch (e) { e1 = e.name; } e1 + w.currentNode.nodeName"),
        "InvalidStateErrorBODY"
    );
    assert_eq!(
        run("const it = document.createNodeIterator(document.body, -1, () => { throw 'mine'; }); let c; try { it.nextNode(); } catch (e) { c = e; } c + it.referenceNode.nodeName"),
        "mineBODY"
    );
    assert_eq!(
        run("const w = document.createTreeWalker(document.body, -1, (n) => { n.remove(); document.body.innerHTML = '<p>x</p>'; return 3; }); let k = 0; for (; k < 50 && w.nextNode(); k++); k <= 50"),
        "true"
    );
    assert_eq!(
        run("const it = document.createNodeIterator(document.body, -1, (n) => { n.replaceChildren?.(); return 1; }); const out = []; for (let n, k = 0; k < 50 && (n = it.nextNode()); k++) out.push(n.nodeName); out.join()"),
        "BODY"
    );
    assert_eq!(
        run("let k = 0; const w = document.createTreeWalker(document.body, -1, { get acceptNode() { k++; return () => 1; } }); while (w.nextNode()); k"),
        "7"
    );
}

/// Observers and custom elements that change the tree while a range works on
/// it.
#[test]
fn reactions_to_ranges() {
    assert_eq!(
        run("let calls = []; customElements.define('x-a', class extends HTMLElement { connectedCallback() { calls.push('in'); document.body.replaceChildren(); } disconnectedCallback() { calls.push('out'); } }); \
             const r = new Range(); r.setStart(document.querySelector('p').firstChild, 2); r.insertNode(document.createElement('x-a')); [calls.join(), r.startContainer.nodeName, r.startOffset, document.body.childNodes.length].join('|')"),
        "in,out|BODY|0|0"
    );
    assert_eq!(
        run("let calls = []; class A extends HTMLElement { connectedCallback() { calls.push('in'); } disconnectedCallback() { calls.push('out'); } } class B extends A { connectedMoveCallback() { calls.push('moved'); } } \
             customElements.define('x-a', A); customElements.define('x-b', class extends B {}); const a = document.createElement('x-a'), b = document.createElement('x-b'); document.body.append(a, b); \
             document.body.moveBefore(a, document.body.firstChild); document.body.moveBefore(b, a); calls.join() + (document.body.firstChild === b)"),
        "in,in,out,in,movedtrue"
    );
}

/// What a callback changes calls back at once, but it does not go on with the elements that came
/// in together with its own. With reddit.com that went deeper until the stack was full.
#[test]
fn callbacks_do_not_nest_by_the_number_of_elements() {
    assert_eq!(
        run("let depth = 0, most = 0, n = 0; customElements.define('x-in', class extends HTMLElement { connectedCallback() { n++; } }); \
             customElements.define('x-a', class extends HTMLElement { connectedCallback() { most = Math.max(most, ++depth); this.attachShadow({ mode: 'open' }).innerHTML = '<x-in></x-in>'; if (n % 100 === 0) this.title = n; depth--; } }); \
             document.body.innerHTML = '<x-a></x-a>'.repeat(5000); [n, most].join()"),
        "5000,1"
    );
    // But each element hears of all in order: the second one is in before its attribute changes,
    // and that comes before the third.
    assert_eq!(
        run("let calls = []; customElements.define('x-a', class extends HTMLElement { static observedAttributes = ['v']; \
             connectedCallback() { calls.push('in ' + this.id); if (this.id === '1') { this.nextSibling.setAttribute('v', 1); calls.push('done'); } } \
             attributeChangedCallback(name) { calls.push(name + ' ' + this.id); } disconnectedCallback() { calls.push('out ' + this.id); } }); \
             document.body.replaceChildren(...[1, 2, 3].map((id) => { const e = document.createElement('x-a'); e.id = id; return e; })); document.body.replaceChildren(); calls.join()"),
        "in 1,in 2,v 2,done,in 3,out 1,out 2,out 3"
    );
}

#[test]
fn names_with_prefixes() {
    assert_eq!(
        run("const e = document.createElementNS('urn:x', 'a:Bc'); e.setAttributeNS('urn:y', 'q:n', '1'); e.setAttributeNS('urn:y', 'r:n', '2'); e.setAttribute('n', '3'); const c = e.cloneNode(); \
             [e.tagName, e.localName, e.prefix, e.namespaceURI, c.tagName, c.namespaceURI, e.attributes.length, c.getAttributeNS('urn:y', 'n'), c.getAttribute('n'), c.isEqualNode(e), c.hasAttributeNS('urn:z', 'n'), \
              e.getAttributeNodeNS('urn:y', 'n').namespaceURI].join()"),
        "a:Bc,Bc,a,urn:x,a:Bc,urn:x,2,2,3,true,false,urn:y"
    );
    assert_eq!(
        run("const svg = document.createElementNS('http://www.w3.org/2000/svg', 'use'); svg.setAttributeNS('http://www.w3.org/1999/xlink', 'xlink:href', '#a'); \
             const at = svg.attributes[0]; [svg.getAttribute('xlink:href'), svg.getAttributeNS('http://www.w3.org/1999/xlink', 'href'), at.name, at.localName, at.prefix, at.namespaceURI, svg.outerHTML].join()"),
        "#a,#a,xlink:href,href,xlink,http://www.w3.org/1999/xlink,<use xlink:href=\"#a\"></use>"
    );
    assert_eq!(
        run("const p = document.querySelector('p'); p.id = 'x'; const a = p.getAttributeNode('id'); p.removeAttributeNode(a); const b = document.createAttribute('id'); b.value = 'y'; \
             [a.value, a.ownerElement, p.id, p.setAttributeNode(b), p.id, b.ownerElement === p, (b.value = 'z', p.id), p.setAttributeNode(a).value, p.id].join()"),
        "x,,,,y,true,z,z,x"
    );
}

/// Ranges that nobody has any more cost nothing.
#[test]
fn dropped_ranges_are_gone() {
    let (mut js, _) = page(PAGE);
    js.eval("const list = document.body.appendChild(document.createElement('ul')); for (let i = 0; i < 2000; i++) list.append(document.createElement('li')); \
             for (let i = 0; i < 100000; i++) { const r = new Range(); r.selectNode(list.childNodes[i % 7]); if (i % 10 === 0) document.createNodeIterator(list).nextNode(); }", "test")
        .expect("no exception");
    js.collect_garbage();
    let mut time = |source: &str| {
        let start = std::time::Instant::now();
        js.eval(source, "test").expect("no exception");
        start.elapsed()
    };
    let _ = time("0");
    let after = time("for (let i = 0; i < 2000; i++) list.append(list.firstChild)");
    // With a hundred thousand ranges to look at for each, it takes a second.
    assert!(after.as_millis() < 500, "{after:?}");
}

/// `CSS.highlights`, and where its ranges are.
#[test]
fn highlights_are_told() {
    let (mut js, _) = page("<!DOCTYPE html><body><p>h\u{e4}\u{1f600}llo <b>big</b> <i></i>world</p></body>");
    let run = |js: &mut JsRuntime, source: &str| {
        let out = js.eval(source, "test").expect("no exception").to_string();
        js.run_until_idle(std::time::Duration::from_millis(20));
        out
    };
    assert!(js.highlights().is_empty());
    let out = run(
        &mut js,
        "p = document.querySelector('p'); t = p.firstChild; range = (a, i, b, j) => { const r = new Range(); r.setStart(a, i); r.setEnd(b, j); return r; };
         one = new Highlight(range(t, 4, t, 6), range(t, 1, t, 2)); two = new Highlight(range(p, 1, p, 3)); two.priority = -1.5;
         three = new Highlight(new StaticRange({ startContainer: p, startOffset: 3, endContainer: p, endOffset: 4 }));
         const { highlights: all } = CSS, said = [one.size, one.priority, two.priority, one.type, all.size];
         all.set('one', one).set('two', two).set('three', three);
         one.type = 'nothing'; two.type = 'grammar-error'; one.add([...one][0]);
         for (const f of [() => new Highlight(p), () => all.set('x', {}), () => new HighlightRegistry()]) try { f(); } catch (e) { said.push(e.name); }
         said.push(one.type, two.type, one.size, [...all.keys()].join('+'), all.get('one') === one, all.has('x'), [...all][1][1] === two, one.has(p));
         said.join()",
    );
    assert_eq!(out, "2,0,-1,highlight,0,TypeError,TypeError,TypeError,highlight,grammar-error,2,one+two+three,true,false,true,false");
    let texts = |js: &mut JsRuntime| {
        let all = js.highlights();
        js.with_document(|doc| {
        let show = |[from, to]: [(lean_dom::NodeId, usize); 2]| match from.0 == to.0 {
            true => doc.text(from.0).unwrap().get(from.1..to.1).unwrap_or("-").to_owned(),
            false => format!("{}..{}", &doc.text(from.0).unwrap()[from.1..], &doc.text(to.0).unwrap()[..to.1]),
        };
        all.iter().map(|h| format!("{}: {}", h.name, h.parts.iter().map(|p| show(*p)).collect::<Vec<_>>().join("|"))).collect::<Vec<_>>()
        })
    };
    // Between `<i>` and the text there is nothing: such a part ends before it begins.
    assert_eq!(texts(&mut js), ["two: big.. ", "one: ll|\u{e4}", "three: world.. "]);
    run(&mut js, "t.insertData(0, 'xx'); p.querySelector('b').remove(); one.priority = -9; 0");
    assert_eq!(texts(&mut js), ["one: ll|\u{e4}", "two:  ", "three: world"]);
    run(&mut js, "p.remove(); CSS.highlights.delete('two'); 0");
    assert_eq!(texts(&mut js), ["one: ", "three: "]);
    run(&mut js, "CSS.highlights.clear(); 0");
    assert!(js.highlights().is_empty());
}

/// How pages clean markup that is not theirs: it is parsed in a document that
/// nobody sees, for a range around its body, and copied node by node.
#[test]
fn markup_read_in_a_document_without_a_window() {
    let (mut js, _) = page("<body>");
    check(
        &mut js,
        &[
            ("var c = document.implementation.createHTMLDocument(''), r = c.createRange(); r.selectNode(c.body); r.startContainer === c.documentElement", "true"),
            ("var f = r.createContextualFragment('a <b>x</b> c'); Array.from(f.childNodes, (n) => n.nodeName).join() + (f.ownerDocument === c)", "#text,B,#texttrue"),
            ("r = document.createRange(); r.setStart(document.documentElement, 0); r.createContextualFragment('<td>x').firstChild.nodeName", "#text"),
            // Its sheets have rules, and end with their element.
            ("var s = c.createElement('style'); s.sheet", "null"),
            ("c.head.append(s); s.sheet.insertRule('a { color: red }', 0); s.sheet.cssRules[0].selectorText + s.sheet.cssRules[0].style.color + (s.sheet.ownerNode === s) + c.styleSheets.length + document.styleSheets.length", "aredtrue10"),
            ("s.remove(); s.sheet", "null"),
        ],
    );
}

#[test]
fn modifying_a_selection_in_a_shadow_editor() {
    let (mut js, _) = page("<div id=h></div>");
    let result = js.eval(r#"
        const root = document.getElementById('h').attachShadow({mode:'closed'});
        root.innerHTML = '<div contenteditable>😀 hello world</div>';
        const s = getSelection(), t = root.firstChild.firstChild;
        s.collapse(t, 0);
        s.modify('move','forward','character');
        s.modify('extend','forward','word');
        const hidden = s.getComposedRanges()[0], visible = s.getComposedRanges({shadowRoots:[root]})[0];
        [s.anchorOffset,s.focusOffset,hidden.startContainer === document.body,
         hidden.endOffset-hidden.startOffset,visible.startContainer === t,visible.startOffset].join()
    "#, "").unwrap();
    assert_eq!(result.to_string(), "2,8,true,1,true,2");
}

#[test]
fn regression_attr_is_its_own_range_root() {
    assert_eq!(
        run(r#"
        const p = document.querySelector('p'), r = new Range();
        p.setAttribute('title', 'long');
        const a = p.getAttributeNode('title'), b = a.cloneNode();
        r.setStart(a, 0);
        const copy = r.cloneRange();
        r.setEnd(b, 0);
        [copy.startContainer === a, copy.endContainer === a, copy.collapsed,
         r.startContainer === b, r.comparePoint(b, 0), r.intersectsNode(a),
         r.isPointInRange(p, 0), r.toString()].join(',')
    "#),
        "true,true,true,true,0,false,false,"
    );
    assert_eq!(
        error("p.id='test'; range.setEnd(p.getAttributeNode('id'), 1)"),
        "IndexSizeError"
    );
}

#[test]
fn regression_static_range_requires_all_members() {
    assert_eq!(
        run(r#"
        const init = {startContainer: document, endContainer: document, startOffset: 0, endOffset: 0};
        Object.keys(init).map(key => {
            try { new StaticRange({...init, [key]: undefined}); return 'accepted'; }
            catch (e) { return e.name; }
        }).join(',')
    "#),
        "TypeError,TypeError,TypeError,TypeError"
    );
}

#[test]
fn attr_transition_and_static_dictionary_order() {
    assert_eq!(
        run(r#"
        const p = document.querySelector('p'), r = new Range();
        p.setAttribute('data-a', 'v');
        const a = p.getAttributeNode('data-a');
        r.selectNodeContents(a);
        p.removeAttribute('data-a');
        try { r.setStart(p, 99); } catch {}
        const unchanged = r.startContainer === a && r.commonAncestorContainer === a;
        r.setEnd(p, 1);
        const keys = [];
        const init = Object.create({endContainer:p, endOffset:null, startContainer:p, startOffset:-1});
        const s = new StaticRange(new Proxy(init, { get(t,k) { keys.push(k); return t[k]; } }));
        [unchanged, r.startContainer === p, r.startOffset, r.collapsed, s.startOffset, s.endOffset, ...keys].join(',')
    "#),
        "true,true,1,true,4294967295,0,endContainer,endOffset,startContainer,startOffset"
    );
}

#[test]
fn failed_offset_conversion_preserves_range_boundaries() {
    assert_eq!(
        run(r#"
        const p = document.querySelector('p'), text = p.firstChild;
        p.setAttribute('title', 'test');
        const attr = p.getAttributeNode('title'), failures = [];
        for (const method of ['setStart', 'setEnd']) {
            for (const target of [attr, text]) {
                const marker = new TypeError('offset');
                for (const offset of [Symbol(), {valueOf() { throw marker; }}]) {
                    const r = new Range();
                    if (target === text) {
                        r.setStart(text, 1);
                        r.setEnd(text, 4);
                    }
                    const before = r.cloneRange();
                    let caught;
                    try { r[method](target, offset); } catch (e) { caught = e; }
                    if (!(typeof offset === 'symbol' ? caught instanceof TypeError : caught === marker)
                        || r.startContainer !== before.startContainer || r.startOffset !== before.startOffset
                        || r.endContainer !== before.endContainer || r.endOffset !== before.endOffset)
                        failures.push([method, target.nodeName, typeof offset].join(':'));
                }
            }
        }
        failures.join(',')
    "#),
        ""
    );
}

#[test]
fn common_ancestor_requires_a_live_range() {
    assert_eq!(
        error(
            "const s = new StaticRange({startContainer: p, startOffset: 0, endContainer: p, endOffset: 0}); \
             Reflect.get(Range.prototype, 'commonAncestorContainer', s);"
        ),
        "TypeError"
    );
}

#[test]
fn normalize_distinguishes_empty_text_at_and_between_merge_points() {
    assert_eq!(
        run(r#"
            const p = document.createElement('p');
            p.append('😀', '', '', 'x', '', '', document.createElement('i'));
            const ranges = [1, 2, 4, 5].map(i => {
                const r = new Range(), t = p.childNodes[i];
                r.setStartBefore(t);
                r.setEnd(t, 0);
                return r;
            });
            p.normalize();
            ranges.map(r => [r.collapsed, r.startContainer.nodeName, r.startOffset].join(':')).join()
        "#),
        "true:#text:2,true:#text:2,true:P:1,true:P:1"
    );
}
