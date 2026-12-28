//! Elements of HTML that a page extends, and the smaller interfaces around them.

mod common;

use common::{check, page};

#[test]
fn customized_built_in_elements() {
    let (mut js, _) = page("<p is=x-p a=1>one</p><p>two</p><x-p></x-p>");
    check(
        &mut js,
        &[
            ("log = []; class P extends HTMLParagraphElement { constructor() { super(); log.push('made'); } connectedCallback() { log.push('in'); } disconnectedCallback() { log.push('out'); } attributeChangedCallback(n, o, v) { log.push(n + v); } static observedAttributes = ['a']; } customElements.define('x-p', P, { extends: 'p' }); log.join()", "made,a1,in"),
            ("const [a, b] = document.querySelectorAll('p'); [a instanceof P, b instanceof P, document.querySelector('x-p') instanceof P, a.matches(':defined')].join()", "true,false,false,true"),
            ("log = []; const p = new P(); [p.localName, p instanceof P, log].join()", "p,true,made"),
            ("log = []; const q = document.createElement('p', { is: 'x-p' }); document.body.append(q); q.setAttribute('a', 2); q.remove(); [q instanceof P, log].join()", "true,made,in,a2,out"),
            ("[document.createElement('div', { is: 'x-p' }) instanceof P, document.createElement('x-p') instanceof P, document.createElementNS('http://www.w3.org/1999/xhtml', 'p', { is: 'x-p' }) instanceof P].join()", "false,false,true"),
            ("log = []; document.body.innerHTML = '<p is=x-p><p is=x-q>'; [log, document.body.lastChild.matches(':defined')].join()", "out,made,in,false"),
            ("const tries = [() => customElements.define('y-a', class {}, { extends: 'y-b' }), () => customElements.define('y-c', class {}, { extends: 'unheard' }), () => new HTMLParagraphElement(), () => { class D extends HTMLDivElement {} customElements.define('y-d', D, { extends: 'p' }); new D(); }]; tries.map((f) => { try { f(); return 'none' } catch (e) { return e.name } }).join()", "NotSupportedError,NotSupportedError,TypeError,TypeError"),
            // Those with a name of their own are as before.
            ("class E extends HTMLElement {} customElements.define('x-e', E); [new E().localName, document.createElement('x-e') instanceof E, document.createElementNS('http://www.w3.org/1999/xhtml', 'x-e') instanceof E].join()", "x-e,true,true"),
            ("[document.customElementRegistry === customElements, document.body.customElementRegistry === customElements, new Document().customElementRegistry].join()", "true,true,"),
            ("const i = new E().attachInternals(); const was = i.ariaLabel; i.ariaLabel = 'x'; [was === null, i.ariaLabel, i.role === null].join()", "true,x,true"),
        ],
    );
}

#[test]
fn what_an_element_is_made_as_stays() {
    let (mut js, _) = page("<p id=a></p><p id=b is=y-p></p><p id=c is=y-p></p><button id=d is=y-b></button>");
    check(
        &mut js,
        &[
            // An attribute that comes later makes nothing of an element, and one that goes takes nothing.
            ("a.setAttribute('is', 'y-p'); b.removeAttribute('is'); const copies = [a, b, c].map((e) => e.cloneNode()); let reads = 0; class P extends HTMLParagraphElement {} customElements.define('y-p', P, { get extends() { return reads++ ? 'div' : 'p' } }); document.body.append(...copies); [reads, [a, b, c, ...copies].map((e) => +(e instanceof P)).join('')].join()", "1,011011"),
            ("a.setAttribute('is', 'y-p'); document.body.append(a); a instanceof P", "false"),
            ("reads = 0; const made = document.createElement('p', { get is() { return reads++ ? 'x' : 'y-p' } }); [reads, made instanceof P, made.hasAttribute('is'), made.cloneNode() instanceof P].join()", "1,true,false,true"),
            // The class is for another element than the definition says.
            ("let failed = ''; onerror = (m) => { failed = m; return true }; class B extends HTMLDivElement { constructor() { super(); this.made = 1 } } customElements.define('y-b', B, { extends: 'button' }); [failed.includes('Illegal constructor'), d.made].join()", "true,"),
            ("['a-:', 'font-face', 'annotation-xml', 'a-b'].map((n) => document.createElement(n).constructor.name).join()", "HTMLElement,HTMLUnknownElement,HTMLUnknownElement,HTMLElement"),
        ],
    );
}

/// Where the class returns another element, that is an error of the page if the
/// element extends one of HTML; for others only the element is not upgraded.
#[test]
fn classes_that_return_another_element() {
    let (mut js, _) = page("");
    check(
        &mut js,
        &[
            ("errors = []; onerror = (m) => { errors.push(m); return true }; class D extends HTMLDivElement { constructor() { return document.createElement('div') } } customElements.define('x-d', D, { extends: 'div' }); const d = document.createElement('div', { is: 'x-d' }); [d.localName, errors.length, errors[0]?.includes('another element')].join()", "div,1,true"),
            ("errors = []; document.createElementNS('http://www.w3.org/1999/xhtml', 'div', { is: 'x-d' }); errors.length", "1"),
            ("errors = []; let again = true; class R extends HTMLElement { constructor() { super(); if (again) { again = false; return new R() } } } customElements.define('x-r', R); document.createElementNS('http://www.w3.org/1999/xhtml', 'x-r'); [again, errors.length].join()", "false,0"),
        ],
    );
}

/// The attribute counts wherever the element is, the last one set.
#[test]
fn handler_attributes_of_any_body() {
    let (mut js, _) = page("<body onload='window.ran = 1' onfocus='window.ran = 2'>");
    let one = |name: &str| format!(
        "e = document.createElement('{name}'); e.setAttribute('onblur', 'return'); const a = typeof e.onblur; e.removeAttribute('onblur'); const b = window.onblur; \
         window.onblur = null; e = document.createElement('{name}'); e.setAttribute('onblur', 'return'); const c = typeof window.onblur, d = window.onblur === e.onblur; \
         nop = () => 0; e.onblur = nop; const g = window.onblur === nop; window.onblur = null; [a, b, c, d, g, e.onblur].join()"
    );
    let in_block = |name: &str| format!("var e, nop; (() => {{ {} }})()", one(name).replace("[a, b", "return [a, b"));
    check(
        &mut js,
        &[
            (&in_block("body"), "function,,function,true,true,"),
            (&in_block("frameset"), "function,,function,true,true,"),
            // Those of the parser stay, and it fires.
            ("window.dispatchEvent(new Event('focus')); ran", "2"),
            ("e = document.createElement('body'); e.setAttribute('onload', 'window.ran = 3'); window.dispatchEvent(new Event('load')); ran", "3"),
            ("document.body.setAttribute('onload', 'window.ran = 4'); window.dispatchEvent(new Event('load')); ran", "4"),
            ("e.removeAttribute('onload'); ran = 0; window.dispatchEvent(new Event('load')); ran", "0"),
            // Neither other elements nor other events, nor a document without a window.
            ("e.setAttribute('onclick', '1'); document.createElement('p').setAttribute('onload', '1'); new DOMParser().parseFromString('<body>', 'text/html').body.setAttribute('onload', '1'); [window.onclick, window.onload].join()", ","),
        ],
    );
}

#[test]
fn handlers_of_the_window_on_body() {
    let (mut js, _) = page("<body>");
    check(
        &mut js,
        &[
            ("const f = () => 0; window.onblur = f; const other = document.createElement('body'); [document.body.onblur === f, other.onblur === f].join()", "true,true"),
            ("other.onpagereveal = f; [window.onpagereveal === f, document.body.onpagereveal === f].join()", "true,true"),
            ("const lost = new DOMParser().parseFromString('', 'text/html').createElement('body'); lost.onblur = () => 1; [lost.onblur, window.onblur === f].join()", ",true"),
            ("document.body.onclick = f; [window.onclick, other.onclick, document.body.onclick === f].join()", ",,true"),
            ("[document.body.onbeforematch, 'onbeforematch' in window].join()", ",true"),
        ],
    );
}

#[test]
fn names_of_marks_and_sheets() {
    let (mut js, _) = page("<style>a { color: red }</style>");
    check(
        &mut js,
        &[
            ("const m = new PerformanceMark('a', { startTime: 3 }); [m instanceof PerformanceMark, m.startTime, performance.getEntriesByName('a').length].join()", "true,3,0"),
            ("performance.mark('toString'); performance.measure('m', 'toString').entryType", "measure"),
            ("[() => performance.mark('navigationStart'), () => performance.measure('x', 'unheard'), () => performance.measure('x', 'unloadEventStart'), () => performance.mark('x', { startTime: -1 })].map((f) => { try { f(); return 'none' } catch (e) { return e.name } }).join()", "SyntaxError,SyntaxError,InvalidAccessError,TypeError"),
            ("`${CSS} ${Object.getPrototypeOf(CSSStyleRule.prototype) === CSSRule.prototype && document.styleSheets[0].cssRules[0].cssRules.length === 0} ${CSSRule.length} ${CSSStyleDeclaration.length}`", "[object CSS] true 0 0"),
            ("try { new CSSStyleSheet().insertRule('@import \"a\"') } catch (e) { e.name }", "SyntaxError"),
            ("const s = new CSSStyleSheet(); s.replaceSync('@import \"a\"; b { top: 0 }'); s.cssRules.length", "1"),
        ],
    );
}

#[test]
fn unknown_elements_and_documents_without_a_window() {
    let (mut js, _) = page("<body><p>");
    check(
        &mut js,
        &[
            ("['unheard', 'b', 'x-y', 'blink', 'section', 'p'].map((n) => document.createElement(n).constructor.name).join()", "HTMLUnknownElement,HTMLElement,HTMLElement,HTMLUnknownElement,HTMLElement,HTMLParagraphElement"),
            ("const d = new DOMParser().parseFromString('<title>x</title><p id=a>', 'text/html'); [Object.getPrototypeOf(d) === HTMLDocument.prototype, d.title, d.nodeType, d instanceof HTMLDocument, d.getElementById('a').localName, d.querySelector('p').ownerDocument === d, new Document().nodeName].join()", "true,x,9,true,p,true,#document"),
            ("d.title = 'y'; [d.title, d.location, d.body.children.length].join()", "y,,1"),
            ("const list = document.body.classList; document.body.className = 'a b'; [list[1], [...list.entries()].join('|'), DOMTokenList.length, list.toggle.length].join()", "b,0,a|1,b,0,1"),
            ("class A extends HTMLParagraphElement {} customElements.define('a-a', A); class B extends HTMLElement {} customElements.define('b-b', B, { extends: 'p' }); [A, B].map((c) => { try { new c(); return 'made' } catch (e) { return e.name } }).join()", "TypeError,TypeError"),
        ],
    );
}

#[test]
fn customized_elements_without_an_interface() {
    let (mut js, _) = page("<body>");
    check(
        &mut js,
        &[
            ("class A extends HTMLElement {} customElements.define('x-a', A, { extends: 'address' }); [new A().localName, document.createElement('address', { is: 'x-a' }) instanceof A].join()", "address,true"),
            ("const e = document.createElementNS('http://www.w3.org/1999/xhtml', 'p:address', { is: 'x-a' }); [e instanceof A, e.prefix].join()", "true,p"),
            ("class B extends HTMLParagraphElement {} customElements.define('x-b', B, { extends: 'address' }); try { new B() } catch (e) { e.name }", "TypeError"),
            ("class C extends HTMLParagraphElement {} customElements.define('x-c', C); try { new C() } catch (e) { e.name }", "TypeError"),
        ],
    );
}

#[test]
fn documents_without_a_window_are_documents() {
    let (mut js, _) = page("<body><p>");
    check(
        &mut js,
        &[
            ("d = document.implementation.createHTMLDocument('t'); x = document.implementation.createDocument(null, 'X'); h = document.implementation.createDocument('http://www.w3.org/1999/xhtml', 'html'); 0", "0"),
            ("[d, x, h].map((d) => [d.URL, d.contentType, d.readyState, d.compatMode, d.nodeType, d.nodeName, d.defaultView, d.location, d.characterSet, d.currentScript, d.activeElement].join()).join(' ')",
             "about:blank,text/html,complete,CSS1Compat,9,#document,,,UTF-8,, about:blank,application/xml,complete,CSS1Compat,9,#document,,,UTF-8,, about:blank,application/xhtml+xml,complete,CSS1Compat,9,#document,,,UTF-8,,"),
            ("[d.hasOwnProperty('nodeType'), d.hasOwnProperty('createElement'), d instanceof DocumentFragment, d.implementation === d.implementation, d.implementation === document.implementation, document.nodeType, document.nodeName].join()", "false,false,false,true,false,9,#document"),
            // Functions work on every document.
            ("e = document.createElement.call(d, 'I'); [e.localName, e.tagName, e.ownerDocument === d, e.isConnected, d.createTextNode('').ownerDocument === d, d.createComment('').ownerDocument === d, d.createDocumentFragment().ownerDocument === d, document.createElement('i').ownerDocument === document].join()", "i,I,true,false,true,true,true,true"),
            ("[x, h].map((x) => { const e = x.createElement('Ab'); return [e.localName, e.tagName, e.namespaceURI, e.ownerDocument === x].join() }).join(' ')", "Ab,Ab,,true Ab,Ab,http://www.w3.org/1999/xhtml,true"),
            ("[x.documentElement.nodeName, h.head, d.head.localName, d.body.localName, d.title, d.getElementsByTagName('title').length, d.querySelector('title').ownerDocument === d].join()", "X,,head,body,t,1,true"),
            ("d.title = ' a  b '; [d.title, document.title, d.createRange().startContainer === d, d.getSelection(), d.createProcessingInstruction('a', 'b').ownerDocument === d].join()", "a b,,true,,true"),
            ("d.head.nope = 1; [d.nope, d.cookie, (d.cookie = 'a=b', document.cookie), d.hasFocus(), d.hidden].join()", ",,,false,true"),
        ],
    );
}

#[test]
fn custom_elements_between_documents() {
    let (mut js, _) = page("<body><p>");
    check(
        &mut js,
        &[
            ("log = []; which = (d) => (d === document ? 'main' : d === o ? 'other' : '?'); \
              class E extends HTMLElement { connectedCallback() { log.push('in') } disconnectedCallback() { log.push('out') } adoptedCallback(a, b) { log.push(which(a) + '>' + which(b)) } } \
              customElements.define('x-e', E); o = document.implementation.createHTMLDocument(''); take = () => log.splice(0).join(); 0", "0"),
            ("e = document.createElement('x-e'); o.body.append(e); take()", "main>other,in"),
            ("o.head.append(e); take()", "out,in"),
            ("e.remove(); take()", "out"),
            ("document.body.append(e); take()", "other>main,in"),
            ("o.body.append(e); take()", "out,main>other,in"),
            ("document.body.append(e); take()", "out,other>main,in"),
            ("f = document.createDocumentFragment(); f.append(e); take(); o.body.append(f); take()", "main>other,in"),
            ("o.createElement('p').append(e); take()", "out"),
            // Not made by the class there.
            ("[o.createElement('x-e') instanceof E, o.createElementNS('http://www.w3.org/1999/xhtml', 'x-e') instanceof E].join()", "false,false"),
            ("o.body.innerHTML = '<x-e></x-e>'; [o.body.firstChild instanceof E, take()].join()", "false,"),
        ],
    );
}

#[test]
fn names_and_classes_of_custom_elements() {
    let (mut js, _) = page("<body><p>");
    check(
        &mut js,
        &[
            ("attempt = (f) => { try { return f() ?? 'ok' } catch (e) { return e.name } }; def = (n) => attempt(() => { const F = function () {}; F.prototype = HTMLElement; customElements.define(n, F) }); 0", "0"),
            ("[def('a-\\x0b'), def('a-\\u00a0'), def('a-\\0'), def('a- '), def('a-A'), def('a-/'), def('font-face')].join()", "ok,ok,SyntaxError,SyntaxError,SyntaxError,SyntaxError,SyntaxError"),
            ("seen = []; onerror = (m, u, l, c, e) => { seen.push(e.name); return true }; make = (n, C) => { customElements.define(n, C); const e = document.createElement(n); return [e.localName, e instanceof C, e instanceof HTMLUnknownElement].join() }; 0", "0"),
            ("make('b-a', class extends HTMLElement { constructor() { super(); this.id = 'x' } })", "b-a,false,true"),
            ("make('b-b', class extends HTMLElement { constructor() { return new Text('x') } })", "b-b,false,true"),
            ("make('b-c', class extends HTMLElement { constructor() { return { a: 1 } } })", "b-c,false,true"),
            ("make('b-d', class extends HTMLElement { constructor() { super(); this.append('x') } })", "b-d,false,true"),
            ("make('b-e', class extends HTMLElement { constructor() { super(); this.id = 'x'; this.removeAttribute('id') } })", "b-e,true,false"),
            ("make('b-f', class extends HTMLElement { constructor() { super(); throw new RangeError } })", "b-f,false,true"),
            ("seen.join()", "NotSupportedError,TypeError,TypeError,NotSupportedError,RangeError"),
        ],
    );
}

#[test]
fn ranges_records_and_filters_have_getters() {
    let (mut js, _) = page("<p id=p>text</p>");
    check(
        &mut js,
        &[
            ("[Object.getPrototypeOf(Range) === NodeRange, Object.getPrototypeOf(NodeRange) === AbstractRange, 'startOffset' in AbstractRange.prototype, Range.length].join()", "true,true,true,0"),
            ("r = new Range(); r.setStart(p.firstChild, 1); r.setEnd(p.firstChild, 3); s = new StaticRange(r); [r, s].map((r) => [r.startContainer.data, r.startOffset, r.endContainer.data, r.endOffset, r.collapsed].join()).join(' ')", "text,1,text,3,false text,1,text,3,false"),
            ("[() => r.setStart(p), () => new NodeRange(), () => AbstractRange.prototype.startOffset].map((f) => { try { f(); return 'ok' } catch (e) { return e.name } }).join()", "TypeError,TypeError,TypeError"),
            ("o = new MutationObserver(() => {}); o.observe(p, { attributes: true, childList: true }); p.title = 'x'; p.append('y'); [m, n] = o.takeRecords(); [m.type, m.target === p, m.attributeName, m.oldValue, n.addedNodes.length, n.removedNodes.length, m.hasOwnProperty('type')].join()", "attributes,true,title,,1,0,false"),
            ("NodeFilter.SHOW_ALL = 1; NodeFilter.SHOW_ALL", "4294967295"),
        ],
    );
}

/// What an element does goes by its attributes without a namespace.
#[test]
fn attributes_in_other_namespaces() {
    let (mut js, _) = page("<body><p>");
    check(
        &mut js,
        &[
            ("e = document.createElement('div'); e.setAttributeNS('urn:x', 'title', 'far'); e.title = 'own'; [e.title, e.getAttributeNS('urn:x', 'title'), e.getAttribute('title'), e.getAttributeNS(null, 'title')].join()", "own,far,far,own"),
            ("e.setAttribute('title', 'new'); [e.title, e.getAttributeNS('urn:x', 'title')].join()", "own,new"),
            ("e.removeAttribute('title'); [e.getAttributeNS('urn:x', 'title'), e.getAttribute('title')].join()", ",own"),
            ("e = document.createElement('input'); e.setAttributeNS('urn:x', 'disabled', ''); was = e.disabled; e.disabled = true; [was, e.disabled, e.attributes.length].join()", "false,true,2"),
            ("e.disabled = false; [e.disabled, e.hasAttribute('disabled'), e.attributes.length].join()", "false,true,1"),
            // React empties <html> this way.
            ("z = document.createElement('div'); z.setAttribute('a', '1'); z.setAttribute('data-b', '2'); z.className = 'c'; at = z.attributes; while (at.length) z.removeAttributeNode(at[0]); [at.length, z.attributes === at, z.outerHTML].join()", "0,true,<div></div>"),
            ("z.setAttribute('a', '1'); n = at.a; [at[0] === n, z.getAttributeNode('A') === n, at.item(0) === n, 0 in at, 1 in at, at[1], at.item(1), Object.keys(at).join('/'), [...at].length].join()", "true,true,true,true,false,,,0,1"),
            ("z.removeAttribute('a'); z.id = 'i'; r = at.removeNamedItem('id'); [r.value, r.ownerElement, at.length].join()", "i,,0"),
            ("try { at.removeNamedItem('id') } catch (e) { e.name }", "NotFoundError"),
            ("e = document.createElement('div'); document.body.append(e); e.setAttributeNS('urn:x', 'popover', 'auto'); try { e.showPopover() } catch (x) { x.name }", "NotSupportedError"),
            ("e.setAttributeNS('urn:x', 'class', 'ghost'); [e.classList.length, e.classList.contains('ghost'), e.className].join()", "0,false,"),
            ("e.isContentEditable + '' + document.body.isContentEditable", "falsefalse"),
            ("m = new MutationObserver(() => {}); m.observe(e, { attributes: true, attributeOldValue: true }); e.setAttributeNS('urn:x', 'p:test', '1'); e.setAttributeNS('urn:x', 'q:test', '2'); e.setAttribute('p:test', '3'); e.removeAttributeNS('urn:x', 'test'); e.id = 'i'; m.takeRecords().map((r) => [r.attributeName, r.attributeNamespace, r.oldValue].join('/')).join()", "test/urn:x/,test/urn:x/1,test/urn:x/2,test/urn:x/3,id//"),
            ("m = new MutationObserver(() => {}); m.observe(e, { attributeFilter: ['test'] }); e.setAttributeNS('urn:x', 'test', '1'); e.setAttribute('b', '1'); m.takeRecords().length", "0"),
            ("log = []; customElements.define('n-s', class extends HTMLElement { static observedAttributes = ['a']; attributeChangedCallback(...v) { log.push(v.join('/')) } }); f = document.createElement('n-s'); f.setAttributeNS('urn:x', 'p:a', '1'); f.setAttribute('a', '2'); f.setAttributeNS('urn:x', 'a', '3'); f.removeAttributeNS('urn:x', 'a'); log.join()", "a//1/urn:x,a//2/,a/1/3/urn:x,a/3//urn:x"),
            ("log = []; i = document.createElement('div'); i.innerHTML = '<n-t></n-t>'; i.firstChild.setAttributeNS('urn:x', 'p:a', '1'); i.firstChild.setAttribute('a', '2'); customElements.define('n-t', class extends HTMLElement { static observedAttributes = ['a']; attributeChangedCallback(...v) { log.push(v.join('/')) } }); customElements.upgrade(i); log.join()", "a//1/urn:x,a//2/"),
            // The methods of a page are not asked.
            ("e = document.createElement('div'); e.getAttribute = () => 'x'; e.setAttribute = () => {}; e.title = 't'; e.title", "t"),
        ],
    );
}
