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
            ("`${CSS} ${document.styleSheets[0].cssRules[0] instanceof CSSGroupingRule} ${CSSRule.length} ${CSSStyleDeclaration.length}`", "[object CSS] true 0 0"),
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
