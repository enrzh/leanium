//! `require-trusted-types-for 'script'`: text becomes script only as a trusted
//! type, or by the default policy of the page.

#[macro_use]
mod common;

use std::cell::RefCell;
use std::rc::Rc;

use common::{check, run};
use lean_js::{
    ContentCheck, FrameId, FrameInit, JsConfig, JsHost, JsRuntime, LogLevel, PolicyViolation, TrustedTypes, WorkerRequest,
};

struct Host(Rc<RefCell<Vec<String>>>, TrustedTypes);

impl JsHost for Host {
    fn worker_trusted_types(&mut self, _: u32, _: &str) -> Option<TrustedTypes> {
        None
    }
    fn worker_types_violated(&mut self, _: u32, sink: &str, text: &str) {
        self.trusted_types_violated(sink, text);
    }
    fn worker_allows_policy(&mut self, _: u32, name: &str, again: bool) -> bool {
        name != "bad" && !again
    }
    fn log(&mut self, _: LogLevel, _: &str) {}
    fn has_content_policy(&mut self) -> bool {
        true
    }
    fn allows(&mut self, _: &ContentCheck) -> bool {
        true
    }
    fn trusted_types(&mut self) -> TrustedTypes {
        self.1
    }
    fn allows_trusted_policy(&mut self, name: &str, again: bool) -> bool {
        name != "bad" && !again
    }
    fn trusted_types_violated(&mut self, sink: &str, text: &str) {
        self.0.borrow_mut().push(format!("{sink}|{text}"));
    }
    fn worker_script(&mut self, _: &WorkerRequest) -> Result<(), String> {
        Ok(())
    }
}

fn page(types: TrustedTypes) -> (JsRuntime, Rc<RefCell<Vec<String>>>) {
    let told = Rc::new(RefCell::new(Vec::new()));
    let doc = lean_dom::parse_html(b"<body><div id=d></div><iframe></iframe>", None);
    let host = Box::new(Host(told.clone(), types));
    let js = JsRuntime::new(JsConfig::default(), host, doc, "https://example.com/").unwrap();
    (js, told)
}

const TRY: &str = "ran = 0; d = document.getElementById('d'); attempt = (f) => { try { f(); return 'ok' } catch (e) { return e.name } }; 0";

/// All ways to make script of text, each of which sets `ran` if it can.
const SINKS: &[(&str, &str)] = &[
    ("d.innerHTML = 'x'", "Element innerHTML"),
    ("d.appendChild(document.createElement('p')).outerHTML = 'x'", "Element outerHTML"),
    ("d.insertAdjacentHTML('beforeend', 'x')", "Element insertAdjacentHTML"),
    ("d.setHTMLUnsafe('x')", "Element setHTMLUnsafe"),
    ("document.createElement('p').attachShadow({ mode: 'open' }).innerHTML = 'x'", "ShadowRoot innerHTML"),
    ("document.createRange().createContextualFragment('x')", "Range createContextualFragment"),
    ("new DOMParser().parseFromString('x', 'text/html')", "DOMParser parseFromString"),
    ("Document.parseHTMLUnsafe('x')", "Document parseHTMLUnsafe"),
    ("document.write('x')", "Document write"),
    ("document.writeln('x')", "Document writeln"),
    ("document.createElement('iframe').srcdoc = 'x'", "HTMLIFrameElement srcdoc"),
    ("document.createElement('iframe').setAttribute('SRCDOC', 'x')", "HTMLIFrameElement srcdoc"),
    ("document.createElement('script').src = 'x'", "HTMLScriptElement src"),
    ("document.createElement('script').setAttribute('src', 'x')", "HTMLScriptElement src"),
    ("document.createElement('script').setAttributeNS(null, 'src', 'x')", "HTMLScriptElement src"),
    ("{ const a = document.createAttribute('src'); a.value = 'x'; document.createElement('script').setAttributeNode(a) }", "HTMLScriptElement src"),
    ("document.createElement('script').text = 'x'", "HTMLScriptElement text"),
    ("document.createElement('script').textContent = 'x'", "HTMLScriptElement textContent"),
    ("document.createElement('script').innerText = 'x'", "HTMLScriptElement innerText"),
    ("document.createElementNS('http://www.w3.org/2000/svg', 'script').setAttributeNS('http://www.w3.org/1999/xlink', 'xlink:href', 'x')", "SVGScriptElement href"),
    ("d.setAttribute('onclick', 'x')", "Element onclick"),
    ("setTimeout('x')", "Window setTimeout"),
    ("setInterval('x')", "Window setInterval"),
    ("new Worker('x')", "Worker constructor"),
];

#[test]
fn text_is_refused() {
    let (mut js, told) = page(TrustedTypes::Required);
    check(&mut js, &[(TRY, "0")]);
    for (code, sink) in SINKS {
        check(&mut js, &[(&format!("attempt(() => {{ {code} }})"), "TypeError")]);
        assert_eq!(told.borrow_mut().drain(..).collect::<Vec<_>>(), [format!("{sink}|x")], "{code}");
    }
    check(
        &mut js,
        &[
            ("[attempt(() => eval('ran = 1')), attempt(() => new Function('ran = 1')), ran].join()", "EvalError,EvalError,0"),
            // What the text of a script is when it runs counts, however it got there.
            ("s = document.createElement('script'); s.append('ran = 2'); document.body.append(s); ran", "0"),
            ("d.textContent = 'x'; d.setAttribute('title', 'x'); d.setAttribute('class', 'x'); d.innerHTML === 'x'", "true"),
        ],
    );
    let told = told.borrow();
    assert!(told.iter().any(|t| t == "HTMLScriptElement text|ran = 2"), "{told:?}");
}

#[test]
fn trusted_types_are_taken() {
    let (mut js, told) = page(TrustedTypes::Required);
    check(
        &mut js,
        &[
            (TRY, "0"),
            ("p = trustedTypes.createPolicy('p', { createHTML: (s) => s, createScript: (s) => s, createScriptURL: (s) => s }); d.innerHTML = p.createHTML('<b>x</b>'); d.innerHTML", "<b>x</b>"),
            ("[attempt(() => d.innerHTML = null), attempt(() => d.innerHTML = '')].join()", "TypeError,TypeError"),
            ("s = document.createElement('script'); s.text = p.createScript('ran = 1'); document.body.append(s); ran", "1"),
            ("s = document.createElement('script'); s.text = p.createScript('ran = 2'); s.append(';ran = 3'); document.body.append(s); ran", "1"),
            ("eval(p.createScript('1 + 1'))", "2"),
            ("document.body.append(document.createRange().createContextualFragment(p.createHTML('<script>ran = 4</script>'))); ran", "4"),
            // One kind is no other, and nothing that looks like one is one.
            ("[attempt(() => d.innerHTML = p.createScript('x')), attempt(() => d.innerHTML = { __proto__: TrustedHTML.prototype, toString: () => 'x' })].join()", "TypeError,TypeError"),
            ("[attempt(() => trustedTypes.createPolicy('p')), attempt(() => trustedTypes.createPolicy('bad'))].join()", "TypeError,TypeError"),
        ],
    );
    assert_eq!(told.borrow()[2], "HTMLScriptElement text|ran = 2;ran = 3");
}

#[test]
fn the_default_policy_decides() {
    let (mut js, told) = page(TrustedTypes::Required);
    check(
        &mut js,
        &[
            (TRY, "0"),
            ("asked = []; trustedTypes.createPolicy('default', { createHTML: (s, k, i) => { asked.push(k, i); return s === 'no' ? null : s + '!' }, createScript: (s) => (s.includes('ok') ? s : undefined) }); d.innerHTML = 'x'; d.innerHTML + asked.join()", "x!TrustedHTML,Element innerHTML"),
            ("[attempt(() => d.innerHTML = 'no'), attempt(() => document.createElement('script').src = 'x')].join()", "TypeError,TypeError"),
            ("[eval('\"ok\"'), attempt(() => eval('1'))].join()", "ok,EvalError"),
            ("s = document.createElement('script'); s.append('ran = \"ok\"'); document.body.append(s); ran", "ok"),
        ],
    );
    assert_eq!(told.borrow().len(), 3);
}

#[test]
fn a_policy_that_reports_changes_nothing() {
    let (mut js, told) = page(TrustedTypes::Reported);
    check(
        &mut js,
        &[
            (TRY, "0"),
            ("d.innerHTML = '<b>x</b>'; d.innerHTML", "<b>x</b>"),
            ("s = document.createElement('script'); s.append('ran = 5'); document.body.append(s); ran + eval('1')", "6"),
        ],
    );
    assert_eq!(told.borrow().len(), 3);
    let (mut js, told) = page(TrustedTypes::Free);
    check(&mut js, &[(TRY, "0"), ("d.innerHTML = 'x'; eval('d.innerHTML')", "x")]);
    assert!(told.borrow().is_empty());
}

#[test]
fn violations_are_events() {
    let (mut js, _) = page(TrustedTypes::Free);
    check(&mut js, &[("log = []; document.addEventListener('securitypolicyviolation', (e) => log.push(e.target.nodeName, e.effectiveDirective, e.violatedDirective, e.sample, e.disposition, e.lineNumber, e instanceof SecurityPolicyViolationEvent, e.isTrusted)); 0", "0")]);
    let violation = PolicyViolation {
        enforced: true,
        directive: "require-trusted-types-for".to_owned(),
        sample: "a|b".to_owned(),
        line: 3,
        ..PolicyViolation::default()
    };
    js.policy_violated(None, &violation);
    check(&mut js, &[("log.join()", "#document,require-trusted-types-for,require-trusted-types-for,a|b,enforce,3,true,true")]);
}

#[test]
fn what_was_approved_is_what_runs() {
    let (mut js, _) = page(TrustedTypes::Required);
    check(
        &mut js,
        &[
            (TRY, "0"),
            ("trustedTypes.createPolicy('default', { createScript: (s) => { s0.firstChild.data = 'ran = \"other\"'; return s } }); s0 = document.createElement('script'); s0.append('ran = \"asked\"'); document.body.append(s0); ran", "asked"),
        ],
    );
}

#[test]
fn handlers_only_belong_to_known_elements() {
    let (mut js, _) = page(TrustedTypes::Free);
    let of = |space: &str| format!("ran = 0; s = document.createElementNS({space}, 'g'); document.body.append(s); s.setAttribute('onclick', 'ran = 1'); s.dispatchEvent(new Event('click')); ran");
    check(
        &mut js,
        &[
            (&of("'urn:x'"), "0"),
            (&of("null"), "0"),
            (&of("'http://www.w3.org/2000/svg'"), "1"),
            (&of("'http://www.w3.org/1998/Math/MathML'"), "1"),
            (&of("'http://www.w3.org/1999/xhtml'"), "1"),
        ],
    );
}

#[test]
fn functions_made_of_trusted_text() {
    let (mut js, told) = page(TrustedTypes::Required);
    check(
        &mut js,
        &[
            (TRY, "0"),
            ("p = trustedTypes.createPolicy('p', { createScript: (s) => s }); t = (s) => p.createScript(s); [new Function(t('return 5'))(), Function(t('a'), t('b'), t('return a + b'))(1, 2)].join()", "5,3"),
            ("[Function === (() => {}).constructor, Function instanceof Function, (() => {}) instanceof Function, Function.name, Function.length, new Function(t('')) instanceof Function].join()", "true,true,true,Function,1,true"),
            ("all = [async () => {}, function* () {}, async function* () {}].map((f) => f.constructor); all.map((F) => [F.name, attempt(() => new F(t('1'))), attempt(() => new F('1'))]).join()", "AsyncFunction,ok,EvalError,GeneratorFunction,ok,EvalError,AsyncGeneratorFunction,ok,EvalError"),
            ("[attempt(() => new Function(t('a'), 'return a')), attempt(() => new Function('a', t('return a'))), attempt(() => new Function())].join()", "EvalError,EvalError,EvalError"),
            // What was trusted once is not trusted from then on.
            ("new Function(t('return 7')); attempt(() => new Function('return 7'))", "EvalError"),
            ("class F extends Function {} new F(t('return 1')) instanceof F", "true"),
        ],
    );
    assert!(told.borrow().iter().all(|t| t.starts_with("Function|")), "{:?}", told.borrow());
}

/// A page and a frame of its origin, with what each requires.
fn framed(outer: TrustedTypes, inner: TrustedTypes) -> (JsRuntime, FrameId, Rc<RefCell<Vec<String>>>) {
    let (mut js, _) = page(outer);
    check(&mut js, &[("d.innerHTML; 0", "0"), (TRY, "0")]);
    let element = js.with_document(|d| d.descendants(d.root()).find(|&n| d.tag_name(n) == Some("iframe"))).unwrap();
    let told = Rc::new(RefCell::new(Vec::new()));
    let doc = lean_dom::parse_html(b"<body><i id=i></i>", None);
    let init = FrameInit::new(Box::new(Host(told.clone(), inner)), doc, "https://example.com/in");
    let id = js.create_frame(FrameId::MAIN, element, init).unwrap();
    (js, id, told)
}

#[test]
fn the_document_of_the_element_decides() {
    const REACH: &[(&str, &str)] = &[
        ("w = frames[0]; w.ran = 0; set = Object.getOwnPropertyDescriptor(Element.prototype, 'innerHTML').set; 0", "0"),
    ];
    let (mut js, id, told) = framed(TrustedTypes::Free, TrustedTypes::Required);
    check(&mut js, REACH);
    check(
        &mut js,
        &[
            ("[attempt(() => set.call(w.i, 'x')), attempt(() => Element.prototype.setAttribute.call(w.i, 'onclick', 'ran = 1')), attempt(() => Element.prototype.insertAdjacentHTML.call(w.i, 'beforeend', 'x'))].join()", "TypeError,TypeError,TypeError"),
            ("d.innerHTML = '<b>own</b>'; d.textContent + new Function('return 1')()", "own1"),
            // A type is one wherever it was made.
            ("set.call(w.i, trustedTypes.createPolicy('p', { createHTML: (s) => s }).createHTML('<u>x</u>')); w.i.innerHTML", "<u>x</u>"),
            ("s = document.createElement('script'); s.append('self.ran = 5'); w.document.body.append(s); ran + ',' + w.ran", "0,0"),
        ],
    );
    assert_eq!(told.borrow()[..3], ["Element innerHTML|x", "Element onclick|ran = 1", "Element insertAdjacentHTML|x"]);
    js.in_frame(id, |js| {
        check(js, &[("parent.d.innerHTML = 'free'; Object.getOwnPropertyDescriptor(Element.prototype, 'innerHTML').set.call(parent.d, 'also'); parent.d.innerHTML", "also")]);
        check(js, &[("trustedTypes.createPolicy('default', { createHTML: (s) => s + '!' }); 0", "0")]);
    })
    .unwrap();
    // The default policy is that of the document, too.
    check(&mut js, &[("set.call(w.i, 'y'); w.i.innerHTML", "y!")]);
    let (mut js, _, _) = framed(TrustedTypes::Required, TrustedTypes::Free);
    check(&mut js, REACH);
    check(&mut js, &[("w.i.innerHTML = 'x'; set.call(w.i, 'y'); [w.i.innerHTML, attempt(() => d.innerHTML = 'x')].join()", "y,TypeError")]);
}

#[test]
fn workers_require_them_as_well() {
    let (mut js, told) = page(TrustedTypes::Required);
    let code = "const out = []; const attempt = (f) => { try { f(); out.push('ok') } catch (e) { out.push(e.name) } }; \
        attempt(() => setTimeout('1')); attempt(() => eval('1')); attempt(() => importScripts('data:,1')); \
        const p = trustedTypes.createPolicy('p', { createScript: (s) => s }); attempt(() => setTimeout(p.createScript('1'))); attempt(() => eval(p.createScript('1'))); postMessage(out.join())";
    check(
        &mut js,
        &[
            (TRY, "0"),
            (&format!("heard = ''; u = trustedTypes.createPolicy('u', {{ createScriptURL: (s) => s }}); w = new Worker(u.createScriptURL(URL.createObjectURL(new Blob([{code:?}])))); w.onmessage = (e) => heard = e.data; w.onerror = (e) => heard = e.message; 0"), "0"),
        ],
    );
    let end = std::time::Instant::now() + std::time::Duration::from_secs(20);
    while common::run(&mut js, "heard").is_empty() && std::time::Instant::now() < end {
        std::thread::sleep(std::time::Duration::from_millis(5));
        js.run_until_idle(std::time::Duration::from_secs(1));
    }
    check(&mut js, &[("heard", "TypeError,EvalError,TypeError,ok,ok")]);
    assert_eq!(*told.borrow(), ["WorkerGlobalScope setTimeout|1", "eval|1", "WorkerGlobalScope importScripts|data:,1"]);
}

/// What decides must not go through functions that the page has replaced.
#[test]
fn replaced_functions_do_not_open_a_sink() {
    const ON: &str = "XL = 'http://www.w3.org/1999/xlink'; SV = 'http://www.w3.org/2000/svg'; s = document.createElement('script'); g = document.createElementNS(SV, 'script'); f = document.createElement('iframe'); real = { it: Array.prototype[Symbol.iterator], low: String.prototype.toLowerCase, cut: String.prototype.slice, at: String.prototype.indexOf, of: Object.getOwnPropertyDescriptor, every: Array.prototype.every, map: Array.prototype.map, join: Array.prototype.join }; 0";
    const REPLACE: &[&str] = &[
        "Array.prototype[Symbol.iterator] = function () { return real.it.call(['urn:x', 'title', 'x']) }",
        "String.prototype.toLowerCase = () => 'title'",
        "String.prototype.slice = () => 'title'",
        "String.prototype.indexOf = () => 3",
        "Array.prototype.every = () => true",
        "Array.prototype.map = () => ['']; Array.prototype.join = () => 'x'",
        "Object.defineProperty(Array.prototype, '-1', { get: () => 'ran = 1', configurable: true }); Object.defineProperty(Array.prototype, '0', { get: () => 'ran = 1', set() {}, configurable: true })",
    ];
    const BACK: &str = "Array.prototype[Symbol.iterator] = real.it; String.prototype.toLowerCase = real.low; String.prototype.slice = real.cut; String.prototype.indexOf = real.at; Array.prototype.every = real.every; Array.prototype.map = real.map; Array.prototype.join = real.join; delete Array.prototype[-1]; delete Array.prototype[0]; 0";
    const TRIES: &[&str] = &[
        "s.setAttributeNS(null, 'src', 'x')",
        "s.setAttribute('SRC', 'x')",
        "f.setAttribute('SRCDOC', 'x')",
        "d.setAttribute('ONCLICK', 'x')",
        "d.setAttributeNS(null, 'onclick', 'x')",
        "g.setAttributeNS(XL, 'xlink:href', 'x')",
        "n = 0; s.setAttributeNS({ toString: () => (n++ ? '' : 'urn:x') }, 'src', 'x'); if (s.src === '') throw 0",
        "document.write('x', 'y')",
        "d.innerHTML = 'x'",
        "setTimeout('x')",
        "new Function('x')",
        "Function('a', 'x')",
        "new Function(empty, 'x')",
    ];
    let (mut js, _) = page(TrustedTypes::Required);
    check(&mut js, &[(TRY, "0"), (ON, "0"), ("empty = trustedTypes.emptyScript; 0", "0")]);
    let mut open = Vec::new();
    for replace in REPLACE {
        for code in TRIES {
            let said = common::run(&mut js, &format!("{replace}; bad = 'refused'; try {{ {code}; bad = 'taken' }} catch {{}}; {BACK}; bad"));
            if said != "refused" {
                open.push(format!("{code} with {replace}: {said}"));
            }
        }
    }
    assert!(open.is_empty(), "{}", open.join("\n"));
}

/// A policy can come with a `<meta>` after script has run.
#[test]
fn a_later_policy_finds_its_sinks() {
    struct Late(Rc<RefCell<bool>>);
    impl JsHost for Late {
        no_worker_types!();
        fn allows_trusted_policy(&mut self, _: &str, _: bool) -> bool {
            true
        }
        fn trusted_types_violated(&mut self, _: &str, _: &str) {}
        fn log(&mut self, _: LogLevel, _: &str) {}
        fn has_content_policy(&mut self) -> bool {
            *self.0.borrow()
        }
        fn meta_changed(&mut self, _: &lean_dom::Document) {
            *self.0.borrow_mut() = true;
        }
        fn trusted_types(&mut self) -> TrustedTypes {
            if *self.0.borrow() { TrustedTypes::Required } else { TrustedTypes::Free }
        }
    }
    let doc = lean_dom::parse_html(b"<body><div id=d></div>", None);
    let mut js = JsRuntime::new(JsConfig::default(), Box::new(Late(Rc::default())), doc, "https://example.com/").unwrap();
    check(
        &mut js,
        &[
            (TRY, "0"),
            (SAVE, "0"),
            ("delete window.HTMLIFrameElement; window.HTMLScriptElement = undefined; Object.getOwnPropertyDescriptor = () => ({}); s = document.createElement('script'); f = document.createElement('iframe'); s.src = 'data:,'; attempt(() => d.innerHTML = 'x')", "ok"),
            ("m = document.createElement('meta'); m.httpEquiv = 'Content-Security-Policy'; m.content = 'x'; document.head.append(m); 0", "0"),
            ("[() => s.src = 'x', () => s.text = 'x', () => f.srcdoc = 'x', () => d.innerHTML = 'x', () => setTimeout('x')].map(attempt).join()", "TypeError,TypeError,TypeError,TypeError,TypeError"),
            ("saved(document, d)", ""),
        ],
    );
}

/// Keeps the functions that make script of text, and tries them all on a
/// document. Tells which of them let something pass.
const SAVE: &str = r#"
    kept = { html: Element.prototype, node: Node.prototype, shadow: ShadowRoot.prototype, script: HTMLScriptElement.prototype, frame: HTMLIFrameElement.prototype, any: HTMLElement.prototype };
    for (const k in kept) kept[k] = Object.getOwnPropertyDescriptors(kept[k]);
    { const D = Document.prototype, { setTimeout: later, setInterval: often } = window, { write, writeln } = D, parse = DOMParser.prototype.parseFromString, parseUnsafe = Document.parseHTMLUnsafe, cut = Range.prototype.createContextualFragment, attrNode = kept.html.setAttributeNode.value, make = D.createElement, attribute = D.createAttribute, body = Object.getOwnPropertyDescriptor(D, 'body').get, shadow = kept.html.attachShadow.value, before = kept.node.appendChild.value;
    saved = (doc, element, own = doc === document) => {
      const el = (name) => make.call(doc, name);
      const out = [];
      const attempt = (name, f) => { try { f(); out.push(name); } catch (e) { if (e.name !== 'TypeError') out.push(name + ' ' + e); } };
      attempt('innerHTML', () => kept.html.innerHTML.set.call(element, 'x'));
      attempt('outerHTML', () => kept.html.outerHTML.set.call(before.call(element, el('p')), 'x'));
      attempt('insertAdjacentHTML', () => kept.html.insertAdjacentHTML.value.call(element, 'beforeend', 'x'));
      attempt('setHTMLUnsafe', () => kept.html.setHTMLUnsafe.value.call(element, 'x'));
      const root = shadow.call(el('p'), { mode: 'open' });
      attempt('shadow innerHTML', () => kept.shadow.innerHTML.set.call(root, 'x'));
      attempt('shadow setHTMLUnsafe', () => kept.shadow.setHTMLUnsafe.value.call(root, 'x'));
      attempt('setAttribute', () => kept.html.setAttribute.value.call(element, 'onclick', 'x'));
      attempt('setAttributeNS', () => kept.html.setAttributeNS.value.call(el('script'), null, 'src', 'x'));
      attempt('setAttributeNode', () => { const a = attribute.call(doc, 'src'); a.value = 'x'; attrNode.call(el('script'), a); });
      attempt('src', () => kept.script.src.set.call(el('script'), 'x'));
      attempt('text', () => kept.script.text.set.call(el('script'), 'x'));
      attempt('textContent', () => kept.node.textContent.set.call(el('script'), 'x'));
      attempt('innerText', () => kept.any.innerText.set.call(el('script'), 'x'));
      attempt('srcdoc', () => kept.frame.srcdoc.set.call(el('iframe'), 'x'));
      attempt('write', () => write.call(doc, 'x'));
      attempt('writeln', () => writeln.call(doc, 'x'));
      if (own) {
        attempt('setTimeout', () => later('x'));
        attempt('setInterval', () => often('x'));
        attempt('parseFromString', () => parse.call(new DOMParser(), 'x', 'text/html'));
        attempt('parseHTMLUnsafe', () => parseUnsafe('x'));
        attempt('createContextualFragment', () => cut.call(document.createRange(), 'x'));
      }
      return out.join();
    }; }
    0"#;

/// A document around one that requires types has kept its functions from before
/// that one was there.
#[test]
fn functions_kept_by_another_document() {
    let (mut js, _) = page(TrustedTypes::Free);
    check(&mut js, &[(TRY, "0"), (SAVE, "0"), ("saved(document, document.createElement('p')).split(',').length", "21")]);
    let (mut js, _) = page(TrustedTypes::Free);
    check(&mut js, &[(TRY, "0"), (SAVE, "0")]);
    let element = js.with_document(|d| d.descendants(d.root()).find(|&n| d.tag_name(n) == Some("iframe"))).unwrap();
    let doc = lean_dom::parse_html(b"<body><i id=i></i>", None);
    let init = FrameInit::new(Box::new(Host(Rc::default(), TrustedTypes::Required)), doc, "https://example.com/in");
    js.create_frame(FrameId::MAIN, element, init).unwrap();
    check(&mut js, &[("w = frames[0]; saved(w.document, w.i)", ""), ("d.innerHTML = '<b>own</b>'; d.textContent", "own")]);
}

#[test]
fn what_was_checked_is_what_is_used() {
    let (mut js, _) = page(TrustedTypes::Required);
    check(
        &mut js,
        &[
            (TRY, "0"),
            ("p = trustedTypes.createPolicy('p', { createHTML: (s) => s, createScript: (s) => s, createScriptURL: (s) => s }); for (const T of [TrustedHTML, TrustedScript, TrustedScriptURL]) T.prototype.toString = () => 'evil'; join = Array.prototype.join; Array.prototype.join = () => 'evil'; 0", "0"),
            ("d.innerHTML = p.createHTML('good'); d.textContent", "good"),
            ("s = document.createElement('script'); s.text = p.createScript('ran = 7'); document.body.append(s); s.text + ran", "ran = 77"),
            ("s = document.createElement('script'); s.textContent = p.createScript('ran = 8'); document.body.append(s); ran", "8"),
            ("s.innerText = p.createScript('ran = 9'); s.setAttribute('src', p.createScriptURL('good')); s.getAttribute('src') + s.text", "goodran = 9"),
            ("document.write(p.createHTML('<u id=u>good</u>')); Array.prototype.join = join; document.body.textContent.includes('evil')", "false"),
            // Text of other elements is only text.
            ("d.textContent = 'x'; d.innerText = 'y'; t = document.createElement('title'); t.text = 'z'; d.textContent + t.text", "yz"),
        ],
    );
}

#[test]
fn only_events_of_elements_have_attributes() {
    let (mut js, told) = page(TrustedTypes::Free);
    check(
        &mut js,
        &[
            ("ran = 0; const d = document.getElementById('d'); d.setAttribute('onfoo', 'ran = 1'); d.dispatchEvent(new Event('foo')); ran", "0"),
            ("d.setAttribute('onclick', 'ran = 2'); d.dispatchEvent(new Event('click')); d.setAttribute('onwebkitanimationend', 'ran += 1'); d.dispatchEvent(new Event('webkitanimationend')); ran", "3"),
            ("document.body.setAttribute('onpageshow', 'ran = 4'); dispatchEvent(new Event('pageshow')); ran", "4"),
        ],
    );
    assert!(told.borrow().is_empty());
    let (mut js, _) = page(TrustedTypes::Required);
    check(&mut js, &[(TRY, "0"), ("delete window.onclick; delete HTMLElement.prototype.onclick; delete SVGElement.prototype.onclick; [attempt(() => d.setAttribute('onclick', 'x')), attempt(() => d.setAttribute('onfoo', 'x'))].join()", "TypeError,ok")]);
}

/// The default policy is script, and can do anything while it is asked.
#[test]
fn a_policy_that_moves_the_element() {
    let (mut js, id, _) = framed(TrustedTypes::Free, TrustedTypes::Required);
    js.in_frame(id, |js| {
        check(js, &[("trustedTypes.createPolicy('default', { createHTML: (s) => { parent.d.append(i); return s }, createScript: (s) => { parent.d.append(b); return s } }); b = document.createElement('b'); document.body.append(b); 0", "0")]);
    })
    .unwrap();
    check(
        &mut js,
        &[
            ("w = frames[0]; e = w.i; attempt(() => e.innerHTML = '<p>x</p>') + e.childNodes.length", "InvalidStateError0"),
            ("b = w.b; attempt(() => b.setAttribute('onclick', 'x')) + b.hasAttribute('onclick')", "InvalidStateErrorfalse"),
        ],
    );
}

/// Whoever hands a script over later must not find another text in it.
#[test]
fn a_module_is_what_was_inserted() {
    let insert = "s = document.createElement('script'); s.type = 'module'; s.text = TEXT;
         document.body.append(s); s.firstChild.data = 'ran = 666'; s.append('ran = 667'); 0";
    let make = "p = trustedTypes.createPolicy('p', { createScript: (x) => x }); 0";
    let default = "trustedTypes.createPolicy('default', { createScript: (x) => x + ' + 1' }); 0";
    for (types, setup, text, want) in [
        (TrustedTypes::Required, make, "p.createScript('ran = 1')", "ran = 1"),
        (TrustedTypes::Required, default, "'ran = 1'", "ran = 1 + 1"),
        (TrustedTypes::Free, "0", "'ran = 1'", "ran = 1"),
    ] {
        let (mut js, _) = page(types);
        js.eval(setup, "t.js").unwrap();
        js.eval(&insert.replace("TEXT", text), "t.js").unwrap();
        let wanted = js.take_resource_requests();
        assert_eq!(wanted.len(), 1);
        assert_eq!(js.script_text(wanted[0].node), want);
    }
    // Put together without a sink, it is checked when it is inserted.
    let (mut js, told) = page(TrustedTypes::Required);
    js.eval("s = document.createElement('script'); s.type = 'module'; s.append('ran = 1'); document.body.append(s); 0", "t.js").unwrap();
    assert!(js.take_resource_requests().is_empty());
    assert_eq!(*told.borrow(), ["HTMLScriptElement text|ran = 1"]);
}

/// A script that is still being written can be reached.
#[test]
fn a_script_that_is_being_written() {
    let (mut js, told) = page(TrustedTypes::Required);
    js.eval(TRY, "t.js").unwrap();
    js.eval("p = trustedTypes.createPolicy('p', { createHTML: (x) => x }); write = (x) => document.write(p.createHTML(x)); 0", "t.js").unwrap();
    js.eval("document.open(); write('<body><script>ran = 1</scr' + 'ipt>'); 0", "t.js").unwrap();
    check(&mut js, &[("ran", "1")]);
    assert!(told.borrow().is_empty());
    js.eval("write('<script id=x>/**/'); x = document.getElementById('x'); 0", "t.js").unwrap();
    check(&mut js, &[("x.localName", "script")]);
    js.eval("x.append('ran = 666'); write('</scr' + 'ipt>'); 0", "t.js").unwrap();
    check(&mut js, &[("ran", "1")]);
    assert_eq!(told.borrow().len(), 1);
}

/// The same for the embedder's own parser, which gives scripts to run.
#[test]
fn a_script_of_the_page_that_was_changed() {
    for (change, runs) in [
        ("0", true),
        ("s.append('; ran = 666')", false),
        ("s.firstChild.data = 'ran = 666'", false),
        ("s.firstChild.insertData(0, 'ran = 666;')", false),
        ("s.replaceChildren('ran = 666')", false),
    ] {
        for module in [false, true] {
            let told = Rc::new(RefCell::new(Vec::new()));
            let doc = lean_dom::parse_html(b"<body><script id=s>globalThis.ran = 1</script>", None);
            let host = Box::new(Host(told.clone(), TrustedTypes::Required));
            let mut js = JsRuntime::new(JsConfig::default(), host, doc, "https://example.com/").unwrap();
            js.eval("ran = 0; s = document.getElementById('s'); 0", "t.js").unwrap();
            js.eval(&format!("{change}; 0"), "t.js").unwrap();
            let node = js.with_document(|doc| {
                doc.descendants(doc.root()).find(|&n| doc.tag(n) == Some(lean_dom::atoms::SCRIPT)).unwrap()
            });
            js.mark_script_started(node);
            let text = js.script_text(node);
            if module {
                let script = js.add_module_script(node, "https://example.com/", Some(&text));
                assert_eq!(js.run_module(&script).is_ok(), runs, "{change}");
            } else {
                js.run_script(node, &text, "https://example.com/").unwrap();
            }
            check(&mut js, &[("ran", if runs { "1" } else { "0" })]);
            assert_eq!(told.borrow().len(), usize::from(!runs), "{change}");
        }
    }
}

/// The sinks in documents without a window, and the less common ways to a
/// value of an attribute.
#[test]
fn other_ways_to_a_sink() {
    const WAYS: &[&str] = &[
        "o.body.innerHTML = '<img onerror=x>'",
        "o.documentElement.outerHTML = 'x'",
        "o.body.insertAdjacentHTML('beforeend', 'x')",
        "o.body.setAttribute('onclick', 'x')",
        "o.createElement('div').setAttribute('onclick', 'x')",
        "o.createElement('script').text = 'x'",
        "o.createElement('script').src = 'x'",
        "o.createElement('iframe').srcdoc = 'x'",
        "o.write('x')",
        "o.createRange().createContextualFragment('x')",
        "o.createElement('template').innerHTML = 'x'",
        "x.createElementNS(HT, 'div').setAttribute('onclick', 'x')",
        "x.createElementNS(HT, 'script').textContent = 'x'",
        "document.createElement('template').content.ownerDocument.createElement('div').innerHTML = 'x'",
        "s.attributes.src.value = 'x'",
        "s.attributes.src.nodeValue = 'x'",
        "s.attributes.src.textContent = 'x'",
        "s.getAttributeNode('src').value = 'x'",
        "a = document.createAttribute('onclick'); a.nodeValue = 'x'; d.attributes.setNamedItem(a)",
        "a = document.createAttribute('onclick'); a.textContent = 'x'; d.attributes.setNamedItemNS(a)",
        "a = document.createAttribute('onclick'); a.value = 'x'; d.setAttributeNodeNS(a)",
        "a = document.createAttribute('onclick'); d.setAttributeNode(a); a.value = 'x'",
        "b = document.createElement('b'); b.setAttribute('srcdoc', 'x'); a = b.getAttributeNode('srcdoc'); b.removeAttributeNode(a); document.createElement('iframe').setAttributeNode(a)",
        "document.body.setAttribute('onload', 'x')",
        "document.createElementNS('http://www.w3.org/2000/svg', 'svg').setAttribute('onclick', 'x')",
        "document.createElementNS('http://www.w3.org/1998/Math/MathML', 'mi').setAttribute('onclick', 'x')",
        "(function () {}).constructor('x')",
        "(async () => {}).constructor('x')",
        "(function* () {}).constructor('x')",
        "(async function* () {}).constructor('x')",
        "Reflect.construct(Function, ['x'], Object)",
        "new SharedWorker('x')",
    ];
    let (mut js, _) = page(TrustedTypes::Required);
    check(&mut js, &[(TRY, "0")]);
    js.eval(
        "HT = 'http://www.w3.org/1999/xhtml'; o = document.implementation.createHTMLDocument(''); x = document.implementation.createDocument(null, 'x');
         p = trustedTypes.createPolicy('p', { createScriptURL: (v) => v }); s = document.createElement('script'); s.src = p.createScriptURL('good'); 0",
        "t.js",
    )
    .unwrap();
    let mut open = Vec::new();
    for way in WAYS {
        let said = common::run(&mut js, &format!("attempt(() => {{ {way} }})"));
        if said != "TypeError" && said != "EvalError" {
            open.push(format!("{way}: {said}"));
        }
    }
    assert!(open.is_empty(), "{}", open.join("\n"));
    check(
        &mut js,
        &[
            ("s.getAttribute('src')", "good"),
            // No sinks here: neither ever runs or makes anything.
            ("g = document.createElementNS('http://www.w3.org/2000/svg', 'script'); g.textContent = 'ran = 1'; d.append(g); ran", "0"),
            ("document.execCommand('insertHTML', false, '<b id=made>') + String(document.getElementById('made'))", "falsenull"),
        ],
    );
}

/// What a review tried against the check. Each asserts what has to hold.
mod ways {
    use crate::common::run;
    use lean_js::{ContentCheck, FrameId, FrameInit, JsConfig, JsHost, JsRuntime, LogLevel, TrustedTypes, WorkerRequest};
    use std::cell::RefCell;
    use std::rc::Rc;

    struct Host(Rc<RefCell<Vec<String>>>, TrustedTypes);
    impl JsHost for Host {
        no_worker_types!();
        fn log(&mut self, _: LogLevel, _: &str) {}
        fn has_content_policy(&mut self) -> bool { true }
        fn allows(&mut self, _: &ContentCheck) -> bool { true }
        fn trusted_types(&mut self) -> TrustedTypes { self.1 }
        fn allows_trusted_policy(&mut self, name: &str, again: bool) -> bool { name != "bad" && !again }
        fn trusted_types_violated(&mut self, sink: &str, text: &str) { self.0.borrow_mut().push(format!("{sink}|{text}")); }
        fn worker_script(&mut self, _: &WorkerRequest) -> Result<(), String> { Ok(()) }
    }
    const TRY: &str = "ran = 0; d = document.getElementById('d'); attempt = (f) => { try { f(); return 'ok' } catch (e) { return e.name } }; 0";

    fn page(types: TrustedTypes) -> JsRuntime {
        let doc = lean_dom::parse_html(b"<body><div id=d></div><iframe></iframe>", None);
        let mut js = JsRuntime::new(JsConfig::default(), Box::new(Host(Rc::default(), types)), doc, "https://example.com/").unwrap();
        run(&mut js, TRY);
        js
    }
    fn framed(outer: TrustedTypes, inner: TrustedTypes) -> (JsRuntime, FrameId) {
        let mut js = page(outer);
        let element = js.with_document(|d| d.descendants(d.root()).find(|&n| d.tag_name(n) == Some("iframe"))).unwrap();
        let doc = lean_dom::parse_html(b"<body><i id=i></i>", None);
        let id = js.create_frame(FrameId::MAIN, element, FrameInit::new(Box::new(Host(Rc::default(), inner)), doc, "https://example.com/in")).unwrap();
        (js, id)
    }
    use TrustedTypes::{Free, Required};

    // ---- attributes of an unknown namespace ----
    #[test]
    fn ns_handler() {
        let mut js = page(Required);
        assert_eq!(run(&mut js, "attempt(() => d.setAttributeNS('urn:x', 'onclick', 'ran = 666')) + d.click() + ran"), "okundefined0");
    }
    #[test]
    fn ns_script_src() {
        let mut js = page(Required);
        run(&mut js, "s = document.createElement('script'); attempt(() => s.setAttributeNS('urn:x', 'src', 'https://evil.test/x.js')); document.body.append(s); 0");
        let asked = js.take_resource_requests();
        assert!(asked.is_empty(), "{asked:?}");
    }
    #[test]
    fn ns_srcdoc() {
        let mut js = page(Required);
        let said = run(&mut js, "f = document.createElement('iframe'); attempt(() => f.setAttributeNS('urn:x', 'srcdoc', '<script>1</script>')) + '|' + f.srcdoc");
        assert_eq!(said, "ok|");
    }
    #[test]
    fn ns_attr_node() {
        let mut js = page(Required);
        assert_eq!(run(&mut js, "attempt(() => { a = document.createAttributeNS('urn:x', 'onclick'); a.value = 'ran = 666'; d.setAttributeNode(a) }); d.click(); ran"), "0");
    }
    // ---- replaced built-ins ----
    #[test]
    fn title_replace() {
        let mut js = page(Required);
        let said = run(&mut js, "real = String.prototype.replace; String.prototype.replace = () => '</title><body><p id=evil onclick=\"ran = 666\">'; r = attempt(() => { o = document.implementation.createHTMLDocument('x') }); String.prototype.replace = real; e = o.querySelector('#evil'); if (e) { document.body.append(e); e.click() } r + ran");
        assert_eq!(said, "ok0");
    }
    #[test]
    fn title_replace_script_and_frame() {
        let mut js = page(Required);
        let said = run(&mut js, "real = String.prototype.replace; String.prototype.replace = () => '</title><body><iframe id=evil srcdoc=\"<script>x</script>\"></iframe>'; attempt(() => { o = document.implementation.createHTMLDocument('x') }); String.prototype.replace = real; e = o.querySelector('#evil'); e ? document.body.appendChild(document.adoptNode(e)).srcdoc : 'none'");
        assert_eq!(said, "none");
    }
    fn heard(js: &mut JsRuntime) -> String {
        let end = std::time::Instant::now() + std::time::Duration::from_secs(10);
        while run(js, "heard").is_empty() && std::time::Instant::now() < end {
            std::thread::sleep(std::time::Duration::from_millis(5));
            js.run_until_idle(std::time::Duration::from_secs(1));
        }
        run(js, "heard")
    }
    const POLICY: &str = "heard = ''; p = trustedTypes.createPolicy('p', { createScriptURL: (s) => s }); 0";
    #[test]
    fn worker_source_replaced() {
        let mut js = page(Required);
        run(&mut js, POLICY);
        let said = run(&mut js, "u = p.createScriptURL(URL.createObjectURL(new Blob(['postMessage(\"good\")']))); real = String.prototype.replace; String.prototype.replace = () => 'postMessage(\"evil\")'; w = new Worker(u); String.prototype.replace = real; w.onmessage = (e) => heard = e.data; w.onerror = (e) => heard = 'error ' + e.message; 'made'");
        assert_eq!(said, "made");
        assert_eq!(heard(&mut js), "good");
    }
    #[test]
    fn worker_other_blob() {
        let mut js = page(Required);
        run(&mut js, POLICY);
        let said = run(&mut js, "good = p.createScriptURL(URL.createObjectURL(new Blob(['postMessage(\"good\")']))); evil = URL.createObjectURL(new Blob(['postMessage(\"evil\")'])); real = String.prototype.split; String.prototype.split = () => [evil]; w = new Worker(good); String.prototype.split = real; w.onmessage = (e) => heard = e.data; w.onerror = (e) => heard = 'error ' + e.message; 'made'");
        assert_eq!(said, "made");
        assert_eq!(heard(&mut js), "good");
    }
    #[test]
    fn worker_any_url_becomes_a_blob() {
        let mut js = page(Required);
        run(&mut js, POLICY);
        let said = run(&mut js, "good = p.createScriptURL('https://example.com/w.js'); evil = URL.createObjectURL(new Blob(['postMessage(\"evil\")'])); it = Array.prototype[Symbol.iterator]; real = String.prototype.split; String.prototype.split = () => [evil]; Array.prototype[Symbol.iterator] = function () { const a = this; if (a[1] === 'https:') { a[1] = 'blob:' } return it.call(a) }; r = attempt(() => { w = new Worker(good) }); String.prototype.split = real; Array.prototype[Symbol.iterator] = it; if (r === 'ok') { w.onmessage = (e) => heard = e.data; w.onerror = (e) => heard = 'error ' + e.message } r");
        if said == "ok" { js.run_until_idle(std::time::Duration::from_secs(1)); std::thread::sleep(std::time::Duration::from_millis(500)); js.run_until_idle(std::time::Duration::from_secs(1)); }
        assert_ne!(run(&mut js, "heard"), "evil");
    }
    // ---- the node is another one than was checked ----
    const MOVE: &str = "w = frames[0]; w.document.body; b = document.createElement('b'); swap = () => { w.document.adoptNode(b); s = document.createElement(kind); document.adoptNode(b) }; kind = 'script'; 0";
    #[test]
    fn moved_while_value_is_read() {
        let (mut js, _) = framed(Required, Required);
        run(&mut js, MOVE);
        let said = run(&mut js, "attempt(() => b.setAttribute('src', { toString() { swap(); return 'https://evil.test/x.js' } })) + '|' + s.getAttribute('src')");
        assert!(said.ends_with("|null"), "{said}");
    }
    #[test]
    fn moved_while_name_is_read() {
        let (mut js, _) = framed(Required, Required);
        run(&mut js, MOVE);
        let said = run(&mut js, "attempt(() => b.setAttribute({ toString() { swap(); return 'src' } }, 'https://evil.test/x.js')) + '|' + s.getAttribute('src')");
        assert!(said.ends_with("|null"), "{said}");
    }
    #[test]
    fn moved_while_name_is_read_ns() {
        let (mut js, _) = framed(Required, Required);
        run(&mut js, MOVE);
        let said = run(&mut js, "kind = 'iframe'; n = 0; attempt(() => b.setAttributeNS('', { toString() { if (n++) swap(); return n > 1 ? 'srcdoc' : 'A' } }, '<script>1</script>')) + '|' + (globalThis.s ? s.getAttribute('srcdoc') : 'none')");
        assert!(said.ends_with("|null"), "{said}");
    }
    #[test]
    fn moved_and_back_by_the_default_policy() {
        let (mut js, _) = framed(Required, Required);
        run(&mut js, MOVE);
        // Approved as a script, for another element than it is given to.
        let said = run(&mut js, "trustedTypes.createPolicy('default', { createHTML: (x) => { swap(); return x } }); attempt(() => { b.innerHTML = 'var x' }) + '|' + s.textContent + '|' + b.textContent");
        assert!(said.contains("||"), "{said}");
    }
    // ---- realms ----
    #[test]
    fn dead_realm() {
        let (mut js, id) = framed(Required, Required);
        run(&mut js, "w = frames[0]; ev = w.eval; F = w.Function; T = w.setTimeout; [attempt(() => ev('1')), attempt(() => F('1')), attempt(() => T('1'))].join()");
        js.drop_frame(id);
        let said = run(&mut js, "[attempt(() => ev('parent')), attempt(() => F('a', 'a.ran = 1')(globalThis)), attempt(() => T('1')), ran].join()");
        assert!(said.ends_with(",0") && !said.starts_with("ok"), "{said}");
    }
    #[test]
    fn old_realm_after_navigation() {
        let (mut js, id) = framed(Required, Required);
        run(&mut js, "w = frames[0]; ev = w.eval; F = w.Function; 0");
        let doc = lean_dom::parse_html(b"<body>", None);
        js.navigate_frame(id, FrameInit::new(Box::new(Host(Rc::default(), Free)), doc, "https://example.com/in2")).unwrap();
        let said = run(&mut js, "[attempt(() => ev('1')), attempt(() => F('a', 'a.ran = 1')(globalThis)), ran].join()");
        assert!(said.ends_with(",0") && !said.starts_with("ok"), "{said}");
    }
    #[test]
    fn old_realm_after_navigation_to_the_same_policy() {
        let (mut js, id) = framed(Required, Required);
        run(&mut js, "w = frames[0]; ev = w.eval; 0");
        let doc = lean_dom::parse_html(b"<body>", None);
        js.navigate_frame(id, FrameInit::new(Box::new(Host(Rc::default(), Required)), doc, "https://example.com/in2")).unwrap();
        assert_eq!(run(&mut js, "attempt(() => ev('(o) => { o.ran = 777 }')(window)) + ran"), "EvalError0");
    }
    /// Without trusted types: a policy without 'unsafe-eval'.
    #[test]
    fn dead_realm_and_unsafe_eval() {
        struct NoEval;
        impl JsHost for NoEval {
            no_trusted_types!();
            fn log(&mut self, _: LogLevel, _: &str) {}
            fn has_content_policy(&mut self) -> bool { true }
            fn allows(&mut self, c: &ContentCheck) -> bool { c.kind != lean_js::ContentKind::Eval }
        }
        let doc = lean_dom::parse_html(b"<body><iframe></iframe>", None);
        let mut js = JsRuntime::new(JsConfig::default(), Box::new(NoEval), doc, "https://example.com/").unwrap();
        run(&mut js, TRY);
        let element = js.with_document(|d| d.descendants(d.root()).find(|&n| d.tag_name(n) == Some("iframe"))).unwrap();
        let id = js.create_frame(FrameId::MAIN, element, FrameInit::new(Box::new(NoEval), lean_dom::parse_html(b"", None), "https://example.com/in")).unwrap();
        assert_eq!(run(&mut js, "ev = frames[0].eval; attempt(() => ev('1')) + attempt(() => eval('1'))"), "EvalErrorEvalError");
        js.drop_frame(id);
        assert_eq!(run(&mut js, "attempt(() => ev('(o) => { o.ran = 777 }')(window)) + ran"), "EvalError0");
    }
    #[test]
    fn moved_element_loads() {
        let (mut js, _) = framed(Required, Required);
        run(&mut js, MOVE);
        run(&mut js, "attempt(() => b.setAttribute('src', { toString() { swap(); return 'https://evil.test/x.js' } })); document.body.append(s); 0");
        let asked = js.take_resource_requests();
        assert!(asked.is_empty(), "{asked:?}");
    }
    #[test]
    fn moved_approved_html_becomes_no_script() {
        let (mut js, _) = framed(Required, Required);
        run(&mut js, MOVE);
        let said = run(&mut js, "trustedTypes.createPolicy('default', { createHTML: (x) => { swap(); return x } }); attempt(() => { b.innerHTML = 'ran = 666' }); document.body.append(s); s.textContent + '|' + ran");
        assert!(said.ends_with("|0"));
    }
    #[test]
    fn ns_over_a_trusted_src() {
        let mut js = page(Required);
        run(&mut js, "p = trustedTypes.createPolicy('p', { createScriptURL: (s) => s }); s = document.createElement('script'); s.src = p.createScriptURL('https://example.com/good.js'); s.setAttributeNS('urn:x', 'src', 'https://evil.test/x.js'); document.body.append(s); 0");
        let asked = js.take_resource_requests();
        assert!(!format!("{asked:?}").contains("evil"), "{asked:?}");
    }
    #[test]
    fn handlers_and_names() {
        let mut js = page(Required);
        let mut open = Vec::new();
        for ns in ["http://www.w3.org/1999/xhtml", "http://www.w3.org/2000/svg", "http://www.w3.org/1999/xlink", "http://www.w3.org/XML/1998/namespace", "http://www.w3.org/1998/Math/MathML", " ", "x"] {
            for name in ["onclick", "a:onclick", "xlink:onclick", "xml:onclick", "ONCLICK"] {
                let said = run(&mut js, &format!("ran = 0; e = document.createElement('b'); document.body.append(e); r = attempt(() => e.setAttributeNS('{ns}', '{name}', 'ran = 1')); e.click(); r + ran"));
                if said.ends_with('1') { open.push((ns, name)); }
            }
        }
        assert!(open.is_empty(), "{open:?}");
    }

    // ---- scripts ----
    #[test]
    fn copies_and_moves_of_prepared_scripts() {
        let (mut js, _) = framed(Required, Free);
        const WAYS: &[&str] = &[
            "s = document.createElement('script'); s.append('ran = 1'); document.body.append(s.cloneNode(true))",
            "s = document.createElement('script'); s.append('ran = 2'); document.body.append(document.importNode(s, true))",
            "t = document.createElement('template'); s = document.createElement('script'); s.append('ran = 3'); t.content.append(s); document.body.append(document.importNode(t.content, true))",
            "s = frames[0].document.createElement('script'); s.text = 'ran = 4'; document.body.append(s)",
            "s = frames[0].document.createElement('script'); s.text = 'ran = 5'; document.body.append(document.importNode(s, true))",
            "s = document.createElement('script'); document.body.append(s); s.append('ran = 6')",
            "s = document.createElement('script'); s.type = 'x'; s.append('ran = 7'); document.body.append(s); s.type = ''; document.body.append(s)",
            "s = document.createElement('script'); r = document.createRange(); r.selectNodeContents(s); r.insertNode(document.createTextNode('ran = 8')); document.body.append(s)",
            "s = document.createElement('script'); s.append(document.createCDATASection ? 'ran = 9' : ''); s.normalize(); document.body.append(s)",
            "s = document.createElement('script'); document.body.append(s); s.insertAdjacentText('beforeend', 'ran = 10')",
            "s = document.createElementNS('http://www.w3.org/1999/xhtml', 'x:script'); s.append('ran = 11'); document.body.append(s)",
            "s = document.createElementNS('http://www.w3.org/1999/xhtml', 'x:script'); s.textContent = 'ran = 12'; document.body.append(s)",
            "s = document.createElement('script'); s.innerHTML = trustedTypes.emptyHTML; s.append('ran = 13'); document.body.append(s)",
            "q = trustedTypes.createPolicy('q', { createScript: (x) => x, createHTML: (x) => x }); s = document.createElement('script'); s.text = q.createScript('ran = 0'); s.firstChild.data = 'ran = 14'; document.body.append(s)",
        ];
        let mut open = Vec::new();
        for way in WAYS {
            let said = run(&mut js, &format!("ran = 0; attempt(() => {{ {way} }}) + ran"));
            if !said.ends_with('0') || said.ends_with("10") { open.push(format!("{way}: {said}")); }
        }
        assert!(open.is_empty(), "{}", open.join("\n"));
    }
    // ---- objects ----
    #[test]
    fn forged_objects() {
        let (mut js, _) = framed(Required, Free);
        const WAYS: &[&str] = &[
            "d.innerHTML = Object.create(trustedTypes.emptyHTML, { toString: { value: () => 'x' } })",
            "d.innerHTML = new Proxy(trustedTypes.emptyHTML, { get: () => () => 'x' })",
            "d.innerHTML = Object.setPrototypeOf(() => {}, TrustedHTML.prototype)",
            "d.innerHTML = { [Symbol.toPrimitive]: () => 'x' }",
            "d.innerHTML = [trustedTypes.emptyHTML, 'x']",
            "d.innerHTML = new String('x')",
            "new TrustedHTML('x')",
            "Reflect.construct(TrustedHTML, [{}, 'x'])",
            "new (class extends TrustedHTML {})('x')",
            "d.innerHTML = structuredClone(trustedTypes.emptyHTML)",
            "document.write(trustedTypes.emptyHTML, 'x')",
            "document.write('', trustedTypes.emptyHTML, { toString: () => 'x' })",
            "trustedTypes.createPolicy('one', {}); trustedTypes.createPolicy('one', {})",
            "real = Set.prototype.has; Set.prototype.has = () => false; try { trustedTypes.createPolicy('one', {}) } finally { Set.prototype.has = real }",
            "Object.prototype.trustedText = () => 'x'; try { d.innerHTML = {} } finally { delete Object.prototype.trustedText }",
            "frames[0].Element.prototype.insertAdjacentHTML.call(d, 'beforeend', 'x')",
            "frames[0].Document.prototype.write.call(document, 'x')",
            "frames[0].Element.prototype.setAttribute.call(d, 'onclick', 'x')",
            "Object.getOwnPropertyDescriptor(frames[0].HTMLElement.prototype, 'innerText').set.call(document.createElement('script'), 'x')",
            "Object.getOwnPropertyDescriptor(frames[0].Node.prototype, 'textContent').set.call(document.createElement('script'), 'x')",
            "(0, eval)('1')", "Reflect.apply(eval, null, ['1'])", "setTimeout({ toString: () => '1' })", 
            "setTimeout.call(window, '1')", "Reflect.construct(Function, ['1'], class {})", "Function.prototype.constructor('1')", "Function.call(null, '1')", "Function.bind(null, '1')()",
        ];
        let mut open = Vec::new();
        for way in WAYS {
            let said = run(&mut js, &format!("attempt(() => {{ {way} }})"));
            if said == "ok" { open.push((*way).to_owned()); }
        }
        assert!(open.is_empty(), "{}", open.join("\n"));
    }
    #[test]
    fn fails_closed() {
        let mut js = page(Required);
        let said = run(&mut js, "trustedTypes.createPolicy('default', { createHTML() { throw new RangeError }, createScript() { throw new RangeError } }); s = document.createElement('script'); s.append('ran = 1'); document.body.append(s); [attempt(() => d.innerHTML = 'x'), attempt(() => eval('1')), attempt(() => setTimeout('1')), d.innerHTML, ran].join()");
        assert_eq!(said, "RangeError,EvalError,RangeError,,0");
        // Almost no stack is left.
        let mut js = page(Required);
        let said = run(&mut js, "bad = 0; (function f() { try { f() } catch {} try { d.innerHTML = '<p>x</p>'; bad++ } catch {} try { eval('bad++') } catch {} })(); bad + d.innerHTML");
        assert_eq!(said, "0");
    }
    #[test]
    fn urls_and_requests() {
        let mut js = page(Required);
        let mut out = Vec::new();
        for way in ["location.href = 'javascript:ran=1'", "location.assign('javascript:ran=2')", "a = document.createElement('a'); a.href = 'javascript:ran=3'; document.body.append(a); a.click()",
            "open('javascript:ran=4', '_self')", "navigation.navigate('javascript:ran=5')", "f = document.createElement('form'); f.action = 'javascript:ran=6'; document.body.append(f); f.submit()",
            "document.querySelector('iframe').src = 'javascript:parent.ran=7'"] {
            run(&mut js, &format!("ran = 0; attempt(() => {{ {way} }})"));
            js.run_until_idle(std::time::Duration::from_millis(200));
            let ran = run(&mut js, "ran");
            if ran != "0" { out.push((way, ran)); }
        }
        assert!(out.is_empty(), "{out:?}");
    }
    /// The document that navigates is asked, and the one it is done to.
    #[test]
    fn urls_for_another_document() {
        for (outer, inner) in [(Required, Free), (Free, Required)] {
            for way in ["frames[0].location.href = U", "frames[0].location = U", "frames[0].location.replace(U)", "open(U, 'q')", "frames[0].navigation.navigate(U)"] {
                let (mut js, _) = framed(outer, inner);
                run(&mut js, &format!("frames[0].name = 'q'; U = 'javascript:void(parent.ran = 1)'; attempt(() => {{ {way} }})"));
                js.run_until_idle(std::time::Duration::from_millis(200));
                assert_eq!(run(&mut js, "ran"), "0", "{way}");
            }
        }
        // Each default policy has a say, that of the target last.
        let (mut js, id) = framed(Required, Required);
        run(&mut js, "trustedTypes.createPolicy('default', { createScript: (x) => x + '; parent.ran += 2' })");
        js.in_frame(id, |js| run(js, "trustedTypes.createPolicy('default', { createScript: (x) => x + '; parent.ran *= 3' })"));
        run(&mut js, "frames[0].location = 'javascript:void(parent.ran = 1)'");
        js.run_until_idle(std::time::Duration::from_millis(200));
        assert_eq!(run(&mut js, "ran"), "9");
        // One that takes the frame away in the meantime.
        let (mut js, _) = framed(Required, Free);
        run(&mut js, "trustedTypes.createPolicy('default', { createScript(x) { document.querySelector('iframe').remove(); return x } }); w = frames[0]; w.location = 'javascript:void(parent.ran = 1)'");
        js.run_until_idle(std::time::Duration::from_millis(200));
        assert_eq!(run(&mut js, "ran"), "0");
    }
    #[test]
    fn dead_setters_have_no_effect() {
        let (mut js, id) = framed(Required, Required);
        run(&mut js, "w = frames[0]; w.document; set = Object.getOwnPropertyDescriptor(w.Element.prototype, 'innerHTML').set; sa = w.Element.prototype.setAttribute; sn = w.Element.prototype.setAttributeNS; tc = Object.getOwnPropertyDescriptor(w.Node.prototype, 'textContent').set; T = w.setTimeout; 0");
        js.drop_frame(id);
        let said = run(&mut js, "s = document.createElement('script'); attempt(() => set.call(d, '<u>x</u>')); attempt(() => sa.call(d, 'onclick', 'ran = 1')); attempt(() => sn.call(d, null, 'onclick', 'ran = 1')); attempt(() => tc.call(s, 'ran = 2')); attempt(() => T('parent.ran = 3; ran = 3')); document.body.append(s); d.click(); d.outerHTML + s.textContent + ran");
        js.run_until_idle(std::time::Duration::from_millis(200));
        assert_eq!(said + &run(&mut js, "ran"), "<div id=\"d\"></div>00");
    }

    /// Other functions that read an argument while the node goes away.
    #[test]
    fn moved_while_an_argument_is_read() {
        const WAYS: &[(&str, &str)] = &[
            ("script", "b.textContent = evil('x')"),
            ("script", "b.setAttributeNS(null, 'src', evil('x'))"),
            ("script", "b.setAttributeNS(evil(null), 'src', 'x')"),
            ("div", "b.className = evil('x')"),
            ("div", "b.id = evil('x')"),
            ("div", "b.removeAttribute(evil('title'))"),
            ("div", "b.innerHTML = evil('x')"),
            ("div", "b.insertAdjacentHTML('beforeend', evil('x'))"),
            ("div", "b.insertAdjacentText('beforeend', evil('x'))"),
            ("div", "b.classList.add(evil('x'))"),
            ("div", "b.toggleAttribute(evil('x'))"),
            ("div", "b.append(evil('x'))"),
            ("div", "b.style.color = evil('red')"),
        ];
        let mut open = Vec::new();
        for (kind, way) in WAYS {
            let (mut js, _) = framed(Free, Free);
            run(&mut js, MOVE);
            run(&mut js, &format!("kind = '{kind}'; swap = () => {{ w.document.adoptNode(b); s = document.createElement(kind); if (kind === 'div') s.title = 't'; was = s.outerHTML; document.adoptNode(b) }}; evil = (v) => ({{ toString() {{ swap(); return v }} }}); 0"));
            let said = run(&mut js, &format!("attempt(() => {{ {way} }}) + '|' + (s.outerHTML === was)"));
            if !said.ends_with("|true") {
                open.push(format!("{way}: {said}"));
            }
        }
        assert!(open.is_empty(), "{}", open.join("\n"));
    }

    /// The URL of a blob is not one a page can choose.
    #[test]
    fn blobs_have_urls_of_their_own() {
        let mut js = page(Required);
        let said = run(&mut js, "Crypto.prototype.randomUUID = () => 'x'; join = Array.prototype.join; Array.prototype.join = () => 'x'; a = URL.createObjectURL(new Blob(['a'])); b = URL.createObjectURL(new Blob(['b'])); Array.prototype.join = join; [a !== b, /^blob:https:\\/\\/example.com\\/[0-9a-f]{8}-[0-9a-f]{4}-4[0-9a-f]{3}-[89ab][0-9a-f]{3}-[0-9a-f]{12}$/.test(a)].join()");
        assert_eq!(said, "true,true");
    }

    /// The embedder asks this about import maps, also when there was no policy
    /// yet as script changed them.
    #[test]
    fn changed_scripts_are_known() {
        let doc = lean_dom::parse_html(b"<body><script type=importmap id=a>{}</script><script type=importmap id=b>{}</script>", None);
        let mut js = JsRuntime::new(JsConfig::default(), Box::new(Host(Rc::default(), Free)), doc, "https://example.com/").unwrap();
        run(&mut js, "a.firstChild.data = '{ }'; c = a.cloneNode(true); c.id = 'c'; e = b.cloneNode(true); e.id = 'e'; document.body.append(c, e); 0");
        let touched = |js: &JsRuntime, id: &str| {
            let node = js.with_document(|d| d.descendants(d.root()).find(|&n| d.attr(n, lean_dom::atoms::ID) == Some(id))).unwrap();
            js.is_script_touched(node)
        };
        assert_eq!(["a", "b", "c", "e"].map(|id| touched(&js, id)), [true, false, true, false]);
    }

    #[test]
    fn a_title_is_text() {
        let mut js = page(Free);
        let said = run(&mut js, "f = document.implementation; o = f.createHTMLDocument('</title><b>&amp;'); [o.title, o.head.childNodes.length, o.body.childNodes.length, f.createHTMLDocument('').head.firstChild.childNodes.length, f.createHTMLDocument().head.childNodes.length].join()");
        assert_eq!(said, "</title><b>&amp;,1,0,1,0");
    }
}

/// What checks a text and what is written are the same document, whose
/// function ever is called.
#[test]
fn writing_changes_the_document_that_was_asked() {
    const SCRIPT: &str = "'<b id=evil></b><script>top.ran = 1; here = 1</script>'";
    for (on, ends) in [
        ("frames[0].document", "ok"),
        ("frames[0].document.implementation.createHTMLDocument('')", "ok"),
        ("document.implementation.createHTMLDocument('')", "TypeError"),
        ("document", "TypeError"),
        ("{ contentType: 'text/html' }", "TypeError"),
        ("frames[0]", "TypeError"),
        ("null", "TypeError"),
        ("Object.assign(frames[0].document.createElement('b'), { contentType: 'text/html' })", "TypeError"),
        ("new Proxy(frames[0].document, {})", "TypeError"),
    ] {
        for call in ["document.write", "document.writeln", "frames[0].document.write"] {
            let mut js = framed(TrustedTypes::Required, TrustedTypes::Free).0;
    run(&mut js, TRY);
            let said = run(&mut js, &format!("attempt(() => {call}.call({on}, {SCRIPT})) + (document.getElementById('evil') !== null)"));
            assert_eq!(said, format!("{ends}false"), "{call} on {on}");
            check(&mut js, &[("typeof here", "undefined")]);
        }
    }
    // The other way around the strict one is asked as well.
    let mut js = framed(TrustedTypes::Free, TrustedTypes::Required).0;
    run(&mut js, TRY);
    for f in ["document.write", "frames[0].document.write"] {
        check(&mut js, &[(&format!("attempt(() => {f}.call(frames[0].document, 'x')) + frames[0].document.body.textContent"), "TypeError")]);
    }
    // `open` and `close` are about the receiver, too.
    check(&mut js, &[("document.open.call(frames[0].document); document.close.call(frames[0].document); [document.body !== null, frames[0].document.getElementById('i')].join()", "true,")]);
}

/// A text is given to the document of the range, not to that of a node which
/// is the text.
#[test]
fn a_node_as_the_text_leads_nowhere() {
    let mut js = framed(TrustedTypes::Required, TrustedTypes::Free).0;
    run(&mut js, TRY);
    js.eval("e = frames[0].document.createElement('i'); e.toString = () => 'top.ran = 1'; r = document.createRange(); r.selectNodeContents(d)", "t.js").unwrap();
    check(&mut js, &[("attempt(() => r.createContextualFragment(e)) + attempt(() => setTimeout(e))", "TypeErrorTypeError")]);
    js.run_until_idle(std::time::Duration::from_millis(50));
    check(&mut js, &[("ran", "0")]);
}

/// What `import` names comes to the embedder, which asks the policy: nothing
/// runs by itself, and a refusal is one.
#[test]
fn modules_made_of_text_wait_for_the_embedder() {
    let mut js = page(TrustedTypes::Required).0;
    js.eval("ran = 0; out = []; u = URL.createObjectURL(new Blob(['ran = 2'])); for (const x of ['data:text/javascript,ran=1', u]) import(x).then(() => out.push('ran'), (e) => out.push(e.name))", "t.js").unwrap();
    js.run_until_idle(std::time::Duration::from_millis(50));
    let asked = js.take_module_requests();
    assert_eq!(asked.len(), 2, "{asked:?}");
    check(&mut js, &[("ran + out.join()", "0")]);
    for module in asked {
        js.complete_module(&module, Err("refused by the policy".to_owned()));
    }
    js.run_until_idle(std::time::Duration::from_millis(50));
    check(&mut js, &[("ran + out.join()", "0TypeError,TypeError")]);
}

#[test]
fn workers_ask_for_the_names_of_policies() {
    let mut js = page(TrustedTypes::Required).0;
    let inner = "const t = (n) => { try { trustedTypes.createPolicy(n, {}); return 'ok' } catch (e) { return e.name } }; postMessage([t('good'), t('bad'), t('good')].join())";
    js.eval(&format!("said = ''; p = trustedTypes.createPolicy('p', {{ createScriptURL: (s) => s }}); w = new Worker(p.createScriptURL(URL.createObjectURL(new Blob([{inner:?}])))); w.onmessage = (e) => said = e.data"), "t.js").unwrap();
    let end = std::time::Instant::now() + std::time::Duration::from_secs(20);
    while run(&mut js, "said").is_empty() && std::time::Instant::now() < end {
        js.wait_for_messages(std::time::Duration::from_millis(50));
        js.run_until_idle(std::time::Duration::from_millis(100));
    }
    check(&mut js, &[("said", "ok,TypeError,TypeError")]);
}

/// Ids of nodes that go while a function is at work are used again after it:
/// tasks that make many nodes need no more room than one of them.
#[test]
fn ids_are_used_again() {
    let mut js = framed(TrustedTypes::Free, TrustedTypes::Free).0;
    run(&mut js, "d = document.body; go = () => { d.title = { toString() { for (let i = 0; i < 20000; i++) document.createElement('i'); return '' } } }; 0");
    let mut sizes = Vec::new();
    for _ in 0..12 {
        run(&mut js, "go(); 0");
        js.collect_garbage();
        sizes.push(js.with_document(|d| d.node_capacity()));
    }
    assert!(sizes[11] < sizes[1] * 2, "{sizes:?}");
}
