//! The web APIs pages expect beyond the DOM core.

mod common;

use std::time::Duration;

use common::{check, page, run};
use lean_js::{FetchResponse, ModuleRequest, ModuleSource, ResourceKind};

const LONG: Duration = Duration::from_secs(5);

#[test]
fn markup_insertion() {
    let (mut js, host) = page("<div id=d><p>old</p></div>");
    check(
        &mut js,
        &[
            ("d = document.getElementById('d'); d.innerHTML = '<b>1</b>two&amp;<i>3</i>'; d.childNodes.length + d.textContent", "31two&3"),
            ("d.innerHTML", "<b>1</b>two&amp;<i>3</i>"),
            ("d.innerHTML = 'plain'; d.firstChild.data", "plain"),
            ("d.innerHTML = null; d.childNodes.length", "0"),
            ("d.innerHTML = '<p></p>'; d.firstChild.outerHTML = '<u>a</u><s>b</s>'; d.innerHTML", "<u>a</u><s>b</s>"),
            ("u = d.firstChild; u.insertAdjacentHTML('beforebegin', '0'); u.insertAdjacentHTML('afterbegin', '<i>1</i>'); u.insertAdjacentHTML('beforeend', '2'); u.insertAdjacentHTML('AfterEnd', '3'); d.innerHTML", "0<u><i>1</i>a2</u>3<s>b</s>"),
            ("try { u.insertAdjacentHTML('x', '') } catch (e) { e.name }", "SyntaxError"),
            ("t = document.createElement('table'); t.innerHTML = '<tr><td>x</td></tr>'; t.innerHTML", "<tbody><tr><td>x</td></tr></tbody>"),
            ("t.rows.length + t.rows[0].cells[0].textContent", "1x"),
            ("p = document.createElement('template'); p.innerHTML = '<li>a</li><li>b</li>'; [p.childNodes.length, p.content.childNodes.length, p.innerHTML].join()", "0,2,<li>a</li><li>b</li>"),
            ("document.importNode(p.content, true).querySelectorAll('li').length", "2"),
            // Scripts that come in as markup never run, clones included.
            ("ran = 0; d.innerHTML = '<script>ran++<\\/script>'; d.appendChild(d.firstChild.cloneNode(true)); ran", "0"),
            ("document.createRange().createContextualFragment('<b>x</b>').firstChild.localName", "b"),
            ("new DOMParser().parseFromString('<title>T</title><p id=q>x', 'text/html').title", "T"),
            ("new DOMParser().parseFromString('<p id=q>x', 'text/html').body.innerHTML", "<p id=\"q\">x</p>"),
            ("document.implementation.createHTMLDocument('').body.childNodes.length", "0"),
        ],
    );
    assert!(host.0.borrow().errors.is_empty());
}

#[test]
fn elements_as_globals() {
    let (mut js, _) = page("<p id=foo>x</p><p id=name>y</p>");
    check(
        &mut js,
        &[
            ("foo.textContent + window.foo.localName + ('foo' in window)", "xptrue"),
            ("typeof bar + ('bar' in window) + typeof window.bar + (() => { try { bar } catch (e) { return e.name } })()", "undefinedfalseundefinedReferenceError"),
            ("typeof name", "string"),
            ("var foo; foo = 1; foo + document.getElementById('foo').textContent", "1x"),
            ("window instanceof EventTarget && typeof addEventListener", "function"),
        ],
    );
}

#[test]
fn inserted_scripts() {
    let (mut js, host) = page("<head></head><body></body>");
    check(
        &mut js,
        &[
            ("s = document.createElement('script'); s.textContent = 'log = [document.currentScript === s, 1]'; document.head.appendChild(s); log.join()", "true,1"),
            ("document.currentScript", "null"),
            ("document.head.appendChild(s); log.length", "2"),
            ("s = document.createElement('script'); s.text = 'throw new Error(\"inside\")'; document.head.append(s); 'on'", "on"),
            ("s = document.createElement('script'); s.type = 'text/template'; s.text = 'nope('; document.head.append(s); 'on'", "on"),
            ("s = document.createElement('script'); document.head.append(s); s.src = '/x.js'; s.onload = () => log.push('load'); s.src", "https://example.com:8080/x.js"),
        ],
    );
    assert_eq!(host.0.borrow().errors.len(), 1);
    let requests = js.take_resource_requests();
    assert_eq!(requests.len(), 1);
    assert_eq!(requests[0].kind, ResourceKind::Script);
    assert_eq!(requests[0].url, "https://example.com:8080/x.js");
    js.run_script(
        requests[0].node,
        "log.push(document.currentScript.src)",
        "x",
    )
    .unwrap();
    js.resource_done(requests[0].node, true);
    check(
        &mut js,
        &[
            ("log.slice(2).join()", "https://example.com:8080/x.js,load"),
            ("l = document.createElement('link'); l.rel = 'stylesheet'; l.href = 'a.css'; document.head.append(l); l.relList.contains('stylesheet')", "true"),
        ],
    );
    let requests = js.take_resource_requests();
    assert_eq!(requests[0].kind, ResourceKind::Stylesheet);
    assert_eq!(requests[0].url, "https://example.com:8080/a/a.css");
}

#[test]
fn style_and_dataset() {
    let (mut js, _) =
        page("<div id=d style='color: red; MARGIN-top:1px !important' data-foo-bar=1></div>");
    check(
        &mut js,
        &[
            ("s = (d = document.getElementById('d')).style; [s.color, s.marginTop, s['margin-top'], s.getPropertyPriority('margin-top'), s.length].join()", "red,1px,1px,important,2"),
            ("s.backgroundImage = 'url(\"a;b\")'; d.getAttribute('style')", "color: red; margin-top: 1px !important; background-image: url(\"a;b\");"),
            ("s.margin = '2px'; s.marginTop + s.getPropertyPriority('margin') + s.margin + s.length", "2px2px6"),
            ("s.color = ''; s.setProperty('--x', ' 1 '); s.cssText", "background-image: url(\"a;b\"); margin: 2px; --x: 1;"),
            ("s.removeProperty('--x') + s.getPropertyValue('--x')", "1"),
            ("d.setAttribute('style', 'top:0'); s.top + s === d.style", "false"),
            ("s.top", "0"),
            ("s.cssText = 'left: 1px'; d.style = 'right: 2px'; s.left + s.right", "2px"),
            ("'transform' in s && 'webkitTransform' in s && !('nonsense' in s)", "true"),
            ("s.cssFloat = 'left'; s.float", "left"),
            ("d.dataset.fooBar + ('fooBar' in d.dataset) + Object.keys(d.dataset)", "1truefooBar"),
            ("d.dataset.aB = 2; delete d.dataset.fooBar; d.getAttributeNames().join()", "id,style,data-a-b"),
            ("d.dataset.none", "undefined"),
            ("getComputedStyle(d).color", ""),
        ],
    );
}

#[test]
fn handlers() {
    let (mut js, host) = page(
        "<body onload='log.push(\"body\")'><p id=p onclick='log.push(this.id + event.type); return false'>\
         <a id=a onclick='syntax error('></a></p>",
    );
    check(
        &mut js,
        &[
            ("log = []; a = document.getElementById('a'); a.click(); log.join()", "pclick"),
            ("p = document.getElementById('p'); typeof p.onclick", "function"),
            ("p.addEventListener('click', () => log.push(2)); p.onclick = () => log.push(1); log = []; p.click(); log.join()", "1,2"),
            ("p.onclick = null; log = []; p.click(); log.join()", "2"),
            ("p.setAttribute('onclick', 'log.push(3)'); log = []; p.click(); log.join()", "2,3"),
            ("log = []; typeof window.onload + (document.body.onload === window.onload)", "functiontrue"),
            ("'onclick' in p && 'onscroll' in window && 'onscroll' in document", "true"),
            // There is no touch screen.
            ("['touchstart', 'touchmove', 'touchend', 'touchcancel'].some((t) => [window, document, p].some((o) => `on${t}` in o)) + ' ' + navigator.maxTouchPoints", "false 0"),
            ("p.onclick = (e) => { r = e.defaultPrevented; return false }; [p.dispatchEvent(new MouseEvent('click', { cancelable: true, clientX: 3 })), r].join()", "false,false"),
            ("new MouseEvent('x', { clientX: 3 }).clientX + new KeyboardEvent('x').key.length", "3"),
        ],
    );
    assert_eq!(host.0.borrow().errors.len(), 1);
    run(&mut js, "log = []");
    js.fire_load();
    assert_eq!(run(&mut js, "log.join()"), "body");
}

#[test]
fn mutation_observer() {
    let (mut js, host) = page("<div id=d a=1><p>x</p></div>");
    check(
        &mut js,
        &[
            ("seen = []; d = document.getElementById('d'); o = new MutationObserver((rs, me) => { for (const r of rs) seen.push([r.type, r.target.nodeName, r.attributeName, r.oldValue, r.addedNodes.length, r.removedNodes.length].join(':')); same = me === o }); o.observe(d, { childList: true, subtree: true, attributes: true, attributeOldValue: true, characterData: true, characterDataOldValue: true }); d.setAttribute('a', 2); d.firstChild.firstChild.data = 'y'; d.innerHTML = '<b></b><i></i>'; seen.length", "0"),
            ("seen.join(' ')", "attributes:DIV:a:1:0:0 characterData:#text::x:0:0 childList:DIV:::2:1"),
            ("same", "true"),
            ("seen = []; d.append('t'); o.takeRecords().length + ':' + seen.length", "1:0"),
            ("o.disconnect(); d.append('t'); 0", "0"),
            ("seen.length", "0"),
            ("f = new MutationObserver((r) => seen.push(r.length)); f.observe(document, { subtree: true, attributeFilter: ['x'] }); d.setAttribute('y', 1); d.setAttribute('x', 1); 0", "0"),
            ("seen.join()", "1"),
            // Removed nodes survive until their record is delivered.
            ("f.disconnect(); names = ''; g = new MutationObserver((rs) => { names = rs.flatMap((r) => [...r.removedNodes]).map((n) => n.nodeName).join() }); g.observe(d, { childList: true }); d.textContent = ''; 0", "0"),
            ("names", "B,I,#text,#text"),
        ],
    );
    assert!(
        host.0.borrow().errors.is_empty(),
        "{:?}",
        host.0.borrow().errors
    );
}

#[test]
fn initial_observations() {
    let (mut js, _) = page("<p id=p></p>");
    run(&mut js, "r = []; p = document.getElementById('p'); new IntersectionObserver((es) => r.push(es.length, es[0].isIntersecting, es[0].target === p)).observe(p); new ResizeObserver((es) => r.push(es[0].contentRect.width)).observe(p)");
    js.run_until_idle(LONG);
    assert_eq!(run(&mut js, "r.join()"), "1,true,true,0");
}

#[test]
fn custom_elements() {
    let (mut js, host) = page("<x-a k=1></x-a><x-a></x-a>");
    check(
        &mut js,
        &[
            ("log = []; class A extends HTMLElement { static observedAttributes = ['k']; f = 1; constructor() { super(); log.push('new') } connectedCallback() { log.push('in') } disconnectedCallback() { log.push('out') } attributeChangedCallback(n, a, b) { log.push(n + a + b) } }; customElements.define('x-a', A); log.join()", "new,knull1,in,new,in"),
            ("log = []; e = document.createElement('x-a'); [e instanceof A, e.f, log.join()].join()", "true,1,new"),
            ("log = []; document.body.append(e); e.setAttribute('k', 2); e.remove(); log.join()", "in,knull2,out"),
            ("log = []; document.body.innerHTML = '<div><x-a></x-a></div>'; log.join()", "out,out,new,in"),
            ("new A().localName + customElements.get('x-a').name", "x-aA"),
            ("try { new HTMLElement() } catch (e) { e.message }", "Illegal constructor"),
            ("try { customElements.define('x-a', class extends HTMLElement {}) } catch (e) { e.name }", "NotSupportedError"),
            ("s = e.attachShadow({ mode: 'open' }); s.innerHTML = '<b>s</b>'; [e.shadowRoot === s, s.host === e, s instanceof ShadowRoot, s.querySelector('b').textContent].join()", "true,true,true,s"),
        ],
    );
    assert!(
        host.0.borrow().errors.is_empty(),
        "{:?}",
        host.0.borrow().errors
    );
}

#[test]
fn form_data_html_controls_only() {
    let (mut js, host) = page(
        "<input form=f name=x value=a><form id=f><input name=x value=b>\
         <input form=g name=x value=no><button name=x value=c>Go</button></form>\
         <form id=g><input form=f name=x value=d><button>Other</button></form>",
    );
    check(
        &mut js,
        &[
            ("const f = document.getElementById('f'), button = f.querySelector('button'); const data = s => new URLSearchParams(new FormData(f, s)).toString(); const svg = 'http://www.w3.org/2000/svg'; const fake = (ns, tag) => { const e = document.createElementNS(ns, tag); e.setAttribute('name', 'x'); f.appendChild(e); return e; }; const select = fake(svg, 'select'); data()", "x=a&x=b&x=d"),
            ("Object.defineProperty(select, 'namespaceURI', {value: f.namespaceURI}); fake('http://www.w3.org/1998/Math/MathML', 'textarea'); const input = fake(svg, 'input'); input.setAttribute('form', 'f'); document.body.appendChild(input); data(button)", "x=a&x=b&x=c&x=d"),
            ("const error = (form, s) => { try { new FormData(form, s) } catch (e) { return e.name } }; error(f, fake(svg, 'button'))", "TypeError"),
            ("error(fake(svg, 'form'), null)", "TypeError"),
            ("error(f, document.querySelector('#g button'))", "NotFoundError"),
            ("button.setAttribute('form', 'g'); error(f, button)", "NotFoundError"),
            ("button.setAttribute('form', 'f'); data(button)", "x=a&x=b&x=c&x=d"),
        ],
    );
    assert!(host.0.borrow().errors.is_empty());
}

#[test]
fn form_data_submitter_order() {
    let (mut js, host) = page(
        "<form id=f><input name=x value=a><button name=x value=b>Run</button>\
         <input type=submit name=x value=c><input name=x value=d></form>",
    );
    check(
        &mut js,
        &[
            ("const f = document.getElementById('f'); const values = s => new FormData(f, s).getAll('x').join(''); values()", "ad"),
            ("values(f.elements[1])", "abd"),
            ("Object.defineProperty(f.elements[1], 'type', { value: 'image', configurable: true }); values(f.elements[1])", "abd"),
            ("const trap = { get() { throw Error('type'); } }; Object.defineProperty(f.elements[1], 'type', trap); Object.defineProperty(f.elements[2], 'type', trap); values(f.elements[1])", "abd"),
            ("values(f.elements[2])", "acd"),
            ("f.elements[1].disabled = true; values(f.elements[1])", "ad"),
            ("f.elements[2].disabled = true; values(f.elements[2])", "ad"),
            ("values(null)", "ad"),
            ("try { new FormData(f.elements[1], f.elements[2]) } catch (e) { e.name }", "TypeError"),
        ],
    );
    assert!(host.0.borrow().errors.is_empty());
}

#[test]
fn form_data_image_and_disabled_submitters() {
    let (mut js, host) = page(
        "<input form=f name=a value=1><form id=f><input id=i type=IMAGE name=p value=no>\
         <input name=b value=2><fieldset disabled><button name=x>Go</button>\
         <input type=submit name=y><input type=image name=z></fieldset></form>\
         <input form=f type=image id=j><button id=k>Other</button>",
    );
    check(
        &mut js,
        &[
            ("const byId = id => document.getElementById(id), f = byId('f'), i = byId('i'); const data = s => new URLSearchParams(new FormData(f, s)).toString(); data()", "a=1&b=2"),
            ("Object.defineProperty(i, 'type', { get() { throw Error('type'); } }); data(i)", "a=1&p.x=0&p.y=0&b=2"),
            ("data(byId('j'))", "a=1&b=2&x=0&y=0"),
            ("i.disabled = true; data(i)", "a=1&b=2"),
            ("[...f.querySelectorAll('fieldset > *')].map(data).join('|')", "a=1&b=2|a=1&b=2|a=1&b=2"),
            ("f.elements.length", "5"),
            ("const error = s => { try { data(s) } catch (e) { return e.name } }; error(byId('k'))", "NotFoundError"),
            ("Object.defineProperty(f.elements[0], 'type', {value:'submit'}); error(f.elements[0])", "TypeError"),
            ("const b = f.querySelector('button'); b.type = 'reset'; error(b)", "TypeError"),
        ],
    );
    assert!(host.0.borrow().errors.is_empty());
}

#[test]
fn html_interfaces() {
    let (mut js, host) = page(
        "<a id=a href='/p?x=1#h'></a><form id=f><input id=i value=v name=n><input id=c type=checkbox>\
         <select id=s name=s><option value=1>one<option selected>two</select><textarea id=t>text</textarea></form>\
         <img id=m src=x.png width=5>",
    );
    check(
        &mut js,
        &[
            ("$ = (i) => document.getElementById(i); [$('a').href, $('a').pathname, $('a').hash, $('a').search].join(' ')", "https://example.com:8080/p?x=1#h /p #h ?x=1"),
            ("$('a') instanceof HTMLAnchorElement && $('a').constructor === HTMLAnchorElement && !($('a') instanceof HTMLDivElement)", "true"),
            ("Object.prototype.toString.call($('i'))", "[object HTMLInputElement]"),
            ("i = $('i'); i.value = 'w'; [i.value, i.defaultValue, i.type, i.form === $('f'), i.name].join()", "w,v,text,true,n"),
            ("c = $('c'); c.click(); [c.checked, c.value, c.matches(':checked')].join()", "true,on,true"),
            ("s = $('s'); [s.value, s.selectedIndex, s.options.length].join()", "two,1,2"),
            ("s.value = '1'; [s.selectedIndex, s.options[0].selected, s.options[1].selected].join()", "0,true,false"),
            ("$('t').value += '!'; $('t').value", "text!"),
            ("[...new FormData($('f'))].join(' ')", "n,w s,1"),
            ("$('f').elements.n === i", "true"),
            ("[$('m').src, $('m').width].join()", "https://example.com:8080/a/x.png,5"),
            ("new Image(3, 4).height + new Option('t', 'v').value", "4v"),
            ("typeof HTMLVideoElement + (document.createElement('video') instanceof HTMLMediaElement)", "functiontrue"),
            ("document.forms.length + document.images.length + document.links.length", "3"),
            ("document.createElement('nonsense') instanceof HTMLElement", "true"),
            ("$('i').getBoundingClientRect().width + $('i').offsetWidth + document.documentElement.clientWidth", "1280"),
            ("[...$('a').attributes].map((a) => a.name + a.value).join()", "ida,href/p?x=1#h"),
        ],
    );
    assert!(
        host.0.borrow().errors.is_empty(),
        "{:?}",
        host.0.borrow().errors
    );
}

#[test]
fn urls_and_encodings() {
    let (mut js, _) = page("");
    check(
        &mut js,
        &[
            ("u = new URL('../x?a=1&b=%20#z', 'https://u:p@h.example:81/a/b/c'); [u.href, u.port, u.origin, u.username, u.searchParams.get('b')].join('|')", "https://u:p@h.example:81/a/x?a=1&b=%20#z|81|https://h.example:81|u| "),
            ("u.searchParams.append('c', 'ä &'); u.search", "?a=1&b=+&c=%C3%A4+%26"),
            ("u.pathname = '/n'; u.hash = ''; u.port = ''; u.search = 'q=2'; u.href + u.searchParams.get('q')", "https://u:p@h.example/n?q=22"),
            ("try { new URL('nope') } catch (e) { e instanceof TypeError }", "true"),
            ("URL.canParse('a', 'https://b')", "true"),
            ("p = new URLSearchParams({ a: 1, b: 2 }); p.set('a', 3); p.delete('b'); p.has('b') + `${p}`", "falsea=3"),
            ("new URLSearchParams('?x=%zz&y=%ff').get('x') + new URLSearchParams([['k', 'v']]).size", "%zz1"),
            ("btoa('hé') + atob('aOk=')", "aOk=hé"),
            ("try { btoa('€') } catch (e) { e.name }", "InvalidCharacterError"),
            ("new TextEncoder().encode('€').join()", "226,130,172"),
            ("d = new TextDecoder(); d.decode(new Uint8Array([226, 130]), { stream: true }) + d.decode(new Uint8Array([172]))", "€"),
            ("try { new TextDecoder('utf-8', { fatal: true }).decode(new Uint8Array([255])) } catch (e) { e.name }", "TypeError"),
            ("new Set(crypto.getRandomValues(new Uint8Array(64))).size > 8", "true"),
            ("/^[0-9a-f]{8}-[0-9a-f]{4}-4[0-9a-f]{3}-[89ab][0-9a-f]{3}-[0-9a-f]{12}$/.test(crypto.randomUUID())", "true"),
            ("a = { d: new Date(5), m: new Map([[1, new Set([2])]]), b: new Uint8Array([7]) }; a.self = a; c = structuredClone(a); [c !== a, c.self === c, c.d.getTime(), c.m.get(1).has(2), c.b[0]].join()", "true,true,5,true,7"),
            ("try { structuredClone(() => 1) } catch (e) { e.name }", "DataCloneError"),
            ("history.pushState({ a: 1 }, '', '/new?q'); [location.pathname, history.state.a, history.length, document.URL].join()", "/new,1,2,https://example.com:8080/new?q"),
            ("try { history.pushState(0, '', 'https://other.example/') } catch (e) { e.name }", "SecurityError"),
            ("location.hash = 'x'; location.href", "https://example.com:8080/new?q#x"),
            ("location.href = 'https://elsewhere.example/'; location.pathname", "/new"),
            ("document.cookie = 'a=1; path=/'; document.cookie = 'b=2'; document.cookie = 'a=; max-age=0'; document.cookie", "b=2"),
            ("CSS.escape('1a b')", "\\31 a\\ b"),
        ],
    );
}

#[test]
fn form_data_append_requires_two_arguments_before_conversion() {
    let (mut js, _) = page("");
    check(
        &mut js,
        &[
            (r#"const fd = new FormData();
                fd.append('x', 'first');
                let conversions = 0;
                const key = { toString() { conversions++; return 'x' } };
                function attempt(...args) {
                    try { fd.append(...args); return false }
                    catch (e) { return e instanceof TypeError }
                }
                [attempt(), attempt(key), conversions, ...fd].join()"#, "true,true,0,x,first"),
            ("fd.append('x', undefined); fd.getAll('x')[1] === 'undefined'", "true"),
            ("const file = new File(['a'], 'a.txt'); fd.append('f', file); fd.get('f') === file", "true"),
            ("fd.append('b', new Blob(['ab']), 'b.txt'); const b = fd.get('b'); [b instanceof File, b.name, b.size].join()", "true,b.txt,2"),
        ],
    );
}

#[test]
fn fetch_requires_one_argument_and_rejects_bad_requests() {
    let (mut js, host) = page("");
    host.0.borrow_mut().online = true;
    check(
        &mut js,
        &[
            ("fetch.length", "1"),
            (r#"const errors = [];
                const missing = fetch(), invalid = fetch('/bad', { method: 'TRACE' });
                missing.catch(e => errors[0] = e instanceof TypeError);
                invalid.catch(e => errors[1] = e instanceof TypeError);
                missing instanceof Promise && invalid instanceof Promise"#, "true"),
            ("errors.join()", "true,true"),
        ],
    );
    assert!(host.0.borrow().fetches.is_empty());
}

#[test]
fn fetch_is_an_ordinary_non_constructible_function() {
    let (mut js, host) = page("");
    host.0.borrow_mut().online = true;
    check(
        &mut js,
        &[
            ("Object.getPrototypeOf(fetch) === Function.prototype", "true"),
            ("try { new fetch('/bad') } catch (e) { e instanceof TypeError }", "true"),
            ("fetch('/send', { method: 'POST', body: 'payload' }) instanceof Promise", "true"),
        ],
    );
    let sent = &host.0.borrow().fetches;
    assert_eq!(sent.len(), 1);
    assert_eq!(sent[0].method, "POST");
    assert_eq!(sent[0].body.as_deref(), Some("payload"));
}

#[test]
fn network_objects() {
    let (mut js, host) = page("");
    host.0.borrow_mut().online = true;
    run(
        &mut js,
        "log = []; x = new XMLHttpRequest(); x.onreadystatechange = () => log.push(x.readyState); x.onload = () => log.push(x.responseText, x.getResponseHeader('X-A')); x.open('POST', 'q'); x.setRequestHeader('K', 'V'); x.send('body'); \
         j = new XMLHttpRequest(); j.responseType = 'json'; j.open('GET', '/j'); j.addEventListener('loadend', () => log.push(j.response.k)); j.send(); \
         fetch(new Request('/f', { method: 'post', body: new URLSearchParams({ a: 1 }) })).then(async (r) => { const c = r.clone(); log.push((await c.arrayBuffer()).byteLength, await r.text(), r.bodyUsed) }); \
         c = new AbortController(); fetch('/a', { signal: c.signal }).catch((e) => log.push(e.name)); 0",
    );
    let sent = std::mem::take(&mut host.0.borrow_mut().fetches);
    assert_eq!(sent.len(), 4, "{sent:?}");
    assert_eq!(sent[0].url, "https://example.com:8080/a/q");
    assert_eq!(sent[0].body.as_deref(), Some("body"));
    assert!(sent[0].headers.contains(&("k".into(), "V".into())));
    assert_eq!(sent[2].method, "POST");
    assert_eq!(sent[2].body.as_deref(), Some("a=1"));
    run(&mut js, "c.abort()");
    for (request, body) in sent.iter().zip(["one", "{\"k\":\"kv\"}", "three", ""]) {
        js.complete_fetch(
            request.id,
            Ok(FetchResponse {
                status: 200,
                url: request.url.clone(),
                headers: vec![("x-a".into(), "h".into())],
                body: body.into(),
            }),
        );
    }
    js.run_until_idle(LONG);
    assert_eq!(
        run(&mut js, "log.join()"),
        "1,AbortError,2,3,4,one,h,kv,5,three,true"
    );
    run(&mut js, "log = []; m = new MessageChannel(); m.port1.onmessage = (e) => log.push(e.data.a); m.port2.postMessage({ a: 1 }); s = new ReadableStream({ start(c) { c.enqueue(new TextEncoder().encode('st')); c.close() } }); new Response(s).text().then((t) => log.push(t)); requestIdleCallback((d) => log.push(d.didTimeout)); new WebSocket('wss://example.com').onclose = (e) => log.push(e.code); 0");
    host.0.borrow_mut().now += 10.0;
    js.run_until_idle(LONG);
    assert_eq!(run(&mut js, "log.sort().join()"), "1,1006,false,st");
    assert!(
        host.0.borrow().errors.is_empty(),
        "{:?}",
        host.0.borrow().errors
    );
}

#[test]
fn style_sheets() {
    let (mut js, _) = page("<style>a { color: red } @media print { b { top: 0 } }</style>");
    check(
        &mut js,
        &[
            ("s = document.styleSheets[0]; [s.cssRules.length, s.cssRules[0].selectorText, s.cssRules[0].style.color, s.cssRules[1].cssRules.length].join()", "2,a,red,1"),
            ("s.insertRule('i{left:1px}', 2); s.deleteRule(0); s.ownerNode.textContent.includes('i{left:1px}') && !s.ownerNode.textContent.includes('red')", "true"),
            ("n = new CSSStyleSheet(); n.replaceSync('p{top:1px}'); document.adoptedStyleSheets = [n]; document.head.lastChild.textContent", "p{top:1px}"),
        ],
    );
}

#[test]
fn walking() {
    let (mut js, _) = page("<div id=d>a<!--c--><b>d<i>e</i></b></div>");
    check(
        &mut js,
        &[
            ("d = document.getElementById('d'); w = document.createTreeWalker(d, 5); r = []; while (w.nextNode()) r.push(w.currentNode.nodeName); r.join()", "#text,B,#text,I,#text"),
            ("w.previousNode().nodeName + w.parentNode().nodeName", "IB"),
            ("d.compareDocumentPosition(d.lastChild) + ',' + d.lastChild.compareDocumentPosition(d.firstChild)", "20,2"),
            ("d.isEqualNode(d.cloneNode(true))", "true"),
            ("g = document.createRange(); g.setStart(d.firstChild, 0); g.setEnd(d.lastChild.firstChild, 1); `${g}`", "ad"),
            ("d.append('x', 'y'); d.normalize(); d.lastChild.data", "xy"),
        ],
    );
}

#[test]
fn modules() {
    let (mut js, host) = page("<script type=module></script>");
    let node = js.with_document(|d| {
        d.descendants(d.root())
            .find(|&n| d.tag(n) == Some(lean_dom::atoms::SCRIPT))
            .unwrap()
    });
    js.set_import_map(r#"{"imports": {"lib": "/lib.js", "pkg/": "/packages/"}}"#)
        .unwrap();
    let script = js.add_module_script(
        node,
        "https://example.com:8080/a/b",
        Some("import { a } from './m.js'; import lib from 'lib'; globalThis.out = a + lib + import.meta.url; import('pkg/dyn.js').then((m) => { globalThis.out += m.default })"),
    );
    assert!(!js.is_module_ready(&script));
    let mut order = Vec::new();
    for _ in 0..4 {
        for module in js.take_module_requests() {
            let url = &module.url;
            let source = match url.rsplit('/').next().unwrap() {
                "m.js" => "import './leaf.js'; export const a = 'A'",
                "lib.js" => "export default 'L'",
                "leaf.js" => "globalThis.leaf = 1",
                "dyn.js" => "export default 'D'",
                other => panic!("{other}"),
            };
            order.push(url.clone());
            js.complete_module(&module, Ok(ModuleSource::script(url, source)));
        }
        if order.len() == 3 {
            assert!(js.is_module_ready(&script));
            js.run_module(&script).unwrap();
        }
    }
    assert_eq!(order.len(), 4, "{order:?}");
    assert_eq!(
        run(&mut js, "out + leaf"),
        "ALhttps://example.com:8080/a/bD1"
    );
    let broken = js.add_module_script(node, "https://example.com/x.js", None);
    js.take_module_requests();
    js.complete_module(&ModuleRequest::script("https://example.com/x.js"), Err("404".into()));
    assert!(js.is_module_ready(&broken));
    let error = js.run_module(&broken).unwrap_err();
    assert!(error.message.contains("404"), "{error}");
    assert!(host.0.borrow().errors.is_empty());
}

/// A refused array buffer is an exception, not the end of the script, also
/// when it happens often.
#[test]
fn refused_array_buffers() {
    let config = lean_js::JsConfig {
        max_old_space: Some(64 << 20),
        max_array_buffers: 1 << 20,
        ..Default::default()
    };
    let (mut js, _) = common::page_with(config, "");
    let source = "n = 0; for (let i = 0; i < 40; i++) try { new ArrayBuffer(1e8) } catch (e) { n += e instanceof RangeError } n";
    for _ in 0..2 {
        assert_eq!(js.eval(source, "").unwrap().to_string(), "40");
    }
    let full = js.eval("a = []; for (;;) a.push(new Array(1e4).fill({}))", "");
    assert_eq!(full.unwrap_err().kind, lean_js::JsErrorKind::OutOfMemory);
    assert_eq!(js.eval("a = null; 1 + 1", "").unwrap().to_string(), "2");
}

#[test]
fn shadow_trees_decide_what_shows() {
    let (mut js, _) =
        page("<x-a id=a>text<p id=p>p</p><i id=i slot=menu>m</i></x-a><x-b id=b>stays</x-b>");
    check(
        &mut js,
        &[
            ("a.attachShadow({ mode: 'open' }).innerHTML = '<div><slot></slot></div><slot name=menu hidden></slot>'; b.attachShadow({ mode: 'open' }); 1", "1"),
        ],
    );
    js.hide_unslotted();
    check(
        &mut js,
        &[
            (
                "a.textContent + b.textContent + p.hasAttribute('style')",
                "textpmstaysfalse",
            ),
            ("i.getAttribute('style')", ";display:none !important"),
        ],
    );
}

#[test]
fn geometry_and_svg() {
    let (mut js, _) = page("<svg id=s class=icon><use id=u xlink:href='#x'/></svg>");
    check(
        &mut js,
        &[
            ("s.className instanceof SVGAnimatedString && s.className.baseVal", "icon"),
            ("s.classList.add('big'); s.getAttribute('class') + u.href.baseVal", "icon big#x"),
            ("u.getAttribute('xlink:href') + u.hasAttribute('xlink:href') + u.hasAttribute('href') + u.attributes[1].name", "#xtruefalsexlink:href"),
            ("String(new DOMMatrix())", "matrix(1, 0, 0, 1, 0, 0)"),
            ("m = new DOMMatrix('translate(10px, 5px) scale(2)'); [m.a, m.d, m.e, m.m42, m.is2D].join()", "2,2,10,5,true"),
            ("p = m.transformPoint({ x: 1, y: 1 }); [p.x, p.y].join()", "12,7"),
            ("m.multiply(m.inverse()).isIdentity", "true"),
            ("m.translateSelf(1).e + new WebKitCSSMatrix('none').a", "13"),
            ("new DOMMatrix([1, 2, 3, 4, 5, 6]).toString()", "matrix(1, 2, 3, 4, 5, 6)"),
            ("Object.create(CDATASection.prototype) instanceof Text", "true"),
        ],
    );
}

#[test]
fn microtasks_see_the_current_script() {
    let (mut js, _) = page("<script id=s></script>");
    let node = js.with_document(|doc| {
        doc.descendants(doc.root())
            .find(|&n| doc.tag(n) == Some(lean_dom::atoms::SCRIPT))
            .unwrap()
    });
    js.run_script(
        node,
        "Promise.resolve().then(() => { seen = document.currentScript?.id })",
        "",
    )
    .unwrap();
    check(&mut js, &[("seen + document.currentScript", "snull")]);
}

#[test]
fn builtin_text_preserves_page_source() {
    let (mut js, _) = page("");
    let result = js.eval(
        r#"(() => {
          const text = Function.prototype.toString;
          function pageFn( x ) { /* keep */ return x }
          const bound = pageFn.bind(null);
          Object.defineProperty(pageFn, 'name', { get() { throw 1 } });
          const getter = Object.getOwnPropertyDescriptor;
          const proxy = new Proxy(pageFn, { get() { throw 2 } });
          Reflect.apply = Object.defineProperty = () => { throw 3 };
          try { text.call(null); return false } catch (e) { if (!(e instanceof TypeError)) return false }
          return text.call(pageFn) === 'function pageFn( x ) { /* keep */ return x }'
            && text.call(proxy) === 'function () { [native code] }'
            && text.call(bound) === 'function () { [native code] }'
            && text.call(text) === 'function toString() { [native code] }'
            && text.call(Event.prototype.preventDefault) === 'function preventDefault() { [native code] }'
            && text.call(getter(Event.prototype, 'type').get) === 'function get type() { [native code] }'
            && text.call(getter(window, 'screen').set) === 'function set screen() { [native code] }'
            && String(AbortController) === 'function AbortController() { [native code] }';
        })()"#,
        "lean_js:prelude",
    );
    assert_eq!(result.unwrap().to_string(), "true");
}

#[test]
fn builtin_text_keeps_computed_names() {
    let (mut js, _) = page("");
    let result = run(
        &mut js,
        r#"(() => {
          const { get, set } = Object.getOwnPropertyDescriptor(window, 'screen');
          const functions = [Screen, VisualViewport, Image, get, set];
          for (const f of functions) Object.defineProperty(f, 'name', { get() { throw 1 } });
          return functions.map(String).join('|');
        })()"#,
    );
    assert_eq!(
        result,
        concat!(
            "function Screen() { [native code] }|function VisualViewport() { [native code] }|",
            "function Image() { [native code] }|function get screen() { [native code] }|",
            "function set screen() { [native code] }"
        )
    );
}

#[test]
fn window_attributes_keep_their_getters_until_replaced() {
    let (mut js, _) = page("");
    let result = run(
        &mut js,
        r#"(() => {
          const own = Object.getOwnPropertyDescriptor;
          const readOnly = 'customElements history navigator isSecureContext crossOriginIsolated trustedTypes crypto indexedDB localStorage sessionStorage cookieStore caches';
          const replaceable = 'navigation locationbar menubar personalbar scrollbars statusbar toolbar status opener origin screen innerWidth innerHeight visualViewport screenX screenY outerWidth outerHeight devicePixelRatio clientInformation screenLeft screenTop scheduler performance frames self';
          for (const list of [readOnly, replaceable]) for (const key of list.split(' ')) {
            const d = own(window, key);
            if (!d?.enumerable || !d.configurable || 'value' in d || d.get?.name !== 'get ' + key) return key;
            const original = d.get.call(undefined);
            if (original !== window[key] || own(window, key).get !== d.get) return key + ' read';
            if (list === readOnly) {
              if (d.set !== undefined || Reflect.set(window, key, 42)) return key + ' readonly';
            } else {
              if (d.set?.name !== 'set ' + key) return key + ' setter';
              window[key] = 42;
              const after = own(window, key);
              if (!after.writable || !after.enumerable || !after.configurable ||
                  after.value !== 42 || d.get() !== original) return key + ' replace';
            }
          }
          return 'ok';
        })()"#,
    );
    assert_eq!(result, "ok");
}

#[test]
fn globals_made_on_first_use_look_like_the_others() {
    let (mut js, _host) = page("<p>x");
    check(
        &mut js,
        &[
            (
                "const d = Object.getOwnPropertyDescriptor(window, 'URL'); [typeof d.value, d.writable, d.enumerable, d.configurable].join()",
                "function,true,false,true",
            ),
            (
                "const n = Object.getOwnPropertyDescriptor(window, 'navigator'); [typeof n.get, n.set, n.enumerable, n.get() === navigator].join()",
                "function,,true,true",
            ),
            ("'Blob' in window && Object.keys(window).includes('localStorage')", "true"),
            // What the page puts there stays, and the engine keeps its own.
            ("Headers = 5; Headers", "5"),
            ("new Response('a', { headers: { b: 'c' } }).headers.get('b')", "c"),
            ("String(Response.redirect('https://o.example/y').body)", "null"),
            ("delete window.Range; typeof Range + document.createRange().collapsed", "undefinedtrue"),
            ("new File([], 'a') instanceof Blob && new Request('/x') instanceof Request", "true"),
            ("localStorage === localStorage && screen === window.screen", "true"),
            ("new WheelEvent('wheel', { deltaY: 3 }) instanceof MouseEvent", "true"),
        ],
    );
}

/// `url`'s own setters could leave a URL that made the next look at it panic.
#[test]
fn url_setters_survive_anything() {
    let (mut js, _) = page("<a id=a href=x>");
    let source = "
      const values = ['', '/', '//', '\\\\', ':', '@', '?', '#', ' ', '\\t', '..', '/..//p', '%', '[', '[::1]', 'C|', 'x:1', 'a@b', 'localhost', '99999', '\\0', '\\ud800', 'xn--'];
      const names = ['protocol', 'username', 'password', 'host', 'hostname', 'port', 'pathname', 'search', 'hash'];
      const starts = ['http://u:p@h:1/a?q#f', 'file:///C:/x', 'file://h/', 'a://h', 'a:/b', 'a:/.//b', 'a:b  #x', 'javascript:1'];
      let count = 0;
      for (const start of starts) for (const n of names) for (const v of values) for (const m of names) {
        const u = new URL(start);
        u[n] = v;
        u[m] = values[count++ % values.length];
        if (new URL(u.href).href !== u.href) throw new Error([start, n, v, m, u.href].join(' '));
      }
      for (const v of values) for (const n of names) { a[n] = v; a.host; }
      count";
    assert_eq!(run(&mut js, source), "14904");
    check(
        &mut js,
        &[
            ("u = new URL('a://h/p'); u.hostname = ''; u.pathname = '//x'; u.host = 'b'; u.href", "a://b//x"),
            ("b = document.createElement('a'); b.href = 'http://f:b/'; [b.protocol, b.host, b.href].join()", ":,,http://f:b/"),
            ("p = new URLSearchParams('a=1&b=2&c=3'); r = []; for (const [k] of p) { p.delete('b'); r.push(k) } r.join()", "a,c"),
            ("new URLSearchParams({ '\\ud800x': 1, '\\ufffdx': 2 }).toString()", "%EF%BF%BDx=2"),
            ("Object.prototype.toString.call(p.keys())", "[object URLSearchParams Iterator]"),
        ],
    );
}

#[test]
fn nodes_from_constructors() {
    let (mut js, _) = page("<p id=p></p>");
    check(
        &mut js,
        &[
            ("[new Text().data, new Text(undefined).data, new Text(null).data, new Comment(1).data].join('|')", "||null|1"),
            ("class T extends Text { get x() { return 1 } }; t = new T('a'); p.append(t); [t.x, p.firstChild === t, t.ownerDocument === document, p.textContent].join()", "1,true,true,a"),
            ("f = new DocumentFragment(); f.append(new Comment('c'), 'd'); p.replaceChildren(f); p.innerHTML", "<!--c-->d"),
            ("d = new Document(); d.append(d.createElement('Root')); [d.documentElement.localName, d.URL, d.contentType, d instanceof XMLDocument].join()", "Root,about:blank,application/xml,false"),
            ("tries = [() => Text('a'), () => new Text(Symbol()), () => new CharacterData(), () => new Node(), () => new Element(), () => Reflect.construct(Text, [], Comment).constructor.name]; tries.map((f) => { try { return f() } catch (e) { return e.name } }).join()", "TypeError,TypeError,TypeError,TypeError,TypeError,Comment"),
            ("[DOMException.ABORT_ERR, new DOMException().DATA_CLONE_ERR, new DOMException('', 'AbortError').code].join()", "20,25,20"),
        ],
    );
}

#[test]
fn observables() {
    let (mut js, _) = page("<p id=p></p>");
    check(
        &mut js,
        &[
            ("out = []; o = new Observable((s) => { s.addTeardown(() => out.push('t')); s.next(1); s.next(2); s.next(3); s.complete(); s.next(4) }); o.map((x) => x * 2).filter((x) => x > 2).take(1).subscribe({ next: (v) => out.push(v), complete: () => out.push('c') }); out.join()", "4,t,c"),
            ("out = []; Observable.from([1, 2]).flatMap((x) => [x, x]).drop(1).subscribe((v) => out.push(v)); out.join()", "1,2,2"),
            ("out = []; c = new AbortController(); p.when('x').subscribe((e) => out.push(e.type), { signal: c.signal }); p.dispatchEvent(new Event('x')); c.abort(); p.dispatchEvent(new Event('x')); out.join()", "x"),
            ("out = []; p.when('a').takeUntil(p.when('b')).subscribe({ next: () => out.push('a'), complete: () => out.push('end') }); for (const t of ['a', 'b', 'a']) p.dispatchEvent(new Event(t)); out.join()", "a,end"),
            // What goes wrong ends it, and is not lost.
            ("out = []; Observable.from([1, 2]).map(() => { throw 'bad' }).catch((e) => [e, 'after']).subscribe((v) => out.push(v)); out.join()", "bad,after"),
            ("try { Observable.from(1) } catch (e) { e.name }", "TypeError"),
            // A source without end, left by a teardown that unsubscribes.
            ("n = 0; new Observable((s) => { while (s.active) s.next(n++) }).take(1000).subscribe(); n", "1000"),
            ("done = []; Promise.all([Observable.from([1, 2, 3]).toArray(), Observable.from([1, 2, 3]).reduce((a, b) => a + b), Observable.from([]).first().catch((e) => e.name), Observable.from([1, 5]).find((x) => x > 2), Observable.from((async function* () { yield 7 })()).last()]).then((r) => done = r); 1", "1"),
        ],
    );
    js.run_until_idle(std::time::Duration::from_secs(1));
    assert_eq!(run(&mut js, "JSON.stringify(done)"), "[[1,2,3],6,\"RangeError\",5,7]");
}

/// Checks that come before anything changes.
#[test]
fn replacing_and_inserting() {
    let (mut js, _) = page("<div id=d><p id=a>x</p><p id=b></p></div>");
    check(
        &mut js,
        &[
            ("bad = (f) => { try { f(); return 'ok' } catch (e) { return e.name } }; r = document.createRange(); r.setStart(d, 1); r.setEnd(d, 2); 1", "1"),
            ("[bad(() => a.replaceChild(d, a.firstChild)), bad(() => a.replaceChild(document, a.firstChild)), a.textContent, bad(() => a.replaceChild(a, a)), bad(() => a.firstChild.insertBefore(b, b)), bad(() => d.insertBefore(b, document.body))].join()", "HierarchyRequestError,HierarchyRequestError,x,HierarchyRequestError,HierarchyRequestError,NotFoundError"),
            ("d.replaceChild(b, b); [d.children.length, d.lastChild === b, r.startOffset, r.endOffset].join()", "2,true,1,1"),
            ("i = document.implementation.createHTMLDocument('t'); [bad(() => i.append(i.createElement('p'))), bad(() => i.append('text')), bad(() => i.replaceChild(i.createElement('x'), i.documentElement)), i.documentElement.localName].join()", "HierarchyRequestError,HierarchyRequestError,ok,x"),
            ("t = a.firstChild; r.setStart(t, 1); t.data = t.data; r.startOffset", "0"),
            ("a.className = ' x  y x '; a.classList.add('x'); a.className", "x y"),
            ("bad(() => document.dispatchEvent(document.createEvent('Event')))", "InvalidStateError"),
        ],
    );
}

/// Objects that are asked for names of elements have ordinary properties too, also those
/// that are set after optimized code has found nothing under the name.
#[test]
fn properties_that_come_later_are_found() {
    let (mut js, host) = page("<form id=f><input name=a></form><p id=p>x</p>");
    run(
        &mut js,
        "f = document.getElementById('f'); all = f.children;
         // Many properties, one less: those are in a dictionary then.
         for (const o of [document, f, all]) { for (let i = 0; i < 300; i++) o['k' + i] = i; delete o.k7; }
         made = (o, name) => {
           const get = new Function('o', `return o.${name}`), has = new Function('o', `return '${name}' in o`);
           const own = new Function('o', `o.${name} || (o.${name} = 'set'); return o.${name}`);
           for (let i = 0; i < 5000; i++) { const e = document.createElement('p'); get(e); has(e); own(e); }
           const before = [];
           for (let i = 0; i < 5; i++) before.push(get(o), has(o));
           return [...new Set(before), own(o), get(o), has(o)].join();
         }; 0",
    );
    check(
        &mut js,
        &[
            ("made(document, 'late1')", ",false,set,set,true"),
            ("made(f, 'late2')", ",false,set,set,true"),
            ("made(all, 'late3')", ",false,set,set,true"),
            ("made(window, 'late4')", ",false,set,set,true"),
            ("[f.a.name, f.a === f.elements.a, 'a' in f].join()", "a,true,true"),
        ],
    );
    assert!(host.0.borrow().errors.is_empty());
}

#[test]
fn select_length_is_an_unsigned_long() {
    let (mut js, _host) = page("<select><option>a<option>b<option>c</select>");
    check(
        &mut js,
        &[
            ("s = document.querySelector('select'); s.length = -1; s.length", "3"),
            ("s.length = '4294967298.9'; s.length", "2"),
            ("s.length = 1.5; s.length + s.options[0].textContent", "1a"),
            ("try { s.length = 1n } catch (e) { e.name }", "TypeError"),
            ("s.length = Infinity; s.length", "0"),
        ],
    );
}

#[test]
fn options_are_one_list_that_goes_along() {
    let (mut js, host) = page(
        "<form id=f><select id=s name=s><option>a<option value=2 selected>b<optgroup label=g><option id=c>c</optgroup></select><input type=checkbox id=k checked><output id=o>q</output></form><progress id=p></progress><label for=p>l</label>",
    );
    check(
        &mut js,
        &[
            ("s = document.getElementById('s'); l = s.options; [l === s.options, l.length, l[1].value, s[2].id, 2 in s, 3 in s, s[3], l.selectedIndex, l.namedItem('c') === s[2]].join()", "true,3,2,c,true,false,,1,true"),
            ("l.add(new Option('n')); l[l.length] = new Option('z'); s[0] = new Option('0'); [...l].map((e) => e.text).join('') + s.length", "0bcnz5"),
            ("l.length = 7; const n = s.length; s.length = 3; s[2] = null; n + [...s].map((e) => e.text).join('')", "70b"),
            ("s.length = 4e9; l.length + (() => { try { l[0] = 1 } catch (e) { return e.name } })()", "2TypeError"),
            // What script chooses is no default.
            ("s.selectedIndex = '0'; [s.value, l[1].defaultSelected, l[0].defaultSelected, s.selectedOptions.length, s.selectedOptions.item(0).text].join()", "0,true,false,1,0"),
            ("k = document.getElementById('k'); o = document.getElementById('o'); k.checked = false; o.value = 'r'; [k.defaultChecked, o.defaultValue, o.value].join()", "true,q,r"),
            ("document.getElementById('f').reset(); [s.value, k.checked, o.value].join()", "2,true,q"),
            // Nothing is chosen, until something is marked.
            ("s.selectedIndex = -1; const none = s.value + s.selectedIndex; l[0].setAttribute('selected', ''); none + s.selectedIndex", "-10"),
            ("f = document.getElementById('f'); [f[0] === s, f[1] === k, 2 in f, 3 in f, f[3], f.length, f.elements.s === s].join()", "true,true,true,false,,3,true"),
            ("document.getElementById('p').labels[0].textContent", "l"),
            ("t = document.createElement('table'); t.innerHTML = '<caption></caption><colgroup></colgroup><tbody></tbody><tfoot></tfoot>'; t.createTHead(); t.createTBody(); [...t.children].map((e) => e.localName).join()", "caption,colgroup,thead,tbody,tbody,tfoot"),
        ],
    );
    assert!(host.0.borrow().errors.is_empty());
}

#[test]
fn page_sequences_use_their_own_iterators() {
    let (mut js, _host) = page("");
    check(
        &mut js,
        &[
            (
                "pair = []; pair[Symbol.iterator] = function* () { yield 'x'; yield 'yes' };
                 pairs = []; pairs[Symbol.iterator] = function* () { yield pair };
                 new Headers(pairs).get('x')",
                "yes",
            ),
            ("new URLSearchParams(pairs).toString()", "x=yes"),
            ("data = new FormData(); data.append('x', 'yes'); new URLSearchParams(data.entries()).toString()", "x=yes"),
            ("matrix = []; matrix[Symbol.iterator] = function* () { yield* [1, 0, 0, 1, 7, 0] }; new DOMMatrix(matrix).e", "7"),
            ("new Blob(pair).size + ':' + new File(pair, 'f').size", "4:4"),
            (
                "buf = new ArrayBuffer(4); transfers = [];
                 transfers[Symbol.iterator] = function* () { yield buf };
                 structuredClone(buf, {transfer: transfers}).byteLength + ':' + buf.byteLength",
                "4:0",
            ),
            (
                "copy = new Response(null, {headers: pairs}); parts = []; parts[Symbol.iterator] = function* () { yield 'ok' };
                 original = Array.prototype[Symbol.iterator];
                 try {
                   Array.prototype[Symbol.iterator] = () => { throw Error('internal array') };
                   fd = new FormData(); fd.append('a', new Blob(parts)); copy.clone().headers.get('x') + fd.get('a').size
                 } finally { Array.prototype[Symbol.iterator] = original }",
                "yes2",
            ),
        ],
    );
}

#[test]
fn synchronous_xhr_settings_and_failure() {
    let (mut js, _) = page("");
    let got = run(&mut js, r#"
        const x = new XMLHttpRequest(), errors = [];
        const attempt = f => { try { f() } catch (e) { errors.push(e.name) } };
        x.timeout = 1;
        attempt(() => x.open('GET', '/', false));
        x.timeout = 0;
        x.open('GET', '/', false);
        attempt(() => x.timeout = 1);
        attempt(() => x.responseType = 'json');
        x.onerror = () => errors.push('event');
        attempt(() => x.send());
        errors.join() + '/' + x.readyState + '/' + x.status
    "#);
    assert_eq!(got, "InvalidAccessError,InvalidAccessError,InvalidAccessError,NetworkError/4/0");
}

/// The functions of the prelude say that they are native. So they are not in the stack of an error.
#[test]
fn the_stack_of_an_error_has_no_frames_of_the_prelude() {
    let (mut js, _) = page("<p>x");
    js.eval(
        "var stacks = (f) => { try { f() } catch (e) { return e.stack } return 'none' };
         function mine(f) { return f() }",
        "page.js",
    )
    .unwrap();
    check(
        &mut js,
        &[
            // A getter without its object, a constructor, a method of a node and one of the window.
            ("[() => Navigator.prototype.userAgent, () => new Navigator(), () => document.querySelector('!!'), () => atob('*')].every((f) => { const s = stacks(() => mine(f)); return s.includes('at mine (page.js:2') && !s.includes('lean_js') })", "true"),
            ("stacks(() => { throw new RangeError('far') }).split('\\n')[0]", "RangeError: far"),
            ("stacks(() => { throw new Error('') }).split('\\n')[0]", "Error"),
            ("stacks(() => atob('*')).startsWith('InvalidCharacterError: ')", "true"),
            ("const o = {}; Error.captureStackTrace(o); o.stack.startsWith('Error\\n    at ')", "true"),
            ("class Own extends Error { get name() { throw 1 } } stacks(() => { throw new Own('m') }).startsWith('Error: m\\n')", "true"),
            // What the page puts there is asked, and gets none of them to see either.
            ("Error.prepareStackTrace = (e, sites) => [e.message, sites.every((s) => s.getFileName() !== 'lean_js:prelude'), sites.length > 1]; stacks(() => mine(() => atob('*'))).slice(1).join()", "true,true"),
            ("Error.prepareStackTrace = () => { throw 1 }; stacks(() => { throw new Error('m') }).startsWith('Error: m\\n')", "true"),
            ("delete Error.prepareStackTrace; typeof stacks(() => { throw new Error('m') })", "string"),
        ],
    );
}
