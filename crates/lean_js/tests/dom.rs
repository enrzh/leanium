//! The DOM bindings.
mod common;
use common::*;
use lean_js::MutationRecord as M;

const HTML: &str = "<!DOCTYPE html><html><head><title> A  title </title></head><body>\
    <div id=main class='a b'><p>One</p><!--c--><p class=b>Two</p>tail</div>\
    <template><i>in</i></template><svg viewBox='0 0 1 1'></svg></body></html>";

#[test]
fn navigation() {
    let (mut js, _) = page(HTML);
    js.eval("var main = document.getElementById('main')", "a")
        .unwrap();
    check(
        &mut js,
        &[
            ("[document.nodeType, document.nodeName].join()", "9,#document"),
            ("document.documentElement.tagName + document.head.tagName + document.body.tagName", "HTMLHEADBODY"),
            ("document.title", "A title"),
            ("document.title = 'New'; document.title", "New"),
            ("[main.tagName, main.localName, main.nodeName, main.nodeType].join()", "DIV,div,DIV,1"),
            ("main.childNodes.length", "4"),
            ("[...main.childNodes].map(n => n.nodeName).join()", "P,#comment,P,#text"),
            ("main.children.length + main.childElementCount", "4"),
            ("main.firstChild === main.childNodes[0] && main.lastChild === main.childNodes.item(3)", "true"),
            ("main.firstChild.nextSibling.nextSibling.previousSibling.data", "c"),
            ("main.firstElementChild.nextElementSibling.textContent", "Two"),
            ("main.lastElementChild.previousElementSibling.textContent", "One"),
            ("main.parentNode === document.body && main.parentElement === main.parentNode", "true"),
            ("document.documentElement.parentElement", "null"),
            ("document.documentElement.parentNode === document", "true"),
            ("main.ownerDocument === document && document.ownerDocument === null", "true"),
            ("main.textContent", "OneTwotail"),
            ("document.textContent", "null"),
            ("main.contains(main.firstChild.firstChild) && main.contains(main) && !main.contains(null)", "true"),
            ("main.getRootNode() === document && main.isConnected", "true"),
            ("main.hasChildNodes()", "true"),
            ("main.childNodes[9]", "undefined"),
            ("main.childNodes.item(9)", "null"),
            ("2 in main.childNodes && !(4 in main.childNodes)", "true"),
            ("Object.keys(main.children).join()", "0,1"),
            ("main.lastChild.length", "4"),
            ("document.doctype.name", "html"),
            ("document.childNodes[0].name", "html"),
            ("document.readyState + document.compatMode", "loadingCSS1Compat"),
        ],
    );
}

#[test]
fn interfaces() {
    let (mut js, _) = page(HTML);
    check(
        &mut js,
        &[
            ("main = document.querySelector('div'); [main instanceof HTMLElement, main instanceof Element, main instanceof Node, main instanceof EventTarget].join()", "true,true,true,true"),
            ("document.querySelector('svg') instanceof SVGElement && !(document.querySelector('svg') instanceof HTMLElement)", "true"),
            ("document.querySelector('svg').tagName + document.querySelector('svg').namespaceURI", "svghttp://www.w3.org/2000/svg"),
            ("document.querySelector('svg').getAttribute('viewBox')", "0 0 1 1"),
            ("`${main} ${document}`", "[object HTMLDivElement] [object HTMLDocument]"),
            ("Node.TEXT_NODE + main.ELEMENT_NODE", "4"),
            ("new Element()", "!Uncaught TypeError: Illegal constructor"),
            ("Object.getOwnPropertyDescriptor(Node.prototype, 'nodeType').get.call({})", "!Uncaught TypeError: Illegal invocation"),
            ("Element.prototype.getAttribute.call(document, 'x')", "!Uncaught TypeError: Illegal invocation"),
            ("main.appendChild({})", "!Uncaught TypeError: parameter 1 is not of type 'Node'"),
            ("main.appendChild(new Uint8Array(2))", "!Uncaught TypeError: parameter 1 is not of type 'Node'"),
            ("main.appendChild(main.childNodes)", "!Uncaught TypeError: parameter 1 is not of type 'Node'"),
            ("main.appendChild(window)", "!Uncaught TypeError: parameter 1 is not of type 'Node'"),
            ("main.contains({})", "false"),
        ],
    );
}

#[test]
fn mutation() {
    let (mut js, _) = page("<body><ul id=l></ul></body>");
    js.eval("var l = document.getElementById('l'); var mk = (t, x) => { const e = document.createElement(t); e.textContent = x; return e }", "a").unwrap();
    check(
        &mut js,
        &[
            ("const a = mk('LI', 'a'); l.appendChild(a) === a", "true"),
            ("const c = mk('li', 'c'); l.appendChild(c); l.insertBefore(mk('li', 'b'), c); l.textContent", "abc"),
            ("l.innerHTML", "<li>a</li><li>b</li><li>c</li>"),
            ("l.insertBefore(c, null) === c && l.lastChild === c", "true"),
            ("l.appendChild(a); l.textContent", "bca"),
            ("l.replaceChild(mk('li', 'x'), c) === c; l.textContent", "bxa"),
            ("l.replaceChild(a, l.firstChild); l.textContent", "ax"),
            ("l.replaceChild(l.lastChild, a); l.textContent", "x"),
            ("l.removeChild(a)", "!Uncaught NotFoundError: reference node is not a child of the parent"),
            ("try { l.appendChild(document.body) } catch (e) { [e.name, e.code, e instanceof DOMException, e instanceof Error].join() }", "HierarchyRequestError,3,true,true"),
            ("document.appendChild(document.createElement('html'))", "!Uncaught HierarchyRequestError: node cannot be inserted there"),
            ("const f = document.createDocumentFragment(); f.appendChild(mk('li', 1)); f.append(mk('li', 2), 'txt'); l.appendChild(f); [l.textContent, f.childNodes.length].join()", "x12txt,0"),
            ("l.replaceChildren('only'); l.innerHTML", "only"),
            ("l.prepend(mk('li', 'p')); l.firstChild.after('A', mk('b', 'B')); l.firstChild.before('0'); l.innerHTML", "0<li>p</li>A<b>B</b>only"),
            ("l.querySelector('li').replaceWith('q'); l.innerHTML", "0qA<b>B</b>only"),
            ("l.querySelector('b').remove(); l.childNodes.length", "4"),
            ("l.textContent = '<&>'; l.innerHTML", "&lt;&amp;&gt;"),
            ("l.textContent = null; l.firstChild", "null"),
            ("const t = document.createTextNode('ä'); t.data += '€'; t.nodeValue + t.length", "ä€2"),
            ("document.createComment('x').nodeType", "8"),
            ("document.createElement('a b')", "!Uncaught InvalidCharacterError: the tag name provided is not a valid name"),
            ("document.createElementNS('http://www.w3.org/2000/svg', 'linearGradient').tagName", "linearGradient"),
            ("while (l.firstChild) l.removeChild(l.firstChild); l.append('a', 'b'); const kids = l.childNodes; while (kids.length) l.removeChild(kids[0]); l.childNodes.length", "0"),
            ("const deep = mk('div', ''); deep.setAttribute('k', 'v'); deep.append(mk('p', 'x')); const k = deep.cloneNode(true); [k.outerHTML, deep.cloneNode().outerHTML, k.firstChild === deep.firstChild].join()", "<div k=\"v\"><p>x</p></div>,<div k=\"v\"></div>,false"),
        ],
    );
}

#[test]
fn attributes_and_classes() {
    let (mut js, _) = page("<p id=x class='a  b' DATA-K=v>t</p>");
    js.eval("var x = document.getElementById('x')", "a")
        .unwrap();
    check(
        &mut js,
        &[
            ("x.getAttribute('data-k') + x.getAttribute('DATA-K')", "vv"),
            ("x.getAttribute('nope')", "null"),
            ("x.setAttribute('Foo', 1); [x.getAttribute('foo'), x.hasAttribute('FOO'), x.getAttributeNames().join('|')].join()", "1,true,id|class|data-k|foo"),
            ("x.setAttribute('foo', 'two'); x.getAttribute('foo')", "two"),
            ("x.removeAttribute('foo'); [x.getAttribute('foo'), x.hasAttribute('foo')].join()", ",false"),
            ("x.setAttribute('a b', 1)", "!Uncaught InvalidCharacterError: the attribute name is not a valid name"),
            ("x.toggleAttribute('hidden') && x.hasAttribute('hidden') && !x.toggleAttribute('hidden')", "true"),
            ("x.id = 'y'; [document.getElementById('x'), document.getElementById('y') === x, x.id].join()", ",true,y"),
            ("x.className", "a  b"),
            ("x.classList === x.classList && x.classList.contains('a')", "true"),
            ("x.classList.add('c', 'a'); x.classList.remove('b'); x.className", "a c"),
            ("[x.classList.toggle('c'), x.classList.toggle('d'), x.classList.toggle('d', true), x.classList.length].join()", "false,true,true,2"),
            ("x.classList.replace('d', 'e') && [...x.classList].join()", "a,e"),
            ("x.classList.add('')", "!Uncaught SyntaxError: the token must not be empty"),
            ("x.className = 'q'; document.getElementsByClassName('q')[0] === x", "true"),
        ],
    );
}

#[test]
fn queries_and_live_collections() {
    let (mut js, _) = page(HTML);
    js.eval("var main = document.getElementById('main')", "a")
        .unwrap();
    check(
        &mut js,
        &[
            ("document.querySelector('#main > p.b').textContent", "Two"),
            ("document.querySelector('.none')", "null"),
            ("document.querySelectorAll('p, svg').length", "3"),
            ("[...document.querySelectorAll('p')].map(p => p.textContent).join()", "One,Two"),
            ("let n = 0; document.querySelectorAll('p').forEach((p, i, l) => { n += i + l.length }); n", "5"),
            ("document.querySelector(':unknown')", "!Uncaught SyntaxError: ':unknown' is not a valid or supported selector"),
            ("const p = document.querySelector('p'); p.matches('div > p') && p.closest('.a') === main && p.closest('ul')", "null"),
            ("const live = document.getElementsByTagName('p'), fixed = document.querySelectorAll('p'), kids = main.children; main.append(document.createElement('p')); [live.length, fixed.length, kids.length].join()", "3,2,3"),
            ("const byClass = document.getElementsByClassName('a b'); byClass.length", "1"),
            ("p.className = 'b a'; byClass.length", "2"),
            ("document.getElementsByTagName('*').length > 5", "true"),
            ("document.getElementsByTagName('P').namedItem('zz')", "null"),
            ("main.getElementsByTagName('div').length", "0"),
            ("fixed[0].remove(); main.remove(); [fixed.length, fixed[0].textContent, live.length].join()", "2,One,0"),
            ("document.getElementById('main')", "null"),
            ("const d = document.createElement('u'); d.id = 'dup'; const e = d.cloneNode(); document.body.append(d, e); document.getElementById('dup') === d", "true"),
            ("d.remove(); document.getElementById('dup') === e", "true"),
            ("document.body.prepend(d); document.getElementById('dup') === d", "true"),
        ],
    );
}

#[test]
fn events() {
    let (mut js, host) = page("<div id=o><p id=i></p></div>");
    js.eval(
        "var log = [], o = document.getElementById('o'), i = document.getElementById('i');
         for (const [n, t] of [['w', window], ['d', document], ['o', o], ['i', i]]) {
           t.addEventListener('x', (e) => log.push(n + 'c' + e.eventPhase), true);
           t.addEventListener('x', function (e) { log.push(n + e.eventPhase); if (this !== e.currentTarget) log.push('?') });
         }",
        "a",
    )
    .unwrap();
    check(
        &mut js,
        &[
            ("i.dispatchEvent(new Event('x', { bubbles: true })); log.join(' ')", "wc1 dc1 oc1 ic2 i2 o3 d3 w3"),
            ("log = []; i.dispatchEvent(new Event('x')); log.join(' ')", "wc1 dc1 oc1 ic2 i2"),
            ("log = []; o.addEventListener('x', (e) => { log.push('stop'); e.stopPropagation() }, true); i.dispatchEvent(new Event('x', { bubbles: true })); log.join(' ')", "wc1 dc1 oc1 stop"),
            ("const f = (e) => { log.push(e.detail); e.preventDefault() }; log = []; i.addEventListener('y', f); i.addEventListener('y', f); const r = i.dispatchEvent(new CustomEvent('y', { detail: 7, cancelable: true })); [log, r].join()", "7,false"),
            ("i.removeEventListener('y', f); i.dispatchEvent(new CustomEvent('y', { cancelable: true }))", "true"),
            ("log = []; i.addEventListener('z', () => log.push(1), { once: true }); i.dispatchEvent(new Event('z')); i.dispatchEvent(new Event('z')); log.length", "1"),
            ("log = []; i.onclick = () => false; i.addEventListener('click', { handleEvent() { log.push('h') } }); i.dispatchEvent(new Event('click', { cancelable: true })) + log.join()", "falseh"),
            ("i.dispatchEvent({})", "!Uncaught TypeError: parameter 1 is not of type 'Event'"),
            ("class T extends EventTarget {} const t = new T(); let hit = 0; t.addEventListener('a', () => hit++); t.dispatchEvent(new Event('a')); hit", "1"),
            ("const ac = new AbortController(); t.addEventListener('b', () => hit++, { signal: ac.signal }); ac.abort(); t.dispatchEvent(new Event('b')); [hit, ac.signal.aborted].join()", "1,true"),
            ("log = []; addEventListener('g', () => log.push('g')); dispatchEvent(new Event('g')); log.join()", "g"),
            ("i.addEventListener('t', () => { throw new Error('listener') }); i.addEventListener('t', () => log.push('after')); i.dispatchEvent(new Event('t')); log.join()", "g,after"),
        ],
    );
    assert_eq!(
        host.0.borrow().errors[0].message,
        "Uncaught Error: listener"
    );
    let i = js
        .with_document(|d| {
            d.descendants(d.root())
                .find(|&n| d.attr_by_name(n, "id") == Some("i"))
        })
        .unwrap();
    js.eval(
        "i.addEventListener('click', (e) => { log = [e.isTrusted]; e.preventDefault() })",
        "a",
    )
    .unwrap();
    assert!(!js.dispatch_event(i, "click", true));
    check(&mut js, &[("log[0]", "true")]);
}

#[test]
fn lifecycle_events() {
    let (mut js, _) = page("<p>");
    js.eval(
        "var log = [];
         document.addEventListener('DOMContentLoaded', () => log.push('dcl ' + document.readyState));
         window.addEventListener('DOMContentLoaded', () => log.push('win'));
         window.onload = () => log.push('load ' + document.readyState);
         document.addEventListener('load', () => log.push('never'));",
        "a",
    )
    .unwrap();
    js.fire_dom_content_loaded();
    js.fire_load();
    check(
        &mut js,
        &[("log.join()", "dcl interactive,win,load complete")],
    );
}

#[test]
fn mutations_are_recorded() {
    let (mut js, _) = page("<p id=x>t</p>");
    js.eval(
        "var x = document.getElementById('x'); x.textContent; x.className",
        "a",
    )
    .unwrap();
    assert!(js.take_mutations().is_empty());
    js.eval(
        "x.setAttribute('title', 'a'); x.setAttribute('title', 'a'); x.firstChild.data = 'u';
         const b = document.createElement('b'); x.appendChild(b); x.removeChild(b); x.removeAttribute('zz')",
        "a",
    )
    .unwrap();
    let records = js.take_mutations().records;
    js.with_document(|d| {
        let x = d
            .descendants(d.root())
            .find(|&n| d.tag_name(n) == Some("p"))
            .unwrap();
        let text = d.first_child(x).unwrap();
        let M::ChildInserted { child: b, .. } = records[2] else {
            panic!("{records:?}")
        };
        assert_eq!(
            records,
            [
                M::Attribute {
                    element: x,
                    name: d.atom("title").unwrap()
                },
                M::Text { node: text },
                M::ChildInserted {
                    parent: x,
                    child: b
                },
                M::ChildRemoved {
                    parent: x,
                    child: b
                },
            ]
        );
    });
    // Unseen nodes are freed at once, and the record says so.
    js.eval("document.body.innerHTML; const w = document.createElement('div'); w.append('1', '2'); document.body.appendChild(w)", "a").unwrap();
    js.take_mutations();
}

#[test]
fn embedder_changes_are_seen() {
    let (mut js, _) = page("<p id=x>t</p>");
    check(
        &mut js,
        &[
            ("document.getElementById('x').getAttribute('k')", "null"),
            ("document.getElementById('n')", "null"),
        ],
    );
    let x = js.with_document_mut(|d| {
        let x = d
            .descendants(d.root())
            .find(|&n| d.tag_name(n) == Some("p"))
            .unwrap();
        d.set_attr(x, "k", "v").unwrap();
        let n = d.create_element("i");
        d.set_attr(n, "id", "n").unwrap();
        d.append_child(x, n).unwrap();
        x
    });
    check(
        &mut js,
        &[(
            "var n = document.getElementById('n'); n.parentNode.getAttribute('k') + n.isConnected",
            "vtrue",
        )],
    );
    js.remove_node(x);
    check(
        &mut js,
        &[(
            "[n.isConnected, n.parentNode.id, document.getElementById('n')].join()",
            "false,x,",
        )],
    );
}

#[test]
fn unreachable_detached_trees_are_freed() {
    let (mut js, _) = page("<div id=keep></div>");
    js.eval(
        "var keep = document.getElementById('keep'); keep.expando = 'e';
         var inner; { const t = document.createElement('div'); t.expando = 'parent';
           inner = document.createElement('p'); t.append('x', inner);
           const wm = window.wm = new WeakMap(); wm.set(t, 'weak'); }
         for (let i = 0; i < 1000; i++) { const d = document.createElement('div');
           d.append(document.createElement('p')); d.self = d; d.addEventListener('x', () => d); }
         keep = null;",
        "a",
    )
    .unwrap();
    assert!(js.memory_usage().wrappers >= 2000);
    js.collect_garbage();
    let nodes = js.with_document(|d| d.node_count());
    assert!(nodes < 20, "{nodes} nodes left");
    assert!(js.memory_usage().wrappers < 10);
    check(
        &mut js,
        &[
            // Data on nodes in the document survives without references.
            ("document.getElementById('keep').expando", "e"),
            // So does data on any node of a reachable detached tree.
            ("[inner.parentNode.expando, wm.get(inner.parentNode), inner.previousSibling.data].join()", "parent,weak,x"),
        ],
    );
    js.eval("var list = (() => { const t = document.createElement('div'); t.append(document.createElement('q')); return t.querySelectorAll('q') })(); inner = null", "a").unwrap();
    js.collect_garbage();
    check(
        &mut js,
        &[("list[0].nodeName + list[0].parentNode.nodeName", "QDIV")],
    );
}

#[test]
fn long_tasks_do_not_pile_up_garbage() {
    let (mut js, _) = page("");
    js.eval(
        "const e = document.createElement('p'); document.body.append(e);
         for (let i = 0; i < 200000; i++) { const d = document.createElement('div'); d.textContent = 'x'; }
         for (let i = 0; i < 100000; i++) { e.textContent = 'text ' + i; }",
        "a",
    )
    .unwrap();
    let nodes = js.with_document(|d| d.node_capacity());
    assert!(nodes < 100_000, "{nodes} slots");
    check(&mut js, &[("e.textContent", "text 99999")]);
    assert!(js.take_mutations().overflowed);
}

#[test]
fn setting_an_attribute_to_what_it_is() {
    let (mut js, _host) = page("<p id=a title=x>");
    check(
        &mut js,
        &[
            ("const e = document.querySelector('p'); for (let i = 0; i < 9; i++) e.setAttribute('title', 'x'); e.title", "x"),
            ("for (let i = 0; i < 9; i++) e.setAttribute('title', i % 2 ? 'y' : 'z'); e.title", "z"),
            // Observers hear of it all the same.
            (
                "const o = new MutationObserver(() => {}); o.observe(e, { attributes: true, attributeOldValue: true });
                 e.setAttribute('title', 'z'); e.setAttribute('title', 'z'); o.takeRecords().map((r) => r.oldValue).join()",
                "z,z",
            ),
            ("o.disconnect(); e.setAttribute('title', '\\ufffd'); e.setAttribute('title', '\\ud800'); e.title.charCodeAt(0)", "65533"),
            ("try { e.setAttribute('', '') } catch (x) { x.name }", "InvalidCharacterError"),
        ],
    );
}

#[test]
fn selectors_with_ids() {
    let (mut js, _host) =
        page("<div id=a><p id=b class=c><i></i></p><p id=d></p></div><p id=d class=c></p>");
    check(
        &mut js,
        &[
            ("const q = (s, r = document) => [...r.querySelectorAll(s)].map((e) => e.localName + (e.id || '')).join(); q('#a p')", "pb,pd"),
            ("q('#d')", "pd,pd"),
            ("q('#a #d, #b i')", "i,pd"),
            ("q('#zz p, #a > .c')", "pb"),
            ("q('p', a)", "pb,pd"),
            ("q('#a p', a)", "pb,pd"),
            ("q('#a i', b)", "i"),
            ("q('#d', b)", ""),
            ("const f = a.cloneNode(true); q('#b i', f) + q('#a p', f)", "ipb,pd"),
            ("const e = b; e.id = 'n'; q('#b') + q('#n i')", "i"),
            ("e.id = 'b'; e.remove(); q('#b i') + q('#b, p')", "pd,pd"),
        ],
    );
}

#[test]
fn attributes_as_properties() {
    let (mut js, _host) = page("<body><input id=i><a id=a>");
    check(
        &mut js,
        &[
            // Numbers: what is none, too large or too small is the default.
            ("i.setAttribute('size', ' +7x'); i.size", "7"),
            ("i.setAttribute('size', '0'); i.size", "20"),
            ("try { i.size = 0 } catch (e) { e.name }", "IndexSizeError"),
            ("i.size = 4294967295; i.getAttribute('size')", "20"),
            ("i.maxLength + ',' + (i.maxLength = 5) + i.maxLength", "-1,55"),
            ("try { i.maxLength = -2 } catch (e) { e.name }", "IndexSizeError"),
            ("var td = document.createElement('td'); td.colSpan + '' + td.rowSpan", "11"),
            ("td.setAttribute('colspan', '99999'); td.setAttribute('rowspan', '99999'); td.colSpan + ',' + td.rowSpan", "1000,65534"),
            // Keywords, whatever their case; the kelvin sign is no k.
            ("i.type = 'CHECKBOX'; i.type + i.getAttribute('type')", "checkboxCHECKBOX"),
            ("i.type = 'chec\\u212abox'; i.type", "text"),
            ("a.dir = 'RTL'; a.dir + (a.dir = 'x', a.dir)", "rtl"),
            ("a.hidden = 'until-found'; a.hidden + ',' + (a.hidden = false, a.hidden)", "until-found,false"),
            ("a.ariaLabel + (a.ariaLabel = 'x', a.getAttribute('aria-label')) + (a.ariaLabel = null, a.hasAttribute('aria-label'))", "nullxfalse"),
            ("a.ariaBusy + (a.ariaBusy = '', a.ariaBusy) + (a.ariaBusy = 'TRUE', a.ariaBusy)", "nullfalsetrue"),
            ("a.ariaActiveDescendantElement = i; a.getAttribute('aria-activedescendant') + (a.ariaActiveDescendantElement === i)", "true"),
            ("a.setAttribute('aria-controls', 'i zz a'); a.ariaControlsElements.map((e) => e.id).join() + (a.ariaControlsElements === a.ariaControlsElements)", "i,atrue"),
            ("a.ariaControlsElements = [document.createElement('b')]; a.ariaControlsElements.length", "0"),
            ("a.dataset['x-y'] + ',' + (a.dataset.xY = 1, a.getAttribute('data-x-y')) + a.dataset['x-y']", "undefined,1undefined"),
            // Old ones.
            ("document.fgColor = 'red'; document.body.text + document.body.getAttribute('text')", "redred"),
            ("document.fgColor = null; document.body.getAttribute('text')", ""),
            ("['font', 'dir', 'frameset', 'frame', 'marquee', 'param', 'listing'].map((n) => document.createElement(n).constructor.name.slice(4, -7)).join()",
                "Font,Directory,FrameSet,Frame,Marquee,Param,Pre"),
            // Nothing that a page replaces decides.
            ("Element.prototype.getAttribute = () => 'evil'; a.rel = 'me'; a.rel", "me"),
        ],
    );
}

#[test]
fn attributes_of_instructions() {
    let (mut js, _host) = page("");
    check(
        &mut js,
        &[
            ("var p = document.createProcessingInstruction('x', 'a=\"1\" b=\\'2\\''); p.getAttribute('a') + p.getAttribute('b') + p.getAttribute('c')", "12null"),
            ("p.getAttributeNames().join() + p.hasAttributes() + p.hasAttribute('b')", "a,btruetrue"),
            ("p.setAttribute('a', '3'); p.removeAttribute('b'); p.data", "a=\"3\""),
            ("p.toggleAttribute('k') + p.data", "truea=\"3\" k=\"\""),
        ],
    );
}

#[test]
fn the_encoding_of_the_document() {
    let (mut js, _host) = page("");
    assert_eq!(run(&mut js, "document.characterSet"), "UTF-8");
    assert!(js.set_encoding("latin1"));
    assert!(!js.set_encoding("klingon"));
    let all = "[document.characterSet, document.charset, document.inputEncoding].join()";
    assert_eq!(run(&mut js, all), "windows-1252,windows-1252,windows-1252");
    let other = "new DOMParser().parseFromString('', 'text/html').characterSet";
    assert_eq!(run(&mut js, other), "UTF-8");
    // Links and forms write their queries in it, `URL` does not.
    check(
        &mut js,
        &[
            ("var a = document.createElement('a'); a.href = 'https://example.com/?ä€あ#ä'; a.search", "?%E4%80%26%2312354%3B"),
            ("a.hash", "#%C3%A4"),
            ("var f = document.createElement('form'); f.action = 'https://example.com/?ä'; f.action", "https://example.com/?%E4"),
            ("new URL('https://example.com/?ä').search", "?%C3%A4"),
            ("var d = document.implementation.createHTMLDocument(); var b = d.createElement('a'); b.href = 'https://example.com/?ä'; b.search", "?%C3%A4"),
        ],
    );
}

#[test]
fn members_of_interfaces_are_enumerable() {
    let (mut js, _host) = page("");
    check(
        &mut js,
        &[
            ("(() => { const all = []; for (const k in new Event('x')) all.push(k); return ['type', 'preventDefault', 'constructor'].map((k) => all.includes(k)).join() })()", "true,true,false"),
            ("Object.getOwnPropertyDescriptor(URL, 'createObjectURL').enumerable", "true"),
            ("['length', 'name', 'prototype'].map((k) => Object.getOwnPropertyDescriptor(URL, k).enumerable).join()", "false,false,false"),
        ],
    );
}

#[test]
fn webstates_init_event_clears_propagation_flags() {
    let (mut js, _) = page("<p></p>");
    check(&mut js, &[
        ("const p = document.querySelector('p'), e = new Event('old', {cancelable:true});
          let seen = '';
          p.addEventListener('again', () => seen += 'p');
          document.body.addEventListener('again', () => seen += 'b');
          for (const bubbles of [false, true]) {
            e.preventDefault();
            e.stopImmediatePropagation();
            e.initEvent('again', bubbles, true);
            seen += [e.cancelBubble, e.defaultPrevented, e.target === null].join();
            p.dispatchEvent(e);
          }
          seen", "false,false,truepfalse,false,truepb"),
    ]);
}

#[test]
fn character_data_preserves_utf16_edits() {
    let (mut js, _) = page(HTML);
    check(&mut js, &[
        (r#"for (const n of [document.createTextNode('😀!'), document.createComment('😀!')]) {
              n.insertData(1, 'x');
              if (n.data !== '\ud83dx\ude00!' || n.nodeValue !== n.data || n.textContent !== n.data)
                throw Error('insert split');
              n.deleteData(1, 1);
              if (n.data !== '😀!') throw Error('delete join');
              n.replaceData(1, 1, '\ude01');
              if (n.data !== '😁!') throw Error('replace join');
              n.deleteData(0, 1);
              if (n.data !== '\ude01!') throw Error('delete split');
              n.insertData(0, '\ud83d');
              if (n.data !== '😁!') throw Error('insert join');
            } true"#, "true"),
    ]);
}

#[test]
fn character_data_distinguishes_lone_units_from_replacement_characters() {
    let (mut js, _) = page(HTML);
    check(&mut js, &[
        (r#"const p = document.createElement('p'), t = document.createTextNode('\ud800');
            p.append(t);
            t.data === '\ud800' && p.textContent === '\ud800' && t.cloneNode().data === t.data"#, "true"),
        (r#"t.data = '\ufffd'; t.data === '\ufffd' && p.textContent === '\ufffd'"#, "true"),
        (r#"t.nodeValue = '\ud83d'; t.appendData('\ude00'); t.data === '😀'"#, "true"),
        (r#"const u = t.splitText(1);
            t.data === '\ud83d' && u.data === '\ude00' && p.textContent === '😀'"#, "true"),
        (r#"const r = document.createRange();
            r.selectNodeContents(p);
            const joined = String(r);
            r.setEnd(t, 1);
            joined === '😀' && String(r) === '\ud83d'"#, "true"),
        (r#"p.normalize(); p.firstChild.data === '😀' && p.childNodes.length === 1"#, "true"),
    ]);
}

#[test]
fn character_data_observer_keeps_the_original_units() {
    let (mut js, _) = page(HTML);
    check(&mut js, &[
        (r#"const t = document.createTextNode('😀'), o = new MutationObserver(() => {});
            o.observe(t, {characterDataOldValue: true});
            t.deleteData(1, 1);
            t.appendData('\ude01');
            const records = o.takeRecords();
            records.length === 2 && records[0].oldValue === '😀' &&
              records[1].oldValue === '\ud83d' && t.data === '😁'"#, "true"),
    ]);
}

#[test]
fn webtext_inert_documents_ignore_text_content_after_conversion() {
    let (mut js, _) = page(HTML);
    check(&mut js, &[(r#"(() => {
        const impl = document.implementation;
        return [impl.createDocument('', 'root'), impl.createHTMLDocument('title'),
                new DOMParser().parseFromString('<p>data</p>', 'text/html')].every(doc => {
            const root = doc.documentElement, before = root.textContent;
            let calls = 0;
            if (doc.textContent !== null) return false;
            doc.textContent = { toString() { calls++; return 'replacement'; } };
            return calls === 1 && doc.textContent === null &&
                doc.documentElement === root && root.textContent === before;
        });
    })()"#, "true")]);
}
