//! Shadow trees, slots, retargeted events and custom elements.
#[macro_use]
mod common;
use std::cell::RefCell;
use std::rc::Rc;
use std::time::Duration;

use common::*;
use lean_js::{DomView, JsConfig, JsHost, JsRuntime, LogLevel, ShadowChange};

/// An open shadow root on `#h`, with two slots.
const PAGE: &str = "<div id=h><p id=a>A</p><b id=b slot=x>B</b>text</div><i id=out></i>";
const SETUP: &str = "var $ = (id) => document.getElementById(id); var h = $('h'); var r = h.attachShadow({ mode: 'open' }); r.innerHTML = '<main id=m><slot id=s1></slot><slot id=s2 name=x>fallback</slot></main><em id=e>E</em>'; var ids = (list) => [...list].map((n) => n.id ?? n.data).join()";

fn setup() -> (JsRuntime, TestHost) {
    let (mut js, host) = page(PAGE);
    assert!(js.uses_snapshot());
    run(&mut js, SETUP);
    (js, host)
}

#[test]
fn shadow_roots() {
    let (mut js, host) = setup();
    check(
        &mut js,
        &[
            ("h.shadowRoot === r && r.host === h && r instanceof ShadowRoot && r instanceof DocumentFragment", "true"),
            ("[r.mode, r.delegatesFocus, r.slotAssignment, r.clonable, r.serializable, r.nodeType, r.nodeName, String(r)].join()", "open,false,named,false,false,11,#document-fragment,[object ShadowRoot]"),
            ("r.parentNode === null && r.firstChild.parentNode === r && r.ownerDocument === document", "true"),
            // Neither tree knows of the other.
            ("document.getElementById('e') + ',' + document.querySelectorAll('em, slot').length + ',' + h.children.length", "null,0,2"),
            ("r.getElementById('e').textContent + r.querySelector('#m > slot').id + r.querySelectorAll('*').length", "Es14"),
            ("r.getElementById('a') + ',' + r.querySelector('p')", "null,null"),
            ("$('h').contains(r.getElementById('e')) + ',' + r.contains(r.getElementById('e'))", "false,true"),
            ("var e = r.getElementById('e'); [e.isConnected, r.isConnected, e.closest('div'), e.getRootNode() === r, e.getRootNode({ composed: true }) === document].join()", "true,true,,true,true"),
            ("h.remove(); [e.isConnected, e.getRootNode({ composed: true }) === h].join()", "false,true"),
            ("document.body.append(h); [e.isConnected, r.isConnected].join()", "true,true"),
            ("h.innerHTML.includes('main') + h.outerHTML.slice(0, 12)", "false<div id=\"h\">"),
            ("r.innerHTML = '<p>x</p>'; e.isConnected + r.innerHTML", "false<p>x</p>"),
            // Ids are those of the document's own tree.
            ("r.innerHTML = '<u id=n></u>'; const was = $('n'); const u = r.firstChild; document.body.append(u); const is = $('n') === u; r.append(u); u.id = 'k'; const no = $('k'); $('out').id = 'k'; [was, is, no, $('n'), $('k').localName].join()", ",true,,,i"),
            ("try { h.attachShadow({ mode: 'open' }) } catch (e) { e.name }", "NotSupportedError"),
            ("try { document.createElement('input').attachShadow({ mode: 'open' }) } catch (e) { e.name }", "NotSupportedError"),
            ("try { document.createElement('div').attachShadow({}) } catch (e) { e.name }", "TypeError"),
            ("try { r.cloneNode(true) } catch (e) { e.name + e.message }", "NotSupportedErrorshadow roots cannot be cloned"),
            ("try { document.adoptNode(r) } catch (e) { e.name }", "HierarchyRequestError"),
            ("try { r.append(h) } catch (e) { e.name }", "HierarchyRequestError"),
            ("try { new ShadowRoot() } catch (e) { e.name }", "TypeError"),
            ("var c = document.createElement('div'); var cr = c.attachShadow({ mode: 'closed' }); cr.innerHTML = '<a></a>'; [c.shadowRoot, cr.mode, cr.host === c].join()", ",closed,true"),
        ],
    );
    assert!(host.0.borrow().errors.is_empty());
}

#[test]
fn slots() {
    let (mut js, _) = setup();
    check(
        &mut js,
        &[
            ("var s1 = r.getElementById('s1'), s2 = r.getElementById('s2'); ids(s1.assignedNodes()) + '|' + ids(s1.assignedElements()) + '|' + ids(s2.assignedNodes())", "a,text|a|b"),
            ("$('a').assignedSlot === s1 && $('b').assignedSlot === s2 && h.lastChild.assignedSlot === s1", "true"),
            ("$('b').slot = ''; ids(s2.assignedNodes()) + '|' + ids(s2.assignedNodes({ flatten: true })) + '|' + ids(s1.assignedElements())", "|fallback|a,b"),
            // Changes since the last task are told once, and not to the outside.
            ("var seen = []; for (const s of [s1, s2]) s.addEventListener('slotchange', (e) => seen.push(s.id + e.bubbles + e.composed)); r.onslotchange = (e) => seen.push('root'); document.addEventListener('slotchange', () => seen.push('document')); 0", "0"),
            ("var first = seen.join(); seen = []; h.append(document.createElement('hr')); $('a').slot = 'x'; seen.length", "0"),
            ("first + '|' + seen.join()", "|s1truefalse,root,s2truefalse,root"),
            ("seen = []; Promise.resolve().then(() => seen.push('micro')); h.querySelector('hr').remove(); 0", "0"),
            ("seen.join()", "micro,s1truefalse,root"),
            ("const m = document.createElement('div'); const mr = m.attachShadow({ mode: 'open', slotAssignment: 'manual' }); mr.innerHTML = '<slot></slot><slot></slot>'; m.innerHTML = '<i id=i1></i><i id=i2></i>'; const [m1, m2] = mr.children; m1.assign(m.lastChild, m.firstChild); const one = ids(m1.assignedNodes()); m2.assign(m.firstChild); [mr.slotAssignment, one, ids(m1.assignedNodes()), ids(m2.assignedNodes())].join('|')", "manual|i2,i1|i2|i1"),
            ("try { m1.assign(document) } catch (e) { e.name }", "TypeError"),
        ],
    );
}

#[test]
fn events_are_retargeted() {
    let (mut js, _) = setup();
    run(
        &mut js,
        "var e = r.getElementById('e'), main = r.getElementById('m'), log = [];
         var label = (x) => x === window ? 'window' : x === document ? 'document' : x === r ? 'root' : x?.id || x?.localName || String(x);
         var listen = (x) => { for (const c of [true, false]) x.addEventListener('t', (ev) => log.push([label(x), label(ev.target), ev.eventPhase, c ? 'c' : 'b'].join(':')), c); };
         [window, document, document.body, h, r, main, e, r.getElementById('s1'), document.getElementById('a')].forEach(listen);
         var fire = (x, init) => { log = []; const ev = new MouseEvent('t', init); x.dispatchEvent(ev); after = label(ev.target); return log.join(' ') }; var after;",
    );
    check(
        &mut js,
        &[
            ("fire(e, { bubbles: true, composed: true })", "window:h:1:c document:h:1:c body:h:1:c h:h:2:c root:e:1:c e:e:2:c e:e:2:b root:e:3:b h:h:2:b body:h:3:b document:h:3:b window:h:3:b"),
            ("after", "h"),
            ("fire(e, { bubbles: true })", "root:e:1:c e:e:2:c e:e:2:b root:e:3:b"),
            ("after", "null"),
            // At the host, which is a target, even one that does not bubble.
            ("fire(e, { composed: true })", "window:h:1:c document:h:1:c body:h:1:c h:h:2:c root:e:1:c e:e:2:c e:e:2:b h:h:2:b"),
            // Of a slotted node, through its slot.
            ("fire(document.getElementById('a'), { bubbles: true })", "window:a:1:c document:a:1:c body:a:1:c h:a:1:c root:a:1:c m:a:1:c s1:a:1:c a:a:2:c a:a:2:b s1:a:3:b m:a:3:b root:a:3:b h:a:3:b body:a:3:b document:a:3:b window:a:3:b"),
            // Between two nodes of the tree, nobody outside hears of it.
            ("fire(e, { bubbles: true, composed: true, relatedTarget: main })", "root:e:1:c e:e:2:c e:e:2:b root:e:3:b"),
            ("var rel = []; for (const x of [r, h]) x.addEventListener('t', (ev) => rel.push(label(ev.relatedTarget))); fire(e, { bubbles: true, composed: true, relatedTarget: document.getElementById('out') }); rel.join()", "out,out"),
            ("rel = []; fire(document.getElementById('out'), { bubbles: true, relatedTarget: e }); document.getElementById('out').addEventListener('t', (ev) => rel.push(label(ev.relatedTarget)), { once: true }); fire(document.getElementById('out'), { bubbles: true, relatedTarget: e }); rel.join()", "h"),
            // An unrelated event is as always.
            ("fire(document.body, { bubbles: true })", "window:body:1:c document:body:1:c body:body:2:c body:body:2:b document:body:3:b window:body:3:b"),
            ("log = []; let n = 0; r.addEventListener('stop', (ev) => ev.stopPropagation()); h.addEventListener('stop', () => n++); e.dispatchEvent(new Event('stop', { bubbles: true, composed: true })); n", "0"),
        ],
    );
}

#[test]
fn composed_path() {
    let (mut js, _) = page("<section><div id=h></div></section>");
    run(
        &mut js,
        "var h = document.getElementById('h'), label = (x) => x === window ? 'window' : x === document ? 'document' : x.id || x.localName || x.mode;
         var path = (at, target, type = 't') => { let p; at.addEventListener(type, (e) => { p = e.composedPath() }, { once: true }); target.dispatchEvent(new Event(type, { bubbles: true, composed: true })); return p?.map(label).join() }",
    );
    // Nodes without listeners are in it as well.
    assert_eq!(
        run(&mut js, "path(document, h)"),
        "h,section,body,html,document,window"
    );
    run(
        &mut js,
        "var r = h.attachShadow({ mode: 'open' }); r.innerHTML = '<p id=p><span id=c></span></p>'; var c = r.getElementById('c'); var cr = c.attachShadow({ mode: 'closed' }); cr.innerHTML = '<a><b id=in></b></a>'; var inner = cr.getElementById('in')",
    );
    let open = "c,p,open,h,section,body,html,document,window";
    check(
        &mut js,
        &[
            ("path(window, c)", open),
            ("path(window, inner)", open),
            ("path(c, inner)", open),
            ("path(cr, inner)", &format!("in,a,closed,{open}")),
            (
                "const e = new Event('x'); h.dispatchEvent(e); e.composedPath().length",
                "0",
            ),
            (
                "const t = new EventTarget(); path(t, t, 'q') === undefined",
                "false",
            ),
        ],
    );
}

#[test]
fn focus() {
    let (mut js, _) = setup();
    run(
        &mut js,
        "r.innerHTML = '<input id=i1><input id=i2>'; var [i1, i2] = r.children, log = []; h.addEventListener('focusin', (e) => log.push('in:' + e.target.id)); document.addEventListener('focusin', (e) => log.push('doc:' + e.target.id))",
    );
    check(
        &mut js,
        &[
            ("i1.focus(); [document.activeElement.id, r.activeElement.id, log.join()].join('|')", "h|i1|in:h,doc:h"),
            // Seen from outside, nothing has moved.
            ("log = []; i2.focus(); [document.activeElement.id, r.activeElement.id].join('|')", "h|i2"),
            ("i2.blur(); [document.activeElement.localName, r.activeElement].join('|')", "body|"),
            ("const d = document.body.appendChild(document.createElement('div')); const dr = d.attachShadow({ mode: 'open', delegatesFocus: true }); dr.innerHTML = '<p></p><button></button>'; d.focus(); [document.activeElement === d, dr.activeElement.localName].join()", "true,button"),
        ],
    );
}

#[test]
fn markup_with_shadow_roots() {
    let (mut js, _) = setup();
    let html = "<div id=q><template shadowrootmode=open shadowrootclonable shadowrootserializable><b>in</b><slot></slot></template>light</div>";
    run(&mut js, &format!("var html = '{html}'"));
    check(
        &mut js,
        &[
            // Only where it is asked for.
            ("var o = $('out'); o.innerHTML = html; o.firstChild.shadowRoot + ',' + o.querySelectorAll('template').length", "null,1"),
            ("o.setHTMLUnsafe(html); var q = o.firstChild; [q.shadowRoot.innerHTML, q.innerHTML, q.shadowRoot.isConnected, q.shadowRoot.serializable].join('|')", "<b>in</b><slot></slot>|light|true|true"),
            ("o.getHTML() + '|' + o.getHTML({ serializableShadowRoots: true })", "<div id=\"q\">light</div>|<div id=\"q\"><template shadowrootmode=\"open\" shadowrootserializable=\"\" shadowrootclonable=\"\"><b>in</b><slot></slot></template>light</div>"),
            ("h.getHTML({ shadowRoots: [r] }).startsWith('<template shadowrootmode=\"open\"><main')", "true"),
            ("r.getHTML().slice(0, 6)", "<main "),
            // Copies get their own if it is clonable.
            ("var k = q.cloneNode(true); [k.shadowRoot !== q.shadowRoot, k.shadowRoot.innerHTML, k.shadowRoot.host === k, q.cloneNode().shadowRoot.innerHTML, h.cloneNode(true).shadowRoot].join('|')", "true|<b>in</b><slot></slot>|true|<b>in</b><slot></slot>|"),
            // A declarative one can be taken over, once.
            ("const old = q.shadowRoot; const now = q.attachShadow({ mode: 'open' }); let twice; try { q.attachShadow({ mode: 'open' }) } catch (e) { twice = e.name } [now === old, now.childNodes.length, twice].join()", "true,0,NotSupportedError"),
            ("const d = Document.parseHTMLUnsafe(html); d.querySelector('div').shadowRoot.innerHTML", "<b>in</b><slot></slot>"),
            ("new DOMParser().parseFromString(html, 'text/html').querySelector('div').shadowRoot", "null"),
            ("r.setHTMLUnsafe(html); r.firstChild.shadowRoot.host.getRootNode() === r", "true"),
        ],
    );
}

#[test]
fn observers_stay_in_their_tree() {
    let (mut js, _) = setup();
    run(&mut js, "var out = [], inn = []; new MutationObserver((l) => out.push(...l)).observe(document, { subtree: true, childList: true, attributes: true, characterData: true }); new MutationObserver((l) => inn.push(...l)).observe(r, { subtree: true, childList: true, attributes: true })");
    run(
        &mut js,
        "r.getElementById('e').title = 'x'; r.append('y'); r.getElementById('m').firstChild.remove()",
    );
    assert_eq!(
        run(&mut js, "out.length + ',' + inn.map((r) => r.type).join()"),
        "0,attributes,childList,childList"
    );
}

const ELEMENTS: &str = "var log = []; var make = (name, extra = {}, statics = {}) => { class X extends HTMLElement { constructor() { super(); log.push(name + ' made'); } connectedCallback() { log.push(name + ' in'); } disconnectedCallback() { log.push(name + ' out'); } adoptedCallback(a, b) { log.push(name + ' adopted ' + (a === document) + (b === document)); } attributeChangedCallback(...a) { log.push(name + ' ' + a.slice(0, 3).join(':')); } static observedAttributes = ['a']; } Object.assign(X.prototype, extra); Object.assign(X, statics); customElements.define(name, X); return X }; var take = () => { const l = log.join(' | '); log = []; return l }";

#[test]
fn custom_elements() {
    let (mut js, host) = page("<x-a id=one a=1><x-b></x-b></x-a><p></p>");
    run(&mut js, ELEMENTS);
    check(
        &mut js,
        &[
            ("var pa = document.querySelector('p'); [pa.matches(':defined'), document.querySelector('x-a').matches(':defined'), document.querySelectorAll(':not(:defined)').length].join()", "true,false,2"),
            // Elements of the parser are upgraded where they are.
            ("var A = make('x-a'); take()", "x-a made | x-a a:<null>:1 | x-a in".replace("<null>", "").as_str()),
            ("var one = document.getElementById('one'); [one instanceof A, one.matches(':defined'), document.querySelectorAll(':not(:defined)').length].join()", "true,true,1"),
            ("one.setAttribute('a', 2); one.setAttribute('b', 2); one.removeAttribute('a'); take()", "x-a a:1:2 | x-a a:2:"),
            ("pa.append(one); take()", "x-a out | x-a in"),
            ("one.remove(); one.remove(); take()", "x-a out"),
            // In a shadow tree as well, whether it is there before or after.
            ("make('x-b'); take()", ""),
            ("var h = document.createElement('div'), r = h.attachShadow({ mode: 'open' }); r.innerHTML = '<x-b></x-b>'; take()", ""),
            ("document.body.append(h); take()", "x-b made | x-b in"),
            ("h.remove(); take()", "x-b out"),
            ("document.body.append(h); r.innerHTML = '<i><x-b></x-b></i>'; take()", "x-b in | x-b out | x-b made | x-b in"),
            ("r.append(document.createElement('x-late')); make('x-late'); take()", "x-late made | x-late in"),
            // Callbacks that change the tree hear of it in order.
            ("make('x-c', { connectedCallback() { log.push('c in'); if (!this.once) { this.once = true; this.remove(); document.body.append(this); } } }); document.body.append(document.createElement('x-c')); take()", "x-c made | c in | x-c out | c in"),
            ("const box = document.createElement('div'); box.append(document.createElement('x-a'), document.createElement('x-a')); document.body.append(box); take(); const [a1, a2] = box.children; a1.disconnectedCallback; A.prototype.first = 1; box.replaceChildren(); take()", "x-a out | x-a out"),
            // Copies are upgraded at once, those of templates only on insertion.
            ("document.createElement('x-a').cloneNode(); take()", "x-a made | x-a made"),
            ("const t = document.createElement('template'); t.innerHTML = '<x-a></x-a>'; const copy = t.content.cloneNode(true); const none = take(); document.importNode(t.content, true); none + '|' + take()", "|x-a made"),
            ("const un = document.createElement('div'); un.innerHTML = '<x-a></x-a>'; const before = take(); customElements.upgrade(un); before + '|' + take()", "|x-a made"),
            ("const other = new DOMParser().parseFromString('<p>', 'text/html'); const moved = document.createElement('x-a'); take(); other.adoptNode(moved); take()", "x-a adopted truefalse"),
            ("[customElements.get('x-a') === A, customElements.get('no-ne'), customElements.getName(A)].join()", "true,,x-a"),
            ("['X-A', 'xa', 'font-face', 'x-a'].map((n) => { try { customElements.define(n, class extends HTMLElement {}); return 'ok' } catch (e) { return e.name } }).join()", "SyntaxError,SyntaxError,SyntaxError,NotSupportedError"),
            ("try { customElements.define('x-z', A) } catch (e) { e.name }", "NotSupportedError"),
            ("try { customElements.define('x-y', class extends HTMLElement { static disabledFeatures = ['shadow', 'internals'] }); const y = document.createElement('x-y'); [() => y.attachShadow({ mode: 'open' }), () => y.attachInternals(), () => document.body.attachInternals()].map((f) => { try { f() } catch (e) { return e.name } }).join() } catch (e) { e }", "NotSupportedError,NotSupportedError,NotSupportedError"),
            ("var when = []; customElements.whenDefined('x-w').then((c) => when.push(c.name)); customElements.whenDefined('nope').catch((e) => when.push(e.name)); customElements.whenDefined('x-a').then((c) => when.push(c === A)); 0", "0"),
            ("make('x-w'); 0", "0"),
            ("when.join()", "SyntaxError,true,X"),
        ],
    );
    assert!(
        host.0.borrow().errors.is_empty(),
        "{:?}",
        host.0.borrow().errors
    );
}

#[test]
fn the_parser_makes_custom_elements() {
    let (mut js, _) = page("");
    run(&mut js, ELEMENTS);
    run(&mut js, "make('x-a')");
    let options = lean_dom::ParseOptions {
        scripting: true,
        ..Default::default()
    };
    let mut parser = lean_dom::HtmlParser::new(&options, &Default::default());
    parser.allow_shadow_roots(true);
    js.begin_parsing();
    let mut feed = |js: &mut JsRuntime, html: &str| {
        parser.push(html.as_bytes());
        js.run_parser(|doc| {
            std::mem::swap(parser.document_mut(), doc);
            parser.run(None);
            std::mem::swap(parser.document_mut(), doc);
        });
    };
    let lead = format!("<!--{}-->", " ".repeat(1100));
    // The first makes a new document.
    feed(&mut js, &format!("{lead}<body><div id=h>"));
    feed(&mut js, "<template shadowrootmode=open><x-a a=1>");
    feed(&mut js, "</x-a><x-a></x-a></template><x-a></x-a></div><p>");
    assert_eq!(
        run(&mut js, "take()"),
        "x-a made | x-a a::1 | x-a in | x-a made | x-a in | x-a made | x-a in"
    );
    assert_eq!(
        run(&mut js, "const r = h.shadowRoot; [r.children.length, r.lastChild.isConnected, h.querySelectorAll('x-a').length, r.querySelector('[a]').getRootNode() === r].join()"),
        "2,true,1,true"
    );
    js.end_parsing();
}

#[test]
fn internals_and_forms() {
    let (mut js, _) = page("<form id=f><input name=i value=1><x-f name=x id=x></x-f></form><label for=x>L</label><form id=g></form>");
    run(&mut js, "var log = []; class F extends HTMLElement { static formAssociated = true; constructor() { super(); this.n = this.attachInternals(); } formAssociatedCallback(f) { log.push('form ' + f?.id) } formDisabledCallback(d) { log.push('disabled ' + d) } formResetCallback() { log.push('reset') } } customElements.define('x-f', F)");
    check(
        &mut js,
        &[
            ("[log.join(), x.n.form === f, x.n.labels.length, f.elements.length].join('|')", "form f|true|1|2"),
            ("x.n.setFormValue('v'); [...new FormData(f)].map((p) => p.join('=')).join('&')", "i=1&x=v"),
            ("const d = new FormData(); d.append('p', 1); d.append('q', 2); x.n.setFormValue(d); [...new FormData(f)].map((p) => p.join('=')).join('&')", "i=1&p=1&q=2"),
            ("log = []; x.toggleAttribute('disabled'); x.setAttribute('disabled', 'x'); x.removeAttribute('disabled'); f.reset(); g.append(x); log.join()", "disabled true,disabled false,reset,form g"),
            ("let bad = 0; x.oninvalid = () => bad++; x.n.setValidity({ customError: true }, 'no'); [x.n.checkValidity(), x.n.validationMessage, x.n.validity.customError, bad, (x.n.setValidity({}), x.n.checkValidity())].join()", "false,no,true,1,true"),
            ("try { x.n.setValidity({ badInput: true }) } catch (e) { e.name }", "TypeError"),
            ("try { x.attachInternals() } catch (e) { e.name }", "NotSupportedError"),
            ("customElements.define('x-n', class extends HTMLElement { constructor() { super(); this.n = this.attachInternals(); this.attachShadow({ mode: 'closed' }); } }); const n = document.createElement('x-n'); let err; try { n.n.setFormValue(1) } catch (e) { err = e.name } [n.shadowRoot, n.n.shadowRoot.mode, err].join()", ",closed,NotSupportedError"),
        ],
    );
}

/// A shadow tree lives as long as its host, and the host as long as script
/// holds any node of its shadow tree.
#[test]
fn shadow_trees_are_freed_with_their_host() {
    let (mut js, _) = page("<div id=d></div>");
    let count = |js: &JsRuntime| js.with_document(|d| d.node_count());
    js.collect_garbage();
    let before = count(&js);
    run(&mut js, "for (let i = 0; i < 50; i++) { const h = document.createElement('div'); h.attachShadow({ mode: 'open' }).innerHTML = '<p><b>x</b></p>'; d.append(h); } d.replaceChildren(); 0");
    js.collect_garbage();
    assert_eq!(count(&js), before);
    run(&mut js, "var keep = (() => { const h = document.createElement('div'); h.title = 'mine'; h.attachShadow({ mode: 'open' }).innerHTML = '<p><b>x</b></p>'; return h.shadowRoot.querySelector('b') })()");
    js.collect_garbage();
    assert_eq!(
        run(
            &mut js,
            "keep.getRootNode().host.title + keep.parentNode.localName"
        ),
        "minep"
    );
    run(&mut js, "keep = null");
    js.collect_garbage();
    assert_eq!(count(&js), before);
    // Declarative content that script throws away.
    run(&mut js, "d.setHTMLUnsafe('<div><template shadowrootmode=open><p>1</p></template></div>'); d.firstChild.attachShadow({ mode: 'open' }); d.replaceChildren(); 0");
    js.collect_garbage();
    assert_eq!(count(&js), before);
}

#[test]
fn scripts_and_sheets_in_shadow_trees() {
    let (mut js, _) = setup();
    run(&mut js, "var ran = 0, loaded = 0; var s = document.createElement('script'); s.textContent = 'ran++; cs = document.currentScript'; var cs = 0; r.append(s); var l = document.createElement('link'); l.rel = 'stylesheet'; l.href = 'x.css'; l.onload = () => loaded++; r.append(l)");
    js.run_until_idle(Duration::from_secs(1));
    assert_eq!(run(&mut js, "ran + ',' + loaded"), "1,1");
    assert!(js.take_resource_requests().is_empty());
}

#[derive(Clone, Default)]
struct Styler(Rc<RefCell<Vec<Vec<(u32, String)>>>>);
impl JsHost for Styler {
    no_trusted_types!();
    fn log(&mut self, _: LogLevel, message: &str) {
        panic!("{message}");
    }
    fn styles_shadow_trees(&mut self) -> bool {
        true
    }
    fn layout_rect(&mut self, view: &DomView, node: lean_dom::NodeId) -> Option<[f64; 4]> {
        let root = view.document.shadow_root(node)?;
        let sheets = view.adopted_sheets(root);
        let sheets = sheets.map(|(id, text)| (id, text.to_owned())).collect();
        self.0.borrow_mut().push(sheets);
        None
    }
}

#[test]
fn a_host_that_styles_shadow_trees() {
    let host = Styler::default();
    let doc = lean_dom::parse_html(PAGE.as_bytes(), None);
    let mut js = JsRuntime::new(
        JsConfig::default(),
        Box::new(host.clone()),
        doc,
        "https://a.b/",
    )
    .unwrap();
    run(&mut js, SETUP);
    let mut sheets = |source: &str| {
        let result = run(&mut js, &format!("{source}; h.getBoundingClientRect(); 0"));
        assert_eq!(result, "0");
        let last = host.0.borrow_mut().pop().unwrap();
        last.into_iter()
            .map(|s| format!("{}{}", s.0, s.1))
            .collect::<Vec<_>>()
            .join("|")
    };
    assert_eq!(sheets(""), "");
    assert_eq!(sheets("var s = new CSSStyleSheet(), t = new CSSStyleSheet(); s.replaceSync('a{}'); r.adoptedStyleSheets = [s]"), "1a{}");
    assert_eq!(sheets("r.adoptedStyleSheets.push(t)"), "1a{}|2");
    assert_eq!(sheets("t.replaceSync('b{}')"), "1a{}|2b{}");
    assert_eq!(sheets("r.adoptedStyleSheets = [t, s, t]"), "2b{}|1a{}|2b{}");
    assert_eq!(
        sheets("r.adoptedStyleSheets.length = 0; s.replaceSync('c{}')"),
        ""
    );
    assert_eq!(sheets("r.adoptedStyleSheets = [s]"), "1c{}");
    run(&mut js, "r.append(Object.assign(document.createElement('link'), { rel: 'stylesheet', href: 'x.css' }))");
    assert_eq!(js.take_resource_requests().len(), 1);
    let before = js.with_view(|v| (v.definitions(), v.is_defined(v.document.root())));
    run(
        &mut js,
        "customElements.define('x-y', class extends HTMLElement {})",
    );
    assert_eq!(before, (0, true));
    assert_eq!(js.with_view(|v| v.definitions()), 1);
    // The light children stay as they are.
    js.hide_unslotted();
    assert_eq!(run(&mut js, "h.innerHTML.includes('display')"), "false");
}

#[test]
fn changes_that_restyle_shadow_trees() {
    let doc = lean_dom::parse_html(PAGE.as_bytes(), None);
    let mut js = JsRuntime::new(
        JsConfig::default(),
        Box::new(Styler::default()),
        doc,
        "https://a.b/",
    )
    .unwrap();
    let mut at = js.with_view(|v| v.version);
    let mut news = |source: &str| {
        run(&mut js, source);
        js.with_view(|v| {
            let name = |n| v.document.id(n).map_or("?", |id| v.document.atom_str(id));
            let all = v.shadow_changes_since(at).unwrap();
            let list: Vec<String> = all
                .map(|c| match c {
                    ShadowChange::Attached { host, .. } => format!("root of {}", name(*host)),
                    ShadowChange::SlotChanged { slot } => format!("slot {}", name(*slot)),
                    ShadowChange::Defined { name } => v.document.atom_str(*name).to_owned(),
                    ShadowChange::Adopted { root } => {
                        format!("sheets {}", v.adopted_sheets(*root).count())
                    }
                    ShadowChange::SheetText { sheet } => format!("text {sheet}"),
                    _ => unreachable!(),
                })
                .collect();
            assert_eq!(v.shadow_changes_since(v.version).unwrap().len(), 0);
            at = v.version;
            list.join(", ")
        })
    };
    assert_eq!(news("var slots = 0; 0"), "");
    assert_eq!(news(SETUP), "root of h, slot s1, slot s2");
    assert_eq!(news("$('a').slot = 'x'"), "slot s1, slot s2");
    // The same slots again, though script has not heard of them yet.
    assert_eq!(
        news("r.addEventListener('slotchange', () => slots++); $('a').slot = ''; h.offsetWidth; $('a').slot = 'x'"),
        "slot s2, slot s1, slot s1, slot s2"
    );
    assert_eq!(news("if (slots !== 2) throw slots"), "");
    assert_eq!(
        news("customElements.define('x-y', class extends HTMLElement {})"),
        "x-y"
    );
    assert_eq!(news("var s = new CSSStyleSheet(); s.replaceSync('a{}')"), "");
    assert_eq!(news("r.adoptedStyleSheets = [s]"), "sheets 1");
    assert_eq!(news("s.replaceSync('b{}')"), "text 1");
    assert_eq!(news("h.title = 'x'"), "");
}

fn check_form_trees(expression: &str, expected: &str) {
    for mode in ["open", "closed"] {
        let (mut js, _) = page("<form id=f><div id=host></div></form>");
        run(
            &mut js,
            &format!(
                "const root = document.getElementById('host').attachShadow({{mode:'{mode}'}})"
            ),
        );
        run(
            &mut js,
            r#"
            const outer = document.getElementById('f'), resets = [];
            customElements.define('x-probe', class extends HTMLElement {
                static formAssociated = true;
                constructor() { super(); this.i = this.attachInternals(); }
                formResetCallback() { resets.push(this.getAttribute('name')); }
            });
            function field(parent, name, named) {
                const x = document.createElement('x-probe');
                x.setAttribute('name', name);
                if (named) x.setAttribute('form', 'f');
                x.i.setFormValue(name);
                parent.append(x);
                return x;
            }
            field(outer, 'light', false);
            field(document.body, 'external', true);
            const probe = field(root, 'shadow', true);
            field(root, 'loose', false);
            const inner = document.createElement('form');
            inner.id = 'f';
            function values(form) { return [...new FormData(form).values()].join(); }
        "#,
        );
        check(&mut js, &[(expression, expected)]);
    }
}

#[test]
fn form_trees_keep_values_local() {
    check_form_trees(
        "const unowned = probe.i.form === null; root.append(inner); [unowned, probe.i.form === inner, outer.elements.length, values(outer), inner.elements.length, values(inner)].join('|')",
        "true|true|2|light,external|1|shadow",
    );
}

#[test]
fn form_trees_keep_reset_local() {
    check_form_trees(
        "outer.reset(); resets.push('/'); root.append(inner); inner.reset(); resets.join()",
        "light,external,/,shadow",
    );
}

#[test]
fn reset_keeps_the_original_controls_when_form_ownership_changes() {
    let (mut js, _) = page("<form id=f></form><form id=g></form>");
    run(
        &mut js,
        r#"
        const f = document.getElementById('f'), g = document.getElementById('g'), log = [];
        customElements.define('x-probe', class extends HTMLElement {
            static formAssociated = true;
            formResetCallback() {
                log.push(this.id);
                if (this.id === 'a') {
                    document.getElementById('b').setAttribute('form', 'g');
                    document.getElementById('c').setAttribute('form', 'f');
                }
            }
        });
        f.innerHTML = '<x-probe id=a></x-probe><x-probe id=b></x-probe>';
        g.innerHTML = '<x-probe id=c></x-probe>';
        "#,
    );
    check(
        &mut js,
        &[(
            "f.reset(); log.push('/'); g.reset(); log.push('/'); f.reset(); log.join()",
            "a,b,/,b,/,a,c",
        )],
    );
}

#[test]
fn custom_form_data_keeps_the_pairs_present_before_append() {
    let (mut js, _) = page("<form id=f></form>");
    run(
        &mut js,
        r#"
        const f = document.getElementById('f'), src = new FormData();
        src.append('a', '1');
        customElements.define('x-probe', class extends HTMLElement {
            static formAssociated = true;
            constructor() {
                super();
                this.attachInternals().setFormValue(src);
            }
        });
        f.append(document.createElement('x-probe'));
        class Capture extends FormData {
            append(k, v) {
                super.append(k, v);
                if (k === 'a') src.append('b', '2');
            }
        }
        "#,
    );
    check(
        &mut js,
        &[
            ("[...new Capture(f).keys()].join()", "a"),
            ("[...src.keys()].join()", "a,b"),
        ],
    );
}
