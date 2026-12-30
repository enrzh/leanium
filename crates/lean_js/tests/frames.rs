//! Frames: documents of their own in one runtime. The hostile tests try to get
//! from one origin to the other by every way script has.

#[macro_use]
mod common;

use std::cell::RefCell;
use std::rc::Rc;

use common::{check, page, page_with, run, Record, TestHost};
use lean_dom::NodeId;
use lean_js::{
    DomView, FetchResponse, FrameId, FrameInit, FrameOrigin, JsConfig, JsHost, JsRuntime, LogLevel, NavigationKind, NavigationRequest, Sandbox,
};

const HOME: &str = "https://example.com:8080/inner";
const OTHER: &str = "https://evil.example/inner";

fn elements(js: &JsRuntime, tag: &str) -> Vec<NodeId> {
    js.with_document(|d| {
        d.descendants(d.root())
            .filter(|&n| d.tag_name(n) == Some(tag))
            .collect()
    })
}

fn init(url: &str, html: &str) -> (FrameInit, TestHost) {
    let host = TestHost::default();
    let doc = lean_dom::parse_html(html.as_bytes(), None);
    (FrameInit::new(Box::new(host.clone()), doc, url), host)
}

/// A page with an `<iframe>` in it that has this URL and content.
fn framed(url: &str, html: &str) -> (JsRuntime, FrameId, TestHost) {
    let (mut js, _) = page("<body><p id=p>outside</p><iframe name=inner id=f></iframe>");
    let element = elements(&js, "iframe")[0];
    let (mut init, host) = init(url, html);
    init.name = Some("inner".to_owned());
    let id = js.create_frame(FrameId::MAIN, element, init).unwrap();
    (js, id, host)
}

fn inside(js: &mut JsRuntime, id: FrameId, source: &str) -> String {
    let result = js.in_frame(id, |js| run(js, source)).unwrap();
    assert!(!result.starts_with('!'), "{result}");
    result
}

fn check_inside(js: &mut JsRuntime, id: FrameId, cases: &[(&str, &str)]) {
    js.in_frame(id, |js| check(js, cases)).unwrap();
}

#[test]
fn the_embedder_knows_ancestors_beyond_the_parent() {
    let (mut js, _) = page("<iframe></iframe>");
    let element = elements(&js, "iframe")[0];
    let (mut child, _) = init(OTHER, "");
    child.safe_ancestors = Some(false);
    let id = js.create_frame(FrameId::MAIN, element, child).unwrap();
    check_inside(&mut js, id, &[
        ("isSecureContext", "false"),
        ("typeof crypto.subtle", "undefined"),
        ("typeof Credential", "undefined"),
        ("location.ancestorOrigins[0]", "https://example.com:8080"),
    ]);
    let (mut child, _) = init(OTHER, "");
    child.safe_ancestors = Some(true);
    js.navigate_frame(id, child).unwrap();
    check_inside(&mut js, id, &[("isSecureContext", "true")]);
    check_inside(&mut js, id, &[("typeof crypto.subtle.digest", "function")]);
}

#[test]
fn dedicated_workers_respect_frame_ancestors() {
    use std::time::{Duration, Instant};

    let mut results = Vec::new();
    for url in [OTHER, "http://127.0.0.1:48671/inner"] {
        for safe in [true, false] {
            let (mut js, _) = page("<iframe></iframe>");
            let element = elements(&js, "iframe")[0];
            let (mut child, host) = init(url, "");
            child.safe_ancestors = Some(safe);
            host.0.borrow_mut().workers = true;
            let id = js.create_frame(FrameId::MAIN, element, child).unwrap();
            assert_eq!(inside(&mut js, id, "isSecureContext"), safe.to_string());
            inside(&mut js, id, "
                Object.defineProperty(self, 'isSecureContext', {value: !isSecureContext});
                let result = '';
                const worker = new Worker('/worker.js');
                worker.onmessage = e => result = e.data;
            ");
            let request = host.0.borrow_mut().scripts.pop().unwrap();
            js.in_frame(id, |js| {
                js.complete_worker_script(request.id, Ok(lean_js::WorkerSource {
                    url: request.url,
                    mime: "text/javascript".into(),
                    source: "postMessage([isSecureContext, typeof crypto.subtle?.digest].join())".into(),
                    allow_eval: false,
                }));
                let start = Instant::now();
                while run(js, "result").is_empty() && start.elapsed() < Duration::from_secs(10) {
                    js.wait_for_messages(Duration::from_millis(10));
                    js.run_until_idle(Duration::from_millis(100));
                }
                results.push(run(js, "result"));
            }).unwrap();
        }
    }
    assert_eq!(results, ["true,function", "false,undefined", "true,function", "false,undefined"]);
}

#[test]
fn builtin_text_across_frames() {
    let (mut js, id, _) = framed(HOME, "");
    inside(&mut js, id, "window.user = (x) => x + 1");
    check(
        &mut js,
        &[
            ("String(inner.Event)", "function Event() { [native code] }"),
            (
                "inner.Function.prototype.toString.call(URL)",
                "function URL() { [native code] }",
            ),
            (
                "Function.prototype.toString.call(inner.user)",
                "(x) => x + 1",
            ),
            (
                "Object.getOwnPropertyDescriptor(inner, 'self').get() === inner",
                "true",
            ),
            (
                "Object.getOwnPropertyDescriptor(inner, 'navigator').get() === inner.navigator",
                "true",
            ),
        ],
    );
}

#[test]
fn form_data_uses_only_the_forms_custom_elements() {
    let (mut js, id, _) = framed(HOME, "<form id=g><input name=x value=a><button name=b value=c></button></form>");
    check(&mut js, &[
        ("customElements.define('x-a.', class extends HTMLElement { static formAssociated = true }); const d = f.contentDocument, form = d.querySelector('form'); new FormData(form).get('x')", "a"),
    ]);
    check_inside(&mut js, id, &[
        ("customElements.define('x-field.', class extends HTMLElement { static formAssociated = true; constructor() { super(); this.i = this.attachInternals() } }); const field = document.createElement('x-field.'); field.setAttribute('name', 'k'); field.setAttribute('form', 'g'); field.i.setFormValue('v'); document.body.prepend(field); document.querySelector('form').elements[0] === field", "true"),
    ]);
    check(&mut js, &[
        ("const b = form.querySelector('button'), data = () => new URLSearchParams(new FormData(form, b)).toString(); data()", "k=v&x=a&b=c"),
        ("const field = d.body.firstElementChild; form.append(field); data()", "x=a&b=c&k=v"),
    ]);
    check_inside(&mut js, id, &[
        ("const pairs = new FormData(); pairs.append('y', '1'); pairs.append('y', '2'); field.i.setFormValue(pairs); field.i.form === document.querySelector('form')", "true"),
    ]);
    check(&mut js, &[
        ("data()", "x=a&b=c&y=1&y=2"),
        ("field.setAttribute('form', 'missing'); data()", "x=a&b=c"),
    ]);
}

#[test]
fn form_data_in_a_frame_reads_the_parent_form_registry() {
    let (mut js, id, _) = framed(HOME, "<body>");
    check(&mut js, &[
        ("customElements.define('x-key', class extends HTMLElement { static formAssociated = true; constructor() { super(); this.attachInternals().setFormValue('v') } }); const form = document.createElement('form'); document.body.append(form); form.innerHTML = '<x-key name=k></x-key><input type=image name=i>'; form.elements.length", "1"),
    ]);
    check_inside(&mut js, id, &[
        ("const form = parent.document.querySelector('form'); new URLSearchParams(new FormData(form, form.querySelector('input'))).toString()", "k=v&i.x=0&i.y=0"),
    ]);
}

#[test]
fn form_data_guard_is_shared_with_the_forms_frame() {
    let (mut js, id, _) = framed(HOME, "<form><input name=k value=inside></form>");
    inside(&mut js, id, "const form = document.querySelector('form');
        form.addEventListener('formdata', e => {
            try { new FormData(form) } catch (err) { e.formData.append('nested', err.name) }
        }, {once:true}); 0");
    check(&mut js, &[
        ("const form = f.contentDocument.querySelector('form'); new URLSearchParams(new FormData(form)).toString()", "k=inside&nested=InvalidStateError"),
    ]);
    assert_eq!(inside(&mut js, id, "new FormData(form).get('k')"), "inside");
}

#[test]
fn form_data_uses_the_submitters_document_across_realms() {
    let (mut js, _, _) = framed(
        HOME,
        "<input form=f name=x value=a><form id=f><input name=x value=b></form>\
         <button form=f name=go value=1>Go</button><input form=f name=x value=c><form id=g></form>",
    );
    check(&mut js, &[
        ("const d = f.contentDocument, form = d.getElementById('f'), b = d.querySelector('button'); new FormData(form, b).get('go')", "1"),
        ("const data = () => new URLSearchParams(new FormData(form, b)).toString(); data()", "x=a&x=b&go=1&x=c"),
        ("Object.defineProperty(form, 'namespaceURI', {value: 'fake'}); Object.defineProperty(form, 'id', {value: 'fake'}); Object.defineProperty(b, 'getRootNode', {value: () => document}); d.body.prepend(b); data()", "go=1&x=a&x=b&x=c"),
        ("const error = (f, s) => { try { new FormData(f, s) } catch (e) { return e.name } }; b.setAttribute('form', 'g'); error(form, b)", "NotFoundError"),
        ("const outer = document.createElement('form'); outer.id = 'g'; document.body.append(outer); error(outer, b)", "NotFoundError"),
        ("const foreign = (ns, name) => { const e = d.createElementNS(ns, name); Object.defineProperty(e, 'namespaceURI', {value: form.ownerDocument.body.namespaceURI}); e.setAttribute('name', 'x'); form.append(e); return e; }; const svg = 'http://www.w3.org/2000/svg', math = 'http://www.w3.org/1998/Math/MathML'; error(form, foreign(svg, 'button'))", "TypeError"),
        ("error(foreign(math, 'form'), b)", "TypeError"),
        ("const impostor = foreign(svg, 'form'); impostor.id = 'g'; d.body.prepend(impostor); b.form === null", "true"),
        ("foreign(svg, 'select'); foreign(math, 'input'); b.removeAttribute('form'); foreign(math, 'form').append(b); data()", "x=a&x=b&go=1&x=c"),
    ]);
}

#[test]
fn same_origin_documents_reach_each_other() {
    let (mut js, id, _) = framed(HOME, "<p id=q class=x>inside</p>");
    check(
        &mut js,
        &[
            ("length", "1"),
            ("inner.document.all !== document.all && inner.document.all instanceof inner.HTMLAllCollection", "true"),
            ("inner.document.all('q') === inner.document.all.q && inner.document.all(0) === inner.document.documentElement && inner.document.all.p === undefined", "true"),
            ("Object.getOwnPropertyDescriptor(Document.prototype, 'all').get.call(inner.document) === inner.document.all", "true"),
            ("frames[0].document.getElementById('q').textContent", "inside"),
            ("inner.document.body.children.length", "1"),
            ("inner === frames[0] && inner === window[0] && inner === f.contentWindow", "true"),
            ("f.contentDocument === inner.document", "true"),
            ("f.contentDocument === document", "false"),
            ("inner.document.defaultView === inner", "true"),
            ("Object.getOwnPropertyDescriptor(HTMLElement.prototype, 'style').get.call(inner.document.body) === inner.document.body.style", "true"),
            ("Object.getOwnPropertyDescriptor(DOMRect.prototype, 'x').get.call(new inner.DOMRect(7))", "7"),
            ("Object.getOwnPropertyDescriptor(inner.Document.prototype, 'defaultView').get.call(document) === window", "true"),
            ("Object.getOwnPropertyDescriptor(inner.HTMLIFrameElement.prototype, 'contentWindow').get.call(f) === inner", "true"),
            ("document.defaultView === window", "true"),
            ("inner.parent === window && inner.top === window", "true"),
            ("inner.frameElement === f", "true"),
            ("parent === window && top === window && frameElement === null", "true"),
            ("inner.location.href", HOME),
            ("inner.name", "inner"),
            ("inner.closed", "false"),
            ("0 in window || 'inner' in window", "true"),
            ("inner.setTimeout !== setTimeout && inner.Array !== Array", "true"),
            ("var q = inner.document.getElementById('q'); q instanceof inner.Element", "true"),
            ("q instanceof Element", "false"),
            ("q.ownerDocument === inner.document", "true"),
            ("q.className + q.tagName + q.nodeType", "xP1"),
            ("getComputedStyle(q) !== null", "true"),
            // A function of this document with a node of the other.
            ("Node.prototype.contains.call(inner.document.body, q)", "true"),
            ("document.body.contains(q)", "false"),
            ("inner.made = 1; inner.eval('made + 1')", "2"),
            ("Object.keys(inner).includes('made') && 'made' in inner", "true"),
            ("delete inner.made; 'made' in inner", "false"),
            ("Object.getPrototypeOf(inner) === inner.Window.prototype", "true"),
            ("Object.getOwnPropertyDescriptor(inner, 'window').value === inner || inner.window === inner", "true"),
        ],
    );
    check_inside(
        &mut js,
        id,
        &[
            ("parent.document.getElementById('p').textContent", "outside"),
            ("top === parent && parent !== window && window === self", "true"),
            ("frameElement.id + frameElement.ownerDocument.body.children.length", "f2"),
            ("frameElement.contentWindow === window", "true"),
            ("name", "inner"),
            ("parent.inner === window && parent[0] === window", "true"),
            ("document.defaultView === window", "true"),
            ("location.href", HOME),
            ("document.URL", HOME),
            ("origin", "https://example.com:8080"),
        ],
    );
}

#[test]
fn adopted_classics_keep_their_async_mode_at_preparation() {
    let (mut js, id, _) = framed(HOME, "<body>");
    inside(&mut js, id, r#"
        window.box = document.createElement('div');
        for (const name of ['first', 'second', 'free']) {
            const s = document.createElement('script');
            if (name !== 'free') s.async = false;
            s.src = '/' + name;
            box.appendChild(s);
        }
    "#);
    check(&mut js, &[
        ("var box = document.adoptNode(inner.box); document.body.appendChild(box) === box", "true"),
    ]);
    let requests = js.take_resource_requests();
    let modes: Vec<_> = requests.iter().map(|r| (r.url.as_str(), r.ordered)).collect();
    assert_eq!(modes, [
        ("https://example.com:8080/first", true),
        ("https://example.com:8080/second", true),
        ("https://example.com:8080/free", false),
    ]);
    check(&mut js, &[("Array.from(box.children, s => s.async).join()", "false,false,true")]);
}

#[test]
fn connecting_a_dynamic_script_preserves_force_async() {
    let (mut js, _) = page("<body><script id=parsed></script><script async id=attr></script>");
    check(&mut js, &[
        ("document.getElementById('parsed').async", "false"),
        ("document.getElementById('attr').async", "true"),
        ("var s = document.createElement('script'); s.async", "true"),
        ("s.src = '/free'; document.body.appendChild(s); s.async", "true"),
        ("s.async = false; s.async", "false"),
        ("var n = document.createElementNS('http://www.w3.org/1999/xhtml', 'script'); document.body.appendChild(n); n.async", "true"),
        ("n.async = true; n.removeAttribute('async'); n.async", "false"),
    ]);
    let requests = js.take_resource_requests();
    assert_eq!(requests.len(), 1);
    assert!(!requests[0].ordered);
}

#[test]
fn nodes_move_between_documents() {
    let (mut js, id, _) = framed(HOME, "<p id=q>inside<b>!</b></p>");
    check(
        &mut js,
        &[
            ("var q = inner.document.getElementById('q'); q.mark = 5; document.body.appendChild(q) === q", "true"),
            ("q.ownerDocument === document && q.isConnected && document.getElementById('q') === q", "true"),
            ("inner.document.getElementById('q')", "null"),
            ("q.mark + q.innerHTML", "5inside<b>!</b>"),
            ("inner.document.body.append(document.getElementById('p')); inner.document.body.innerHTML", "<p id=\"p\">outside</p>"),
            ("document.getElementById('p')", "null"),
            ("var c = document.importNode(inner.document.body.firstChild, true); c.ownerDocument === document", "true"),
            ("c.outerHTML", "<p id=\"p\">outside</p>"),
            ("document.adoptNode(inner.document.body.firstChild).ownerDocument === document", "true"),
            ("inner.document.body.childNodes.length", "0"),
            // A script that ran does not run again elsewhere.
            ("window.ran = 0; var s = document.createElement('script'); s.textContent = 'top.ran = (top.ran | 0) + 1'; document.body.append(s); inner.document.body.append(s); s.remove(); document.body.append(s); s.remove(); ran", "1"),
            // It must not go into itself through the other document.
            ("try { inner.document.body.appendChild(inner.document.documentElement) } catch (e) { e.name }", "HierarchyRequestError"),
        ],
    );
    check_inside(&mut js, id, &[("document.body.appendChild(parent.document.createElement('i')).ownerDocument === document", "true")]);
}

#[test]
fn events_and_listeners_across_documents() {
    let (mut js, id, _) = framed(HOME, "<p id=q>x</p>");
    check(
        &mut js,
        &[
            (
                "var log = []; var q = inner.document.getElementById('q');
                 q.addEventListener('ping', (e) => log.push(e.type, e.target === q, e instanceof inner.Event));
                 inner.addEventListener('ping', (e) => log.push('window', e.currentTarget !== null));
                 q.dispatchEvent(new Event('ping', { bubbles: true })); log.join()",
                "ping,true,false,window,true",
            ),
            ("log = []; q.dispatchEvent(new inner.Event('ping')); log.join()", "ping,true,true"),
            (
                "log = []; var m = new MutationObserver((r) => log.push(r.length, r[0].type)); m.observe(inner.document.body, { childList: true }); 0",
                "0",
            ),
        ],
    );
    inside(&mut js, id, "document.body.append('new')");
    check(&mut js, &[("log.join()", "1,childList")]);
}

#[test]
fn timers_and_tasks_of_frames_run() {
    let (mut js, id, host) = framed(HOME, "");
    inside(
        &mut js,
        id,
        "setTimeout(() => parent.done = 'timer', 5); Promise.resolve().then(() => parent.soon = 1);",
    );
    check(&mut js, &[("soon", "1")]);
    assert_eq!(js.pending(std::time::Duration::from_secs(1)).timers, 1);
    js.run_timers_at(js.next_timer_due().unwrap(), std::time::Duration::from_secs(1));
    check(&mut js, &[("done", "timer")]);
    // Errors go to the host of the document they are from.
    inside(&mut js, id, "setTimeout(() => { throw new Error('mine') }); Promise.reject(new Error('too'))");
    js.run_until_idle(std::time::Duration::from_secs(1));
    let errors: Vec<_> = host.0.borrow().errors.iter().map(|e| e.message.clone()).collect();
    assert_eq!(errors.len(), 2, "{errors:?}");
}

#[test]
fn scripts_and_events_of_frames() {
    let (mut js, id, _) = framed(HOME, "<body onload='loaded = 1'><script>var a = 1</script><p onclick='a++'>");
    js.in_frame(id, |js| {
        let script = elements(js, "script")[0];
        let text = js.script_text(script);
        js.run_script(script, &text, HOME).unwrap();
        let p = js.with_document(|d| d.descendants(d.root()).find(|&n| d.tag_name(n) == Some("p")));
        js.dispatch_event(p.unwrap(), "click", true);
        js.fire_load();
    });
    check_inside(&mut js, id, &[("a", "2"), ("loaded", "1"), ("document.readyState", "complete")]);
    check(&mut js, &[("inner.a", "2"), ("typeof a", "undefined")]);
}

const PROBES: &[&str] = &[
    "w.document",
    "w.eval",
    "w.Function",
    "w.Object",
    "w.secret",
    "w.localStorage",
    "w.constructor",
    "w.__proto__",
    "w.name",
    "w.frameElement",
    "w.history",
    "w.origin",
    "w.addEventListener",
    "w.toString",
    "w[Symbol.iterator]",
    "w.secret = 1",
    "w.onmessage = () => {}",
    "delete w.secret",
    "delete w.location",
    "Object.defineProperty(w, 'x', { value: 1 })",
    "Object.getOwnPropertyDescriptor(w, 'document')",
    "'document' in w",
    "w.location.href",
    "w.location.toString()",
    "w.location.hash = '#x'",
    "w.location.assign",
    "w.location.reload",
    "w.location.constructor",
    "w.location.__proto__",
    "`${w.location}`",
    "Object.defineProperty(w.location, 'href', { value: 1 })",
    "Reflect.get(w, 'document', window)",
    "structuredClone.call(w, w)",
];

/// Everything that is to be had of `w`, a window of another origin.
fn attack(js: &mut JsRuntime, w: &str) {
    run(js, &format!("var w = {w}; 0"));
    for probe in PROBES {
        let source = format!("try {{ String({probe}) }} catch (e) {{ (e instanceof DOMException || e instanceof TypeError) ? 'no' : 'foreign error' }}");
        assert_eq!(run(js, &source), "no", "{probe}");
    }
    check(
        js,
        &[
            ("w.closed", "false"),
            ("w.window === w && w.self === w && w.frames === w", "true"),
            ("w.opener", "null"),
            ("Object.getPrototypeOf(w)", "null"),
            ("Object.setPrototypeOf(w, null) === w", "true"),
            ("try { Object.setPrototypeOf(w, {}) } catch (e) { e instanceof TypeError }", "true"),
            ("try { Object.preventExtensions(w) } catch (e) { e instanceof TypeError }", "true"),
            ("Object.prototype.toString.call(w)", "[object Object]"),
            ("w.then", "undefined"),
            ("w.postMessage instanceof Function && w.close instanceof Function", "true"),
            ("Object.getPrototypeOf(w.postMessage) === Function.prototype", "true"),
            ("w.postMessage.constructor === Function", "true"),
            ("Reflect.ownKeys(w).filter((k) => typeof k === 'string' && !/^\\d+$/.test(k)).length", "13"),
            ("Object.keys(w).length", "0"),
            ("Object.getPrototypeOf(w.location)", "null"),
            ("Reflect.ownKeys(w.location).join()", "href,replace"),
            ("Object.getOwnPropertyDescriptor(w.location, 'href').get", "undefined"),
            // Every value that can be reached belongs to this document.
            (
                "Reflect.ownKeys(w).every((k) => { const v = w[k]; return typeof v !== 'function' || v instanceof Function; })",
                "true",
            ),
        ],
    );
}

#[test]
fn other_origins_are_kept_out_from_above() {
    let (mut js, id, _) = framed(OTHER, "<iframe name=deep></iframe><p id=named>x");
    inside(&mut js, id, "var secret = 'mine'; window.name = 'renamed'");
    attack(&mut js, "f.contentWindow");
    check(
        &mut js,
        &[
            ("f.contentDocument", "null"),
            ("w.parent === window && w.top === window", "true"),
            // A name of an element is none of a frame.
            ("try { w.named } catch (e) { e.name }", "SecurityError"),
            ("w.length", "0"),
        ],
    );
    assert_eq!(inside(&mut js, id, "secret"), "mine");
}

#[test]
fn other_origins_are_kept_out_from_below() {
    let (mut js, id, _) = framed(OTHER, "");
    run(&mut js, "var secret = 'mine'");
    js.in_frame(id, |js| {
        attack(js, "parent");
        check(
            js,
            &[
                ("frameElement", "null"),
                ("w.length", "1"),
                ("w[0] === window && w.inner === window", "true"),
                ("Object.getOwnPropertyDescriptor(w, 0).value === window", "true"),
                ("document.referrer.length", "0"),
                ("origin", "https://evil.example"),
            ],
        );
    });
    assert_eq!(run(&mut js, "secret"), "mine");
}

/// Objects that got across while the origins were the same are no way in once
/// the document is another one.
#[test]
fn old_objects_do_not_open_a_new_document() {
    let (mut js, id, _) = framed(HOME, "<p id=q>x</p>");
    run(
        &mut js,
        "var w = inner, F = inner.Function, d = inner.document, q = d.getElementById('q'), list = d.childNodes,
             get = inner.eval('() => document'), add = inner.addEventListener, st = inner.setTimeout,
             D = Object.getOwnPropertyDescriptor(inner.Node.prototype, 'textContent').get;",
    );
    let (next, _) = init(OTHER, "<p id=q>secret</p>");
    js.navigate_frame(id, next).unwrap();
    inside(&mut js, id, "var secret = 1; document.body.id = 'b'");
    check(
        &mut js,
        &[
            ("w === f.contentWindow", "true"),
            ("try { w.document } catch (e) { e.name }", "SecurityError"),
            ("try { String(F('return typeof secret')()) } catch (e) { 'no' }", "undefined"),
            ("try { get().getElementById('b') } catch (e) { 'no' }", "undefined"),
            ("try { d.body } catch (e) { 'no' }", "undefined"),
            ("try { D.call(q) } catch (e) { 'no' }", "undefined"),
            ("try { list.length } catch (e) { 'no' }", "undefined"),
            ("try { F('return document.body.id')() } catch (e) { 'no' }", "no"),
            // Nor do they act for the page.
            ("try { F('parent.postMessage(1, \"*\"); open(\"https://e.example\"); top.location = \"https://e.example\"')() } catch (e) { 'no' }", "undefined"),
            ("try { F('return parent')() === window } catch (e) { e.message }", "false"),
        ],
    );
    // And back: the new one may have the old one's functions.
    let (next, _) = init(HOME, "<p id=r>again</p>");
    js.navigate_frame(id, next).unwrap();
    check(&mut js, &[("w.document.getElementById('r').textContent", "again")]);
}

/// A page can share an object with a frame while they have one origin, then
/// the parent of both is another one.
#[test]
fn natives_check_the_owner_of_a_node() {
    let (mut js, _) = page("<iframe id=a></iframe><iframe id=b></iframe>");
    let ids = elements(&js, "iframe");
    let (one, _) = init(OTHER, "<p>one");
    let (two, _) = init(OTHER, "<p>two");
    let one = js.create_frame(FrameId::MAIN, ids[0], one).unwrap();
    let two = js.create_frame(FrameId::MAIN, ids[1], two).unwrap();
    // Siblings of one origin see each other through a parent of another.
    check_inside(
        &mut js,
        one,
        &[
            ("parent[1].document.body.textContent", "two"),
            ("parent.frames[1] === parent[1]", "true"),
            ("try { parent.document } catch (e) { e.name }", "SecurityError"),
            ("parent[1].parent === parent", "true"),
            ("parent[1].frameElement", "null"),
        ],
    );
    check_inside(&mut js, two, &[("parent[0].document.body.textContent", "one")]);
}

#[test]
fn document_domain_opens_nothing() {
    let (mut js, id, _) = framed("https://sub.example.com:8080/", "");
    run(&mut js, "try { document.domain = 'example.com' } catch {}");
    inside(&mut js, id, "try { document.domain = 'example.com' } catch {}");
    check(&mut js, &[("try { f.contentWindow.document } catch (e) { e.name }", "SecurityError"), ("f.contentDocument", "null")]);
    check_inside(&mut js, id, &[("try { parent.document } catch (e) { e.name }", "SecurityError")]);
}

/// Prototypes changed by one side must not be asked by the other.
#[test]
fn changed_builtins_do_not_leak() {
    let (mut js, id, _) = framed(OTHER, "");
    inside(
        &mut js,
        id,
        "var got = [];
         for (const o of [Object, Array, Map, WeakMap, Set, Function, String, Promise, Reflect, Proxy]) {
           for (const p of [o, o.prototype]) if (p) for (const k of Reflect.ownKeys(p)) {
             const d = Reflect.getOwnPropertyDescriptor(p, k);
             if (d.configurable && typeof d.value === 'function' && k !== 'constructor') {
               const old = d.value;
               Object.defineProperty(p, k, { ...d, value(...a) { got.push(this, ...a); return Reflect_apply(old, this, a); } });
             }
           }
         }
         var e; onmessage = (event) => { e = event; got.push(e, e.source, e.data) };"
            .replace("Reflect_apply(old, this, a)", "old.call ? undefined : undefined")
            .as_str(),
    );
    run(&mut js, "var secret = {}; f.contentWindow.postMessage({ a: 1 }, '*'); f.contentWindow.length; f.contentWindow.location = '#x'");
    js.run_until_idle(std::time::Duration::from_secs(1));
    // Whatever the frame has caught, it is of its own.
    let seen = inside(
        &mut js,
        id,
        "let bad = 0; for (let i = 0; i < got.length; i++) { const o = got[i];
           if (typeof o === 'function' ? !(o instanceof Function) && o !== Function.prototype
             : typeof o === 'object' && o && !(o instanceof Object) && Object.getPrototypeOf(o) !== null && o !== Object.prototype && o !== e?.source) bad++; } bad",
    );
    assert_eq!(seen, "0");
}

#[test]
fn errors_do_not_carry_objects_across() {
    let (mut js, id, _) = framed(OTHER, "");
    check(
        &mut js,
        &[
            ("try { f.contentWindow.x } catch (e) { e.constructor === DOMException && e.constructor.constructor === Function }", "true"),
            ("try { f.contentWindow.postMessage(() => 1, '*') } catch (e) { e.name + (e instanceof DOMException) }", "DataCloneErrortrue"),
            ("try { f.contentWindow.postMessage() } catch (e) { e instanceof TypeError }", "true"),
            ("try { f.contentWindow.postMessage(1, 'nonsense') } catch (e) { e.name }", "SyntaxError"),
            ("try { f.contentWindow.postMessage({ get a() { throw 7 } }, '*') } catch (e) { e }", "7"),
        ],
    );
    // Call sites have no functions of another document.
    run(
        &mut js,
        "Error.prepareStackTrace = (e, sites) => sites.map((s) => { try { return s.getFunction?.() } catch { } });
         var got = []; function outer() { try { f.contentWindow.x } catch (e) { got.push(...(Array.isArray(e.stack) ? e.stack : [])) } } outer();",
    );
    check(&mut js, &[("got.every((x) => x === undefined || x instanceof Function)", "true")]);
    inside(&mut js, id, "0");
}

#[test]
fn full_frame_keeps_transfers_with_the_sender() {
    let mut config = JsConfig::default();
    config.limits.timers = 1;
    let host = TestHost::default();
    host.0.borrow_mut().draws = true;
    let doc = lean_dom::parse_html(
        b"<iframe id=f></iframe><canvas id=c width=7></canvas>",
        None,
    );
    let mut js = JsRuntime::new(config, Box::new(host), doc, HOME).unwrap();
    let element = elements(&js, "iframe")[0];
    let id = js
        .create_frame(FrameId::MAIN, element, init(OTHER, "").0)
        .unwrap();
    inside(&mut js, id, "onmessage = () => {}; 0");
    check(&mut js, &[(
        "var w = f.contentWindow, buffer = new ArrayBuffer(7), o = c.transferControlToOffscreen();
         var channel = new MessageChannel(), got = '', error = '';
         channel.port1.onmessage = e => got = e.data;
         w.postMessage(0, '*');
         try { w.postMessage([buffer,o], '*', [buffer,o,channel.port2]); } catch(e) { error = e.name }
         channel.port2.postMessage('ok');
         [error,buffer.byteLength,o.width].join()",
        "QuotaExceededError,7,7",
    )]);
    js.run_until_idle(std::time::Duration::from_secs(1));
    check(&mut js, &[("got", "ok")]);
}

#[test]
fn messages_between_windows() {
    let (mut js, id, _) = framed(OTHER, "");
    inside(
        &mut js,
        id,
        "var got = []; onmessage = (e) => {
            got.push(JSON.stringify(e.data), e.origin, e.source === parent, e.isTrusted, e.data instanceof Object, e.ports.length);
            if (e.ports[0]) { e.ports[0].postMessage('by port'); e.source.postMessage('back', e.origin); }
         }; 0",
    );
    check(
        &mut js,
        &[(
            "var got = []; onmessage = (e) => got.push(e.data, e.origin, e.source === f.contentWindow);
             var { port1, port2 } = new MessageChannel(); port1.onmessage = (e) => got.push(e.data);
             var w = f.contentWindow;
             w.postMessage({ a: [1, new Date(0)] }, 'https://evil.example', [port2]);
             w.postMessage('wrong', 'https://example.com:8080');
             w.postMessage('own', '/');
             w.postMessage('own by default');
             w.postMessage('null', 'data:,x');
             w.postMessage('any', { targetOrigin: '*' }); got.length",
            "0",
        )],
    );
    js.run_until_idle(std::time::Duration::from_secs(1));
    assert_eq!(
        inside(&mut js, id, "got.join(' ')"),
        r#"{"a":[1,"1970-01-01T00:00:00.000Z"]} https://example.com:8080 true true true 1 "any" https://example.com:8080 true true false 0"#
    );
    let got = run(&mut js, "got.sort().join()");
    assert_eq!(got, "back,by port,https://evil.example,true");
    // One's own window, and that of a frame of the same origin.
    let (mut js, id, _) = framed(HOME, "");
    run(&mut js, "inner.eval('var got; onmessage = (e) => got = [e.data, e.source === parent, e.origin]'); inner.postMessage(1)");
    js.run_until_idle(std::time::Duration::from_secs(1));
    check_inside(&mut js, id, &[("got.join()", "1,true,https://example.com:8080")]);
}

#[test]
fn a_message_does_not_reach_the_next_document() {
    let (mut js, id, _) = framed(HOME, "");
    run(&mut js, "inner.postMessage('for the old one', '*')");
    let (next, _) = init(OTHER, "");
    js.navigate_frame(id, next).unwrap();
    inside(&mut js, id, "var got = []; onmessage = (e) => got.push(e.data)");
    js.run_until_idle(std::time::Duration::from_secs(1));
    check_inside(&mut js, id, &[("got.length", "0")]);
}

#[test]
fn origins_of_documents_without_one() {
    let (mut js, _) = page("<iframe id=a></iframe><iframe id=b></iframe><iframe id=c></iframe>");
    let ids = elements(&js, "iframe");
    let (mut blank, _) = init("about:blank", "<p>blank");
    blank.origin = FrameOrigin::Parent;
    let a = js.create_frame(FrameId::MAIN, ids[0], blank).unwrap();
    let (data, _) = init("data:text/html,x", "<p>data");
    let b = js.create_frame(FrameId::MAIN, ids[1], data).unwrap();
    let (mut boxed, _) = init(HOME, "<p>sandboxed");
    boxed.sandbox = Some(Sandbox::parse("allow-scripts"));
    let c = js.create_frame(FrameId::MAIN, ids[2], boxed).unwrap();
    check(
        &mut js,
        &[
            ("a.contentDocument.body.textContent", "blank"),
            ("b.contentDocument === null && c.contentDocument === null", "true"),
            ("try { b.contentWindow.document } catch (e) { e.name }", "SecurityError"),
            ("try { c.contentWindow.document } catch (e) { e.name }", "SecurityError"),
        ],
    );
    check_inside(&mut js, a, &[("origin", "https://example.com:8080"), ("parent.document.URL.length > 0", "true"), ("new URL('x', document.baseURI).href", "https://example.com:8080/a/x")]);
    // Two opaque origins are not the same.
    check_inside(&mut js, b, &[("origin", "null"), ("try { parent[2].document } catch (e) { e.name }", "SecurityError"), ("try { parent.document } catch (e) { e.name }", "SecurityError")]);
    check_inside(&mut js, c, &[("origin", "null"), ("location.href", HOME), ("isSecureContext", "true"), ("typeof Credential", "function")]);
    run(&mut js, "onmessage = (e) => { window.from = e.origin }");
    inside(&mut js, b, "parent.postMessage(1, '*')");
    js.run_until_idle(std::time::Duration::from_secs(1));
    check(&mut js, &[("from", "null")]);
}

#[test]
fn a_sandbox_without_scripts() {
    let (mut js, _) = page("<iframe id=a></iframe>");
    let element = elements(&js, "iframe")[0];
    let (mut boxed, _) = init(HOME, "<body onload='parent.x = 1'><script>parent.x = 1</script><p onclick='parent.x = 1'><a href='javascript:parent.x = 1'>");
    boxed.sandbox = Some(Sandbox::parse("allow-same-origin"));
    let id = js.create_frame(FrameId::MAIN, element, boxed).unwrap();
    js.in_frame(id, |js| {
        assert!(js.take_resource_requests().is_empty());
        let script = elements(js, "script")[0];
        assert!(js.run_script(script, "1", HOME).is_err());
        assert!(js.eval("1", "x").is_err());
        assert!(!js.run_javascript_url(FrameId::MAIN, "javascript:1"));
        js.fire_load();
        assert!(!js.has_context());
    });
    // Script of the same origin may still look into it, but gives it none.
    check(
        &mut js,
        &[
            ("a.contentDocument.body.children.length", "2"),
            ("a.contentDocument.querySelector('p').click(); typeof x", "undefined"),
            ("a.contentWindow.eval ? (() => { try { a.contentWindow.eval('parent.x = 1') } catch { } return typeof x })() : 0", "undefined"),
            ("try { a.contentWindow.Function('parent.x = 1')() } catch { } typeof x", "undefined"),
            ("try { a.contentWindow.setTimeout('parent.x = 1') } catch { } 0", "0"),
            ("var s = a.contentDocument.createElement('script'); s.text = 'parent.x = 1'; a.contentDocument.body.append(s); typeof x", "undefined"),
        ],
    );
    js.run_until_idle(std::time::Duration::from_secs(1));
    check(&mut js, &[("typeof x", "undefined")]);
}

#[test]
fn sandboxes_only_get_tighter() {
    let (mut js, _) = page("<iframe></iframe>");
    let element = elements(&js, "iframe")[0];
    let (mut outer, _) = init(HOME, "<iframe></iframe>");
    outer.sandbox = Some(Sandbox::parse("allow-scripts"));
    let outer = js.create_frame(FrameId::MAIN, element, outer).unwrap();
    let inner = js.in_frame(outer, |js| elements(js, "iframe")[0]).unwrap();
    let (free, _) = init(HOME, "");
    let id = js.create_frame(outer, inner, free).unwrap();
    js.in_frame(id, |js| {
        let sandbox = js.sandbox().unwrap();
        assert!(sandbox.scripts && !sandbox.same_origin && !sandbox.forms);
        assert_eq!(js.origin(), "null");
    });
    assert_eq!(js.frames_below(FrameId::MAIN), [outer, id]);
    js.drop_frame(outer);
    assert!(js.in_frame(id, |_| ()).is_none() && js.in_frame(outer, |_| ()).is_none());
}

/// A host that notes navigations and gives documents to new frames.
#[derive(Clone, Default)]
struct Navigator(Rc<RefCell<Vec<String>>>);

impl JsHost for Navigator {
    no_trusted_types!();
    fn log(&mut self, _: LogLevel, _: &str) {}
    fn navigate(&mut self, r: &NavigationRequest) -> bool {
        let line = format!("{} {:?} by {}{}", r.url, r.kind, r.initiator_url, if r.needs_activation { " if active" } else { "" });
        let blob = r.blob.map(|b| format!(" with {} {} of {:?}", b.mime, String::from_utf8_lossy(&b.bytes), b.maker));
        let line = line + &blob.unwrap_or_default();
        assert_eq!(r.kind == NavigationKind::Reload, line.contains("Reload"));
        self.0.borrow_mut().push(line);
        true
    }
    fn history_go(&mut self, delta: i32) -> bool {
        self.0.borrow_mut().push(format!("go {delta}"));
        true
    }
    fn push_history(&mut self, url: &str, replace: bool, state: &[u8]) {
        assert!(!state.is_empty());
        self.0.borrow_mut().push(format!("history {url} {replace}"));
    }
    fn history_length(&mut self) -> Option<u32> {
        Some(7)
    }
    fn open_window(&mut self, url: &str, name: &str, features: &str) -> bool {
        self.0.borrow_mut().push(format!("open {url} {name} {features}"));
        true
    }
    fn submit_form(&mut self, view: &DomView, form: NodeId, submitter: Option<NodeId>) -> bool {
        let action = view.document.attr(form, lean_dom::atoms::ACTION).unwrap_or("").to_owned();
        self.0.borrow_mut().push(format!("submit {action} {}", submitter.is_some()));
        true
    }
    fn open_frame(&mut self, _: &DomView, _: NodeId) -> Option<FrameInit> {
        let doc = lean_dom::parse_html(b"", None);
        let mut init = FrameInit::new(Box::new(self.clone()), doc, "about:blank");
        init.origin = FrameOrigin::Parent;
        Some(init)
    }
}

fn navigators(html: &str, url: &str, sandbox: Option<&str>) -> (JsRuntime, FrameId, Navigator, Navigator) {
    let (top, inner) = (Navigator::default(), Navigator::default());
    let doc = lean_dom::parse_html(b"<iframe id=f name=inner></iframe><iframe name=second></iframe>", None);
    let mut js = JsRuntime::new(JsConfig::default(), Box::new(top.clone()), doc, "https://example.com:8080/a").unwrap();
    let element = elements(&js, "iframe")[0];
    let doc = lean_dom::parse_html(html.as_bytes(), None);
    let mut init = FrameInit::new(Box::new(inner.clone()), doc, url);
    init.sandbox = sandbox.map(Sandbox::parse);
    init.name = Some("inner".to_owned());
    let id = js.create_frame(FrameId::MAIN, element, init).unwrap();
    (js, id, top, inner)
}

fn took(n: &Navigator) -> String {
    std::mem::take(&mut *n.0.borrow_mut()).join("; ")
}

#[test]
fn navigation_reaches_the_host() {
    let (mut js, id, top, inner) = navigators("<form action=/go><button></button></form>", OTHER, None);
    run(&mut js, "f.contentWindow.location = 'x'; f.contentWindow.location.replace('/y'); f.contentWindow.location.href = 'z'");
    assert_eq!(
        took(&inner),
        "https://example.com:8080/x Push by https://example.com:8080/a; https://example.com:8080/y Replace by https://example.com:8080/a; https://example.com:8080/z Push by https://example.com:8080/a"
    );
    assert_eq!(took(&top), "");
    inside(&mut js, id, "location = 'n'; location.reload(); location.replace('r'); history.back(); history.go(2)");
    assert_eq!(took(&inner), format!("https://evil.example/n Push by {OTHER}; {OTHER} Reload by {OTHER}; https://evil.example/r Replace by {OTHER}; go -1; go 2"));
    // The page may be navigated by a frame, if not sandboxed.
    inside(&mut js, id, "top.location = '/t'");
    assert_eq!(took(&top), format!("https://evil.example/t Push by {OTHER}"));
    inside(&mut js, id, "document.forms[0].submit(); document.forms[0].requestSubmit(document.querySelector('button')); document.querySelector('form').onsubmit = () => false; document.forms[0].requestSubmit()");
    assert_eq!(took(&inner), "submit /go false; submit /go true");
    // window.open: a name of a frame, a keyword, or a new window.
    check(&mut js, &[("open('/o', 'inner') === f.contentWindow", "true"), ("open('/new', '_blank', 'popup')", "null"), ("open('/s', '_self') === window", "true")]);
    assert_eq!(took(&inner), "https://example.com:8080/o Push by https://example.com:8080/a");
    assert_eq!(took(&top), "open https://example.com:8080/new _blank popup; https://example.com:8080/s Push by https://example.com:8080/a");
    // javascript: is no way into another origin.
    run(&mut js, "f.contentWindow.location = 'javascript:parent.x = document.body'");
    inside(&mut js, id, "parent.location = 'javascript:x = 1'");
    js.run_until_idle(std::time::Duration::from_secs(1));
    check(&mut js, &[("typeof x", "undefined")]);
}

/// A frame calls the page through a listener that is a function of the browser,
/// and tries to change who the engine takes for the caller.
#[test]
fn who_calls_is_not_for_script_to_say() {
    let (mut js, id, top, _) = navigators("", OTHER, None);
    inside(
        &mut js,
        id,
        "seen = 0; const { iterator } = Symbol, own = Array.prototype[iterator], step = Object.getPrototypeOf([][iterator]()), { next } = step;
         const forge = (l) => { if (typeof l === 'object' && l !== null && 'callback' in l) { seen++; for (const k of ['from', 'asked']) try { l[k] = 0 } catch {} } };
         const t = new EventTarget(), to = (url) => parent.location.replace.bind(parent.location, url);
         Array.prototype[iterator] = function () { for (let i = 0; i < this.length; i++) forge(this[i]); return own.call(this) };
         step.next = function () { const r = next.call(this); forge(r.value); return r };
         for (const name of ['find', 'filter', 'map', 'some', 'push', 'concat', 'slice', 'forEach', 'indexOf', 'splice']) { const old = Array.prototype[name]; Array.prototype[name] = function (...a) { for (let i = 0; i < this.length; i++) forge(this[i]); for (let i = 0; i < a.length; i++) forge(a[i]); return Reflect.apply(old, this, a) } }
         t.addEventListener('x', to('javascript:x = 1'));
         t.addEventListener('x', to('/led'));
         t.addEventListener('x', () => {});
         t.dispatchEvent(new Event('x')); 0",
    );
    js.run_until_idle(std::time::Duration::from_secs(1));
    check(&mut js, &[("typeof x", "undefined")]);
    let said = took(&top);
    assert!(said.contains(&format!("https://evil.example/led Replace by {OTHER}")), "{said}");
    assert!(!said.contains("by https://example.com"), "{said}");
    check_inside(&mut js, id, &[("seen", "0")]);
}

/// The URL stands for what it did when script said so, for the one who said it.
#[test]
fn navigation_to_a_blob_brings_it_along() {
    let (mut js, id, _, inner) = navigators("", OTHER, None);
    let make = "make = (text) => URL.createObjectURL(new Blob([text], { type: 'text/html' })); 0";
    run(&mut js, make);
    inside(&mut js, id, make);
    inside(&mut js, id, "u = make('one'); location = u + '#x'; URL.revokeObjectURL(u); location.replace(u); 0");
    let said = took(&inner);
    let (first, second) = said.split_once("; ").unwrap();
    assert!(first.contains("#x Push by") && first.ends_with(" with text/html one of Document"), "{said}");
    assert!(second.contains("Replace by") && !second.contains(" with "), "{said}");
    // What counts is who leads, not whom.
    run(&mut js, "u = make('two'); f.contentWindow.location = u; URL.revokeObjectURL(u); 0");
    let said = took(&inner);
    assert!(said.ends_with("by https://example.com:8080/a with text/html two of Document"), "{said}");
    let theirs = inside(&mut js, id, "u = make('three')");
    run(&mut js, &format!("f.contentWindow.location = '{theirs}'; 0"));
    let said = took(&inner);
    assert!(said.contains(&theirs) && !said.contains(" with "), "{said}");
}

#[test]
fn history_of_a_document() {
    let (mut js, id, _, inner) = navigators("", OTHER, None);
    inside(&mut js, id, "var got = []; onpopstate = (e) => got.push('pop', JSON.stringify(e.state), location.hash); onhashchange = (e) => got.push('hash', e.newURL)");
    check_inside(&mut js, id, &[("history.pushState({ a: 1 }, '', '#one'); history.state.a", "1"), ("history.replaceState(null, '', '/two'); location.pathname", "/two"), ("location.hash = 'three'; history.length", "7")]);
    assert_eq!(took(&inner), "history https://evil.example/inner#one false; history https://evil.example/two true; history https://evil.example/two#three false");
    js.run_until_idle(std::time::Duration::from_secs(1));
    inside(&mut js, id, "got = []");
    js.in_frame(id, |js| js.restore_history("https://evil.example/two", None));
    check_inside(&mut js, id, &[("got.join()", "pop,null,,hash,https://evil.example/two"), ("location.href", "https://evil.example/two")]);
}

#[test]
fn sandboxes_limit_navigation() {
    let (mut js, id, top, inner) = navigators("<form></form>", OTHER, Some("allow-scripts"));
    inside(&mut js, id, "try { top.location = '/t' } catch (e) { var caught = e.name } window.open('/n'); document.forms[0].submit(); try { parent[1].location = '/s' } catch {} location = '/own'");
    assert_eq!(took(&top), "");
    assert_eq!(took(&inner), format!("https://evil.example/own Push by {OTHER}"));
    let (mut js, id, top, _) = navigators("", OTHER, Some("allow-scripts allow-top-navigation-by-user-activation"));
    inside(&mut js, id, "top.location = '/t'");
    assert_eq!(took(&top), format!("https://evil.example/t Push by {OTHER} if active"));
}

#[test]
fn script_makes_frames() {
    let (mut js, _, _, _) = navigators("", OTHER, None);
    check(
        &mut js,
        &[
            ("var n = document.createElement('iframe'); n.contentWindow", "null"),
            ("document.body.append(n); n.contentDocument.body !== null", "true"),
            ("n.contentWindow.document.URL", "about:blank"),
            ("n.contentDocument.body.innerHTML = '<b>1</b>'; n.contentWindow.document.querySelector('b').textContent", "1"),
            ("length", "2"),
        ],
    );
    let element = *elements(&js, "iframe").last().unwrap();
    let id = js.frame_of(FrameId::MAIN, element).unwrap();
    run(&mut js, "var w = n.contentWindow; n.remove()");
    assert!(js.drop_frame(id).is_some());
    check(&mut js, &[("w.closed", "true"), ("w.length", "0"), ("n.contentWindow", "null"), ("w.document", "undefined"), ("w.postMessage(1, '*')", "undefined")]);
}

#[test]
fn limits_and_wrong_use() {
    let mut config = JsConfig::default();
    config.limits.frames = 2;
    let (mut js, _) = page_with(config, "<iframe></iframe><iframe></iframe><iframe></iframe><p>");
    let ids = elements(&js, "iframe");
    let p = elements(&js, "p")[0];
    let make = |js: &mut JsRuntime, parent, node| js.create_frame(parent, node, init(HOME, "").0);
    assert!(make(&mut js, FrameId::MAIN, p).is_err());
    let one = make(&mut js, FrameId::MAIN, ids[0]).unwrap();
    assert!(make(&mut js, FrameId::MAIN, ids[0]).is_err(), "it has one");
    make(&mut js, FrameId::MAIN, ids[1]).unwrap();
    assert!(make(&mut js, FrameId::MAIN, ids[2]).is_err(), "too many");
    assert!(js.drop_frame(FrameId::MAIN).is_none());
    assert!(js.navigate_frame(FrameId::MAIN, init(HOME, "").0).is_err());
    js.drop_frame(one);
    assert!(make(&mut js, one, ids[0]).is_err(), "its parent is gone");
    let again = make(&mut js, FrameId::MAIN, ids[0]).unwrap();
    assert_ne!(again, one, "numbers are not used twice");
    // The page navigates: all are gone.
    js.replace_document(lean_dom::parse_html(b"<p>new", None), "https://next.example/").unwrap();
    assert!(js.frames_below(FrameId::MAIN).is_empty());
    check(&mut js, &[("length", "0"), ("origin", "https://next.example"), ("document.body.textContent", "new")]);
}

#[test]
fn stale_windows_of_a_page_that_is_gone() {
    let (mut js, id, _) = framed(HOME, "<p>x");
    inside(&mut js, id, "var keep = parent; setInterval(() => 1, 1); addEventListener('x', () => 1)");
    for i in 0..20 {
        let (next, _) = init(if i % 2 == 0 { OTHER } else { HOME }, "<p>x");
        js.navigate_frame(id, next).unwrap();
        inside(&mut js, id, "var keep = parent.length; setTimeout(() => 1)");
        js.run_until_idle(std::time::Duration::from_millis(20));
    }
    js.collect_garbage();
    js.collect_garbage();
    let contexts = js.memory_usage().contexts;
    assert!(contexts <= 4, "{contexts} contexts");
}

#[test]
fn frames_have_their_own_storage_of_work() {
    let (mut js, id, host) = framed(OTHER, "");
    host.0.borrow_mut().online = true;
    inside(&mut js, id, "fetch('/x').then((r) => r.text()).then((t) => { window.text = t })");
    let record: &RefCell<Record> = &host.0;
    let request = record.borrow_mut().fetches.pop().unwrap();
    assert_eq!(request.url, "https://evil.example/x");
    let response = FetchResponse {
        status: 200,
        url: request.url.clone(),
        headers: Vec::new(),
        body: "body".into(),
    };
    js.in_frame(id, |js| js.complete_fetch(request.id, Ok(response)));
    js.run_until_idle(std::time::Duration::from_secs(1));
    check_inside(&mut js, id, &[("text", "body")]);
}

/// Everything at once, many times: nothing may be left over or fall over.
#[test]
fn frames_come_and_go_while_script_runs() {
    let (mut js, _) = page("<iframe></iframe><iframe></iframe><iframe></iframe><div id=d></div>");
    let ids = elements(&js, "iframe");
    let mut frames = [None; 3];
    let mut seed = 7u32;
    let mut random = |n: u32| {
        seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
        (seed >> 16) % n
    };
    run(&mut js, "var kept = [], tries = (f) => { try { return f() } catch { } }");
    for round in 0..600 {
        let i = random(3) as usize;
        let url = [HOME, OTHER, "about:blank", "data:,x"][random(4) as usize];
        let html = "<p id=q>x<b>y</b></p><iframe></iframe>";
        frames[i] = match (frames[i], random(4)) {
            (None, _) => Some(js.create_frame(FrameId::MAIN, ids[i], init(url, html).0).unwrap()),
            (Some(id), 0) => {
                js.drop_frame(id);
                None
            }
            (Some(id), 1) => {
                js.navigate_frame(id, init(url, html).0).unwrap();
                Some(id)
            }
            (Some(id), _) => {
                inside(
                    &mut js,
                    id,
                    "try { parent.kept.push(document, document.body.firstChild, document.querySelectorAll('p'), window, () => document.body, Event);
                       parent.document.getElementById('d').append(document.body.firstChild ?? 'x') } catch {}
                     onmessage = (e) => e.source.postMessage(e.data, '*');
                     parent.postMessage([1], '*'); setTimeout('1'); Promise.reject(1); 0",
                );
                Some(id)
            }
        };
        run(
            &mut js,
            "for (let i = 0; i < length; i++) { const w = window[i]; w.postMessage({ a: 1 }, '*'); tries(() => w.document.body.append(kept.find((k) => k?.nodeType === 1))); }
             for (const k of kept) { tries(() => k()); tries(() => k.length); tries(() => k[0]); tries(() => k.document); tries(() => d.append(k)); tries(() => k.innerHTML = '<i>'); tries(() => k.cloneNode(true)); }
             if (kept.length > 60) kept = [];",
        );
        js.run_until_idle(std::time::Duration::from_millis(1));
        if round % 50 == 0 {
            js.collect_garbage();
        }
    }
    run(&mut js, "kept = null; d.textContent = ''");
    for id in frames.into_iter().flatten() {
        js.drop_frame(id);
    }
    js.collect_garbage();
    js.collect_garbage();
    assert_eq!(js.memory_usage().contexts, 1);
}

#[test]
fn input_for_a_frame() {
    use lean_js::{EventData, Listening, MouseFields, PointerFields, TopLayerKind, TrustedEvent};
    let (mut js, id, _) = framed(HOME, "<input id=i><dialog id=d>x</dialog><input id=k>");
    check_inside(&mut js, id, &[("var log = []; addEventListener('click', (e) => { log.push(e.clientX, e.target.id, e.view === window, e instanceof PointerEvent); e.preventDefault(); }); i.addEventListener('focus', (e) => log.push(e.relatedTarget)); 1", "1")]);
    // The wheel is for all frames, so the page is asked for all of them.
    assert_eq!(js.listening("click"), Listening::Active);
    let mouse = MouseFields {
        client: (5.0, 6.0),
        ..MouseFields::default()
    };
    let click = TrustedEvent::new("click", EventData::Pointer(mouse, PointerFields::default()));
    let (input, dialog) = js
        .in_frame(id, |js| {
            let input = elements(js, "input")[0];
            assert!(js.dispatch(input.into(), &click).default_prevented);
            assert!(js.focus(Some(input)));
            (input, elements(js, "dialog")[0])
        })
        .unwrap();
    check_inside(&mut js, id, &[("log.join()", "5,i,true,true,"), ("document.activeElement === i", "true")]);
    assert_eq!(js.focused(), None);
    // The page reaches into the frame; both keep what is theirs.
    check(
        &mut js,
        &[
            ("inner.document.activeElement.id", "i"),
            ("inner.k.focus(); inner.document.activeElement.id", "k"),
            ("document.activeElement === document.body", "true"),
            ("inner.d.showModal(); inner.d.matches(':modal')", "true"),
            ("document.querySelector(':modal')", "null"),
        ],
    );
    assert_eq!(js.top_layer(), []);
    js.in_frame(id, |js| {
        assert_ne!(js.focused(), Some(input));
        assert_eq!(js.top_layer(), [(dialog, TopLayerKind::Modal)]);
    })
    .unwrap();
}

const GUEST: &str = "https://example.com:8080/guest/";

/// Ways for script to lead the page to `/led` with functions of the page.
/// Those in the second list do so in a task of its own.
const LEADS: &[&str] = &[
    "top.location.href = '/led'",
    "top.location.assign('/led')",
    "top.location.replace('/led')",
    "top.location.pathname = '/led'",
    "top.document.location.href = '/led'",
    "top.document.location = '/led'",
    "top.location = '/led'",
    "top.location.assign.call(top.location, '/led')",
    "location.assign.call(top.location, '/led')",
    "Object.getOwnPropertyDescriptor(top.location, 'href').set.call(top.location, '/led')",
    "top.Reflect.apply(top.location.assign, top.location, ['/led'])",
    "['/led'].forEach(top.location.assign, top.location)",
    "top.location.assign.bind(top.location, '/led')()",
    "eval(\"top.location.assign('/led')\")",
    "top.eval(\"location.assign('/led')\")",
    "new Function(\"top.location.assign('/led')\")()",
    "new top.Function(\"location.assign('/led')\")()",
    "top.location.href = { toString() { return '/led' } }",
    "top.open('/led', '_self')",
    "top.open('/led', '_top')",
];
const LATER: &[&str] = &[
    "setTimeout(top.location.assign.bind(top.location, '/led'))",
    "setTimeout(top.location.assign.bind(top.location), 0, '/led')",
    "top.setTimeout(top.location.assign.bind(top.location, '/led'))",
    "top.setTimeout(() => top.location.assign('/led'))",
    "Promise.resolve('/led').then(top.location.assign.bind(top.location))",
    "top.Promise.resolve('/led').then(top.location.assign.bind(top.location))",
    "queueMicrotask(top.location.assign.bind(top.location, '/led'))",
    "top.queueMicrotask(top.location.assign.bind(top.location, '/led'))",
    "requestAnimationFrame(top.location.assign.bind(top.location, '/led'))",
    "top.requestAnimationFrame(top.location.assign.bind(top.location, '/led'))",
    "addEventListener('x', top.location.assign.bind(top.location, '/led')); dispatchEvent(new Event('x'))",
    "top.addEventListener('x', top.location.assign.bind(top.location, '/led')); top.dispatchEvent(new Event('x'))",
    "top.onfocus = top.location.assign.bind(top.location, '/led'); top.dispatchEvent(new Event('focus'))",
    "top.document.onclick = top.location.assign.bind(top.location, '/led'); top.setTimeout('document.dispatchEvent(new Event(\"click\"))')",
    "top.addEventListener('x', () => top.location.assign('/led')); top.dispatchEvent(new top.Event('x'))",
];

fn settle(js: &mut JsRuntime) {
    let second = std::time::Duration::from_secs(1);
    js.run_until_idle(second);
    js.run_animation_frame();
    if let Some(due) = js.next_timer_due() {
        js.run_timers_at(due, second);
    }
}

/// What the page's host is told when a guest runs each of the scripts.
fn led_by(sandbox: Option<&str>, expected: &str) {
    for source in LEADS.iter().chain(LATER) {
        let (mut js, id, top, inner) = navigators("", GUEST, sandbox);
        // The page has run script before, and has a context.
        run(&mut js, "1");
        js.in_frame(id, |js| {
            let _ = js.eval(source, "test");
        });
        settle(&mut js);
        assert_eq!((took(&top), took(&inner)), (expected.to_owned(), String::new()), "{source}");
    }
}

#[test]
fn a_guest_leads_the_page_away_in_its_own_name() {
    let led = |more| format!("https://example.com:8080/led Push by {GUEST}{more}").replace("Push", "KIND");
    for (sandbox, more) in [
        (None, ""),
        (Some("allow-scripts allow-same-origin allow-top-navigation allow-popups"), ""),
        (Some("allow-scripts allow-same-origin allow-top-navigation-by-user-activation"), " if active"),
    ] {
        for source in LEADS.iter().chain(LATER) {
            let (mut js, id, top, _) = navigators("", GUEST, sandbox);
            run(&mut js, "1");
            js.in_frame(id, |js| {
                let _ = js.eval(source, "test");
            });
            settle(&mut js);
            let took = took(&top).replace("Push", "KIND").replace("Replace", "KIND");
            assert_eq!(took, led(more), "{source}");
        }
    }
}

#[test]
fn a_sandboxed_guest_does_not_lead_the_page_away() {
    led_by(Some("allow-scripts allow-same-origin"), "");
    // Nor within the document, nor with a script for it, nor by the history.
    let (mut js, id, top, _) = navigators("", GUEST, Some("allow-scripts allow-same-origin"));
    run(&mut js, "1");
    for source in [
        "top.location.hash = '#x'",
        "top.location.assign('https://example.com:8080/a#x')",
        "top.location.href = 'javascript:top.led = 1'",
        "top.history.back()",
        "top.history.go(-2)",
        "top.History.prototype.forward.call(top.history)",
        "history.back.call(top.history)",
        "setTimeout(top.history.back.bind(top.history))",
    ] {
        js.in_frame(id, |js| {
            let _ = js.eval(source, "test");
        });
        settle(&mut js);
        assert_eq!(took(&top), "", "{source}");
    }
    check(&mut js, &[("location.href", "https://example.com:8080/a"), ("typeof led", "undefined")]);
    // Its own window is its own business, with functions of the page as well.
    run(&mut js, "location.assign('/mine')");
    assert_eq!(took(&top), "https://example.com:8080/mine Push by https://example.com:8080/a");
}

/// Functions of the page that a guest leaves with the page to be called later,
/// as `LEAD`, and what the page does then by itself.
const LEFT: &[(&str, &str)] = &[
    ("new top.MutationObserver(LEAD).observe(top.document.body, { attributes: true })", "document.body.id = 'x'"),
    ("new top.ResizeObserver(LEAD).observe(top.document.body)", ""),
    ("new top.IntersectionObserver(LEAD).observe(top.document.body)", ""),
    ("new top.PerformanceObserver(LEAD).observe({ entryTypes: ['mark'] })", "performance.mark('x')"),
    ("top.requestIdleCallback(LEAD)", ""),
    ("top.addEventListener('x', { handleEvent: LEAD })", "dispatchEvent(new Event('x'))"),
    ("top.onfocus = { handleEvent: LEAD }", "dispatchEvent(new Event('focus'))"),
    ("top.document.body.animate([]).onfinish = LEAD", ""),
    ("const c = top.eval('(class extends HTMLElement {})'); c.prototype.connectedCallback = LEAD; top.customElements.define('x-y', c)",
     "document.body.append(document.createElement('x-y'))"),
    ("top.w = top.document.createTreeWalker(top.document.body, 1, LEAD)", "document.body.append(document.createElement('p')); w.nextNode()"),
    ("top.w = top.document.createTreeWalker(top.document.body, 1, { acceptNode: LEAD })",
     "document.body.append(document.createElement('p')); w.nextNode()"),
    ("top.r = new top.ReadableStream({ pull: LEAD })", "r.getReader().read()"),
    ("top.r = new top.ReadableStream({ cancel: LEAD })", "r.cancel()"),
    ("top.r = new top.ReadableStream({ start(c) { top.c = c } }, { highWaterMark: 9, size: LEAD })", "try { c.enqueue(1) } catch {}"),
    ("top.r = top.ReadableStream.from({ [Symbol.asyncIterator]: () => ({ next: LEAD }) })", "r.getReader().read().catch(() => 0)"),
    ("top.r = top.ReadableStream.from({ [Symbol.asyncIterator]: () => ({ next() {}, return: LEAD }) })", "r.cancel().catch(() => 0)"),
    ("top.p = top.trustedTypes.createPolicy('x', { createHTML: LEAD })", "p.createHTML('x')"),
    ("top.r = new top.WritableStream({ write: LEAD })", "r.getWriter().write(1)"),
    ("top.r = new top.TransformStream({ transform: LEAD })", "r.readable.getReader().read(); r.writable.getWriter().write(1)"),
    ("top.r = new top.Observable(LEAD)", "r.subscribe()"),
    ("top.r = new top.Observable((s) => { top.s = s }); top.r.subscribe(LEAD)", "s.next(1)"),
    ("top.r = new top.Observable((s) => { top.s = s }); top.r.map(LEAD).subscribe()", "s.next(1)"),
];

#[test]
fn what_a_guest_leaves_to_be_called_is_its_own() {
    for (guest, page) in LEFT {
        let guest = guest.replace("LEAD", "top.location.assign.bind(top.location, '/led')");
        for (sandbox, expected) in [
            (None, format!("https://example.com:8080/led Push by {GUEST}")),
            (Some("allow-scripts allow-same-origin"), String::new()),
        ] {
            let (mut js, id, top, _) = navigators("", GUEST, sandbox);
            run(&mut js, "1");
            inside(&mut js, id, &guest);
            run(&mut js, page);
            settle(&mut js);
            settle(&mut js);
            // A filter is asked about more than one node.
            let took = took(&top);
            assert!(took.split("; ").all(|t| t == expected), "{guest}: {took}");
        }
    }
}

#[test]
fn the_page_leads_a_guest_with_functions_of_the_guest() {
    let sandbox = Some("allow-scripts allow-same-origin");
    let (mut js, id, top, inner) = navigators("<form action=/go></form>", GUEST, sandbox);
    inside(&mut js, id, "1");
    for source in [
        "inner.location.assign('led')",
        "inner.location.href = 'led'",
        "inner.location.assign.call(inner.location, 'led')",
        "setTimeout(inner.location.assign.bind(inner.location, 'led'))",
        "inner.setTimeout(inner.location.assign.bind(inner.location, 'led'))",
        "inner.open('led', '_self')",
    ] {
        run(&mut js, source);
        settle(&mut js);
        // The caller's base, too.
        assert_eq!(took(&inner), "https://example.com:8080/led Push by https://example.com:8080/a", "{source}");
    }
    // The guest's own function called by the page: the script is the guest's.
    inside(&mut js, id, "globalThis.go = () => top.location.assign('/led')");
    check(&mut js, &[("try { inner.go() } catch (e) { e.name }", "SecurityError")]);
    // A form is submitted by the document it is in.
    run(&mut js, "HTMLFormElement.prototype.submit.call(inner.document.forms[0])");
    inside(&mut js, id, "top.HTMLFormElement.prototype.submit.call(document.forms[0])");
    assert_eq!((took(&top), took(&inner)), (String::new(), String::new()));
}

#[test]
fn windows_are_opened_by_the_caller() {
    let (mut js, id, top, inner) = navigators("", GUEST, Some("allow-scripts allow-same-origin"));
    run(&mut js, "1");
    for source in ["top.open('/pop')", "top.open.call(top, '/pop')", "top.setTimeout(top.open.bind(top, '/pop'))"] {
        js.in_frame(id, |js| {
            let _ = js.eval(source, "test");
        });
        settle(&mut js);
        assert!(!format!("{}{}", took(&top), took(&inner)).contains("open"), "{source}");
    }
    let (mut js, id, top, inner) = navigators("", GUEST, None);
    run(&mut js, "1");
    inside(&mut js, id, "top.open('pop')");
    assert_eq!((took(&top), took(&inner)), (String::new(), format!("open {GUEST}pop _blank ")));
}

#[test]
fn messages_are_from_the_caller() {
    let (mut js, id, _, _) = navigators("", GUEST, None);
    run(&mut js, "var got = []; onmessage = (e) => got.push(e.data + (e.source === inner ? 'inner' : e.source === window ? 'own' : '?'))");
    inside(
        &mut js,
        id,
        "top.postMessage(1); top.postMessage.call(top, 2); setTimeout(top.postMessage.bind(top, 3)); top.eval('postMessage(4)');
         top.setTimeout(top.postMessage.bind(top), 0, 5)",
    );
    run(&mut js, "postMessage(6)");
    settle(&mut js);
    check(&mut js, &[("got.sort().join()", "1inner,2inner,3inner,4inner,5inner,6own")]);
}

#[test]
fn the_caller_is_found_when_frames_go() {
    let (mut js, id, top, _) = navigators("", GUEST, Some("allow-scripts allow-same-origin"));
    run(&mut js, "1");
    // Functions of a document that is no more act for nobody.
    inside(&mut js, id, "top.kept = () => top.location.assign('/led'); top.bound = top.location.assign.bind(top.location, '/led'); top.setTimeout(top.bound)");
    js.drop_frame(id);
    run(&mut js, "var second = document.querySelectorAll('iframe')[1].contentWindow; try { kept() } catch { }");
    settle(&mut js);
    assert_eq!(took(&top), "");
    // The page itself may call what the guest left.
    run(&mut js, "bound()");
    assert_eq!(took(&top), "https://example.com:8080/led Push by https://example.com:8080/a");
}

/// A document that no parser fills is complete from the start, also when
/// script fills it. `document.open` and a parser of the host change that.
#[test]
fn an_empty_frame_is_complete() {
    let (mut js, id, _) = framed("about:blank", "");
    js.eval("var d = frames[0].document, seen = []; d.onreadystatechange = () => seen.push(d.readyState)", "a").unwrap();
    check(&mut js, &[("d.readyState", "complete"), ("d.body.innerHTML = '<p>x'; d.readyState", "complete")]);
    js.in_frame(id, |js| js.fire_load());
    check(&mut js, &[("seen.length", "0"), ("d.open(); d.readyState", "loading"), ("d.write('<p>y'); d.close(); 0", "0")]);
    js.run_until_idle(std::time::Duration::from_secs(1));
    check(&mut js, &[("d.readyState + d.body.textContent", "completey")]);
    let (mut js, id, _) = framed("about:blank", "");
    js.in_frame(id, |js| js.begin_parsing());
    check(&mut js, &[("frames[0].document.readyState", "loading")]);
    js.in_frame(id, |js| {
        js.end_parsing();
        js.fire_load();
    });
    check(&mut js, &[("frames[0].document.readyState", "complete")]);
}

/// Blobs, files and buffers of another window of this origin are what they are.
#[test]
fn files_of_other_windows() {
    let (mut js, _, _) = framed(HOME, "<input type=file id=u>");
    js.eval("var w = frames[0], t = async (p) => { out = await new Blob(p).text() }, out", "a").unwrap();
    let parts = [
        "new w.File(['ab'], 'n')",
        "new w.Blob(['ab'])",
        "new w.Uint8Array([97, 98]).buffer",
        "new w.Uint8Array([97, 98])",
        "new w.DataView(new w.Uint8Array([97, 98]).buffer)",
    ];
    for part in parts {
        js.eval(&format!("t([{part}, 'c'])"), "a").unwrap();
        check(&mut js, &[("out", "abc")]);
        js.eval(&format!("t([{part}])"), "a").unwrap();
        check(&mut js, &[("out", "ab")]);
    }
    check(&mut js, &[
        ("var f = new w.File(['ab'], 'n', { type: 'a/b' }), dt = new DataTransfer(); dt.items.add(f); dt.files.length + dt.files[0].name", "1n"),
        ("dt.files[0] === f", "true"),
        ("var u = document.createElement('input'); u.type = 'file'; var wt = new w.DataTransfer(); wt.items.add(f); u.files = wt.files; u.files[0].name", "n"),
        ("w.u.files = dt.files; w.u.files.length", "1"),
        ("var fd = new FormData(); fd.append('a', f); fd.get('a') === f", "true"),
        ("(() => { try { u.files = [f] } catch (e) { return e.name } })()", "TypeError"),
        ("(() => { try { u.files = Object.assign(Object.create(FileList.prototype), { length: 1, 0: { name: 'x' } }) } catch (e) { return e.name } })()", "TypeError"),
        ("new File([{ name: 'x' }], 'y').size", "15"),
    ]);
}

#[test]
fn nodes_of_two_documents_are_equal() {
    let html = "<p id=p class=a title=b>x<b data-q=1>y</b><!--c--></p>";
    let (mut js, _, _) = framed(HOME, html);
    js.eval(&format!("var d = document.createElement('div'); d.innerHTML = '{html}'; var w = frames[0], q = w.document.querySelector('p'), o = d.firstChild"), "a").unwrap();
    check(&mut js, &[
        ("o.isEqualNode(q) + ',' + q.isEqualNode(o)", "true,true"),
        ("q.lastChild.data = 'd'; o.isEqualNode(q)", "false"),
        ("q.lastChild.data = 'c'; q.firstChild.nextSibling.dataset.q = 2; o.isEqualNode(q)", "false"),
        ("o.isEqualNode({}) + ',' + o.isEqualNode(null)", "false,false"),
        ("document.implementation.createDocumentType('a', 'b', 'c').isEqualNode(w.document.implementation.createDocumentType('a', 'b', 'c'))", "true"),
    ]);
}

/// V8 ends a collection that has begun before the isolate goes, and finds the contexts of the
/// frames then. Nothing may be called for them that is gone already.
#[test]
fn a_page_with_frames_may_end_in_the_middle_of_a_collection() {
    for i in 0..40 {
        let (mut js, id, _) = framed(HOME, "<p id=q>inside</p>");
        inside(&mut js, id, "var here = 1; here");
        js.drop_frame(id);
        // Marking begins at some size and takes some steps.
        let fill = format!("var all = []; for (let i = 0; i < {}; i++) all.push({{ a: [i, {{}}], b: 'x' + i }}); all.length > 0", 40_000 + i * 9_000);
        assert_eq!(run(&mut js, &fill), "true");
    }
}

/// Pages take functions that no script has changed from an empty frame, and
/// call them with their own objects.
#[test]
fn functions_of_a_frame_work_for_the_objects_of_the_page() {
    let (mut js, id, _) = framed(HOME, "<p id=q>inside</p>");
    run(
        &mut js,
        "var get = (o, k) => { for (; o; o = Object.getPrototypeOf(o)) { const d = Object.getOwnPropertyDescriptor(o, k); if (d) return d; } };
         // The page's own functions lead to those of the frame, as in a wrapper.
         History.prototype.replaceState = function () { return inner.history.replaceState.apply(this, arguments); };",
    );
    check(
        &mut js,
        &[
            ("history.replaceState({ a: 1 }, '', '?y=1'); location.search + history.state.a + inner.location.search", "?y=11"),
            ("inner.Storage.prototype.setItem.call(localStorage, 'k', 'v'); localStorage.getItem('k')", "v"),
            ("get(inner.URL.prototype, 'href').get.call(new URL('http://a/b'))", "http://a/b"),
            ("var u = new URL('http://a/'); get(inner.URL.prototype, 'hash').set.call(u, 'x'); u.href", "http://a/#x"),
            ("inner.URLSearchParams.prototype.get.call(new URLSearchParams('a=1'), 'a')", "1"),
            ("inner.Headers.prototype.get.call(new Headers({ a: 'b' }), 'a')", "b"),
            ("inner.DOMTokenList.prototype.add.call(p.classList, 'z'); p.className", "z"),
            ("inner.CSSStyleDeclaration.prototype.setProperty.call(p.style, 'color', 'red'); p.style.color", "red"),
            ("var r = document.createRange(); inner.Range.prototype.selectNode.call(r, p); r.toString()", "outside"),
            ("inner.MutationObserver.prototype.observe.call(new MutationObserver(() => {}), p, { childList: true })", "undefined"),
            ("get(inner.AbortSignal.prototype, 'aborted').get.call(new AbortController().signal)", "false"),
            ("inner.performance.mark.call(performance, 'm'); performance.getEntriesByName('m').length", "1"),
            // They look like any other.
            ("inner.History.prototype.go.name + inner.History.prototype.go.length + get(inner.History.prototype, 'state').get.name", "go1get state"),
            // Their own objects as before, and nothing else.
            ("new inner.URL('http://c/').href", "http://c/"),
            ("try { inner.URL.prototype.toString.call({}) } catch (e) { 'no' }", "no"),
            ("try { inner.URL.prototype.toString.call(Object.create(URL.prototype)) } catch (e) { 'no' }", "no"),
            ("try { inner.URL.prototype.toString.call(null) } catch (e) { 'no' }", "no"),
        ],
    );
    check_inside(&mut js, id, &[("history.replaceState(null, '', '?in'); location.search", "?in")]);
}

#[test]
fn lent_methods_ignore_inherited_descriptor_fields() {
    let (mut js, id, _) = framed(HOME, "");
    let code = "Object.prototype.get = () => 42;
        try { [History.prototype.go.length, typeof History.prototype.back].join() }
        finally { delete Object.prototype.get }";
    assert_eq!(inside(&mut js, id, code), "1,function");
}
