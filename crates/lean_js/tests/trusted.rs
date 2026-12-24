//! `require-trusted-types-for 'script'`: text becomes script only as a trusted
//! type, or by the default policy of the page.

mod common;

use std::cell::RefCell;
use std::rc::Rc;

use common::check;
use lean_js::{
    ContentCheck, FrameId, FrameInit, JsConfig, JsHost, JsRuntime, LogLevel, PolicyViolation, TrustedTypes, WorkerRequest,
};

struct Host(Rc<RefCell<Vec<String>>>, TrustedTypes);

impl JsHost for Host {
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
        "n = 0; s.setAttributeNS({ toString: () => (n++ ? '' : 'urn:x') }, 'src', 'x'); if (!s.hasAttributeNS(null, 'src')) throw 0",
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
