//! `require-trusted-types-for 'script'`: text becomes script only as a trusted
//! type, or by the default policy of the page.

mod common;

use std::cell::RefCell;
use std::rc::Rc;

use common::check;
use lean_js::{ContentCheck, JsConfig, JsHost, JsRuntime, LogLevel, PolicyViolation, TrustedTypes};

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
}

fn page(types: TrustedTypes) -> (JsRuntime, Rc<RefCell<Vec<String>>>) {
    let told = Rc::new(RefCell::new(Vec::new()));
    let doc = lean_dom::parse_html(b"<body><div id=d></div>", None);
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
