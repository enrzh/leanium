//! What the runtime does for the security of a page: content security policy,
//! request options, cookies, muted errors, navigation and the clock.
#[macro_use]
mod common;
use std::cell::RefCell;
use std::rc::Rc;
use std::time::Duration;

use common::{check, page, run};
use lean_dom::NodeId;
use lean_js::{
    ContentCheck, ContentKind, FetchCache, FetchCredentials, FetchMode, FetchOptions,
    FetchRedirect, FetchRequest, FetchResponse, FrameId, FrameInit, JsConfig, JsError, JsHost, JsRuntime, LogLevel,
    ModuleRequest, ModuleSource, ResourceKind, ResponseInfo, ResponseKind,
};

const LONG: Duration = Duration::from_secs(5);
const PAGE: &str = "https://example.com:8080/a/b?q=1#top";

/// A check as the host saw it: kind, text, nonce, integrity, parser-inserted.
type Seen = (ContentKind, String, String, String, bool);

#[derive(Default)]
struct World {
    policy: bool,
    /// Text that is refused wherever it occurs; `*` refuses everything.
    refuse: Vec<&'static str>,
    seen: Vec<Seen>,
    nonces: Vec<(NodeId, String)>,
    cookies: Option<Vec<String>>,
    muted: &'static str,
    requests: Vec<(FetchRequest, FetchOptions)>,
    info: Option<ResponseInfo>,
    log: Vec<String>,
    errors: Vec<JsError>,
    integrity: Vec<(String, String)>,
    now: f64,
}

#[derive(Clone, Default)]
struct Host(Rc<RefCell<World>>);

impl JsHost for Host {
    no_trusted_types!();
    fn log(&mut self, _: LogLevel, message: &str) {
        self.0.borrow_mut().log.push(message.to_owned());
    }
    fn uncaught(&mut self, error: &JsError) {
        self.0.borrow_mut().errors.push(error.clone());
    }
    fn now(&mut self) -> f64 {
        self.0.borrow().now
    }
    fn fetch_with(&mut self, request: FetchRequest, options: FetchOptions) -> Result<(), String> {
        self.0.borrow_mut().requests.push((request, options));
        Ok(())
    }
    fn response_info(&mut self, _: u32) -> Option<ResponseInfo> {
        self.0.borrow().info
    }
    fn has_content_policy(&mut self) -> bool {
        self.0.borrow().policy
    }
    fn allows(&mut self, c: &ContentCheck) -> bool {
        let w = &mut *self.0.borrow_mut();
        let seen = (
            c.kind,
            c.text.into(),
            c.nonce.into(),
            c.integrity.into(),
            c.parser_inserted,
        );
        w.seen.push(seen);
        !w.refuse.iter().any(|r| *r == "*" || c.text.contains(r))
    }
    fn element_nonce(&mut self, node: NodeId, nonce: &str) {
        self.0.borrow_mut().nonces.push((node, nonce.into()));
    }
    fn document_cookie(&mut self, _: &str) -> Option<String> {
        self.0.borrow().cookies.as_ref().map(|c| c.join("; "))
    }
    fn set_document_cookie(&mut self, _: &str, cookie: &str) {
        if let Some(c) = &mut self.0.borrow_mut().cookies {
            c.push(cookie.into());
        }
    }
    fn mutes_errors(&mut self, url: &str) -> bool {
        let muted = self.0.borrow().muted;
        !muted.is_empty() && url.starts_with(muted)
    }
    fn module_integrity(&mut self, url: &str, integrity: &str) {
        self.0
            .borrow_mut()
            .integrity
            .push((url.into(), integrity.into()));
    }
}

fn world(html: &str, world: World) -> (JsRuntime, Host) {
    let host = Host(Rc::new(RefCell::new(world)));
    let doc = lean_dom::parse_html(html.as_bytes(), None);
    let js = JsRuntime::new(JsConfig::default(), Box::new(host.clone()), doc, PAGE).unwrap();
    (js, host)
}

fn policed(html: &str, refuse: &[&'static str]) -> (JsRuntime, Host) {
    let refuse = refuse.to_vec();
    world(
        html,
        World {
            policy: true,
            refuse,
            ..World::default()
        },
    )
}

fn find(js: &JsRuntime, id: &str) -> NodeId {
    js.with_document(|d| {
        d.descendants(d.root())
            .find(|&n| d.attr(n, lean_dom::atoms::ID) == Some(id))
            .unwrap()
    })
}

// ----- Content security policy -----

#[test]
fn strings_are_compiled_only_with_permission() {
    let (mut js, host) = policed("", &["bad"]);
    check(
        &mut js,
        &[
            // The embedder's own code is not a string of the page.
            ("1 + 1", "2"),
            ("eval('1 + 2')", "3"),
            ("Function('return 4')()", "4"),
            ("try { eval('\"bad\"') } catch (e) { e.name }", "EvalError"),
            (
                "try { Function('return \"bad\"') } catch (e) { e.name }",
                "EvalError",
            ),
            (
                "try { (async () => {}).constructor('\"bad\"') } catch (e) { e.name }",
                "EvalError",
            ),
            (
                "try { (function* () {}).constructor('\"bad\"') } catch (e) { e.name }",
                "EvalError",
            ),
            (
                "try { setTimeout('\"bad\"') } catch (e) { e.name }",
                "EvalError",
            ),
            (
                "try { setInterval('\"bad\"') } catch (e) { e.name }",
                "EvalError",
            ),
            // Neither an eval of something else nor functions as timers ask.
            ("eval(5)", "5"),
            ("setTimeout(() => { window.timer = 'ran' }); 0", "0"),
        ],
    );
    js.run_until_idle(LONG);
    check(&mut js, &[("timer", "ran")]);
    let asked = host
        .0
        .borrow()
        .seen
        .iter()
        .filter(|s| s.0 == ContentKind::Eval)
        .count();
    assert_eq!(asked, 8);
    // Without a policy nobody is asked.
    let (mut js, host) = policed_off("");
    check(&mut js, &[("eval('1 + 2')", "3")]);
    assert!(host.0.borrow().seen.is_empty());
}

fn policed_off(html: &str) -> (JsRuntime, Host) {
    world(
        html,
        World {
            refuse: vec!["*"],
            ..World::default()
        },
    )
}

#[test]
fn a_new_document_has_its_own_policy() {
    let (mut js, host) = policed("", &["*"]);
    check(
        &mut js,
        &[("try { eval('1') } catch (e) { e.name }", "EvalError")],
    );
    host.0.borrow_mut().policy = false;
    js.replace_document(lean_dom::parse_html(b"", None), PAGE)
        .unwrap();
    check(&mut js, &[("eval('1')", "1")]);
    host.0.borrow_mut().policy = true;
    js.replace_document(lean_dom::parse_html(b"", None), PAGE)
        .unwrap();
    check(
        &mut js,
        &[("try { eval('1') } catch (e) { e.name }", "EvalError")],
    );
}

const EMPTY_WASM: &str = "new Uint8Array([0, 97, 115, 109, 1, 0, 0, 0])";

#[test]
fn webassembly_needs_permission() {
    let compile =
        format!("try {{ new WebAssembly.Module({EMPTY_WASM}); 'ok' }} catch (e) {{ e.name }}");
    // Without a JIT there may be no WebAssembly at all.
    let (mut js, _) = policed_off("");
    if run(&mut js, "typeof WebAssembly") == "undefined" {
        return;
    }
    check(&mut js, &[(&compile, "ok")]);
    let (mut js, host) = policed("", &["*"]);
    check(&mut js, &[(&compile, "CompileError")]);
    assert_eq!(host.0.borrow().seen[0].0, ContentKind::Wasm);
    let (mut js, _) = policed("", &[]);
    check(&mut js, &[(&compile, "ok")]);
}

#[test]
fn handler_attributes_ask() {
    let (mut js, host) = policed(
        "<form id=f name=form1><input id=i onclick='log.push(value, form1 === this.form)' value=v>
         <button id=b type=button onclick='log.push(\"bad\")'></button></form>",
        &["bad"],
    );
    check(
        &mut js,
        &[
            ("var log = []; var i = document.getElementById('i'), b = document.getElementById('b'); 0", "0"),
            // The element, its form and the document are in scope.
            ("document.form1 = document.getElementById('f'); i.click(); log.join()", "v,true"),
            ("i.onclick.name", "onclick"),
            ("b.click(); log.length", "2"),
            ("b.onclick === null", "true"),
            ("b.setAttribute('onclick', '\"bad2\"; log.push(1)'); b.click(); log.length", "2"),
            ("b.setAttribute('onclick', 'log.push(event.type)'); b.click(); log[2]", "click"),
            // A function is not a string.
            ("b.onclick = () => log.push('fn'); b.click(); log[3]", "fn"),
            // The source cannot close the function it is in.
            ("window.out = 0; b.setAttribute('onclick', '}; out = 1; {'); b.click(); out", "0"),
            ("b.setAttribute('onclick', '}, out = 1, function () {'); b.click(); out", "0"),
        ],
    );
    let seen = &host.0.borrow().seen;
    assert!(seen.iter().all(|s| s.0 == ContentKind::Handler));
    assert_eq!(seen[0].1, "log.push(value, form1 === this.form)");
    drop(js);
}

#[test]
fn inserted_scripts_ask() {
    let (mut js, host) = policed("<body><p id=p></p>", &["bad", "evil.example"]);
    check(
        &mut js,
        &[
            (
                "var ran = []; function add(text, nonce) { const s = document.createElement('script');
                   s.textContent = text; if (nonce) s.nonce = nonce; document.body.append(s); return s; }
                 add('ran.push(1)', 'n1'); add('ran.push(\"bad\")'); ran.join()",
                "1",
            ),
            // The nonce cannot be read back from the attribute.
            ("add('ran.push(2)', 'n2').getAttribute('nonce')", ""),
            ("add('ran.push(3)', 'n3').nonce", "n3"),
            ("document.querySelectorAll('script[nonce^=n]').length", "0"),
            ("ran.join()", "1,2,3"),
        ],
    );
    let first = host.0.borrow().seen[0].clone();
    assert_eq!(
        first,
        (
            ContentKind::Script,
            "ran.push(1)".into(),
            "n1".into(),
            String::new(),
            false
        )
    );
    // External ones are the embedder's to check, with the nonce it was told.
    js.eval(
        "var s = document.createElement('script'); s.src = 'https://evil.example/x.js'; s.nonce = 'n4';
         document.body.append(s)",
        "a",
    )
    .unwrap();
    let requests = js.take_resource_requests();
    assert_eq!(
        (requests.len(), requests[0].kind),
        (1, ResourceKind::Script)
    );
    assert_eq!(
        host.0.borrow().nonces.last(),
        Some(&(requests[0].node, "n4".into()))
    );
}

#[test]
fn written_scripts_count_as_the_parsers() {
    let (mut js, host) = policed("<body>", &["bad"]);
    js.eval(
        "var events = []; addEventListener('error', (e) => events.push(e.target.tagName), true);
         document.write('<script>window.w = 1</script><script src=\"/bad.js\" nonce=n></script><script src=/ok.js></script>')",
        "a",
    )
    .unwrap();
    let requests = js.take_resource_requests();
    assert_eq!(requests.len(), 1, "the refused one is not even asked for");
    assert!(requests[0].url.ends_with("/ok.js"));
    let seen = host.0.borrow().seen.clone();
    let urls: Vec<_> = seen
        .iter()
        .filter(|s| s.0 == ContentKind::ScriptUrl)
        .collect();
    assert_eq!((urls.len(), urls[0].2.as_str(), urls[0].4), (2, "n", true));
    assert!(seen.iter().any(|s| s.0 == ContentKind::Script && s.4));
    js.run_until_idle(LONG);
    check(&mut js, &[("events.join()", "SCRIPT"), ("w", "1")]);
}

#[test]
fn dangling_markup_does_not_steal_a_nonce() {
    let (mut js, host) = policed("<body>", &[]);
    js.eval(
        "document.write('<script x=\"<script\" nonce=n>1</script>')",
        "a",
    )
    .unwrap();
    assert_eq!(host.0.borrow().seen[0].2, "");
}

#[test]
fn nonces_of_the_document_are_hidden() {
    let (mut js, host) = policed(
        "<script id=s nonce=secret></script><link id=l nonce=secret2 rel=x><div id=d nonce=other></div>",
        &[],
    );
    check(
        &mut js,
        &[
            (
                "var s = document.getElementById('s'); s.getAttribute('nonce')",
                "",
            ),
            ("s.nonce", "secret"),
            ("s.outerHTML.includes('secret')", "false"),
            ("document.querySelector('[nonce*=ecre]')", "null"),
            // A copy works like the original.
            ("s.cloneNode().nonce", "secret"),
            // Writing the attribute changes the nonce, moving does not.
            ("document.body.append(s); s.nonce", "secret"),
            ("s.setAttribute('nonce', 'new'); s.nonce", "new"),
            ("s.removeAttribute('nonce'); s.nonce", ""),
            ("document.getElementById('d').nonce", "other"),
        ],
    );
    assert_eq!(host.0.borrow().nonces.len(), 3);
    let (mut js, _) = policed_off("<script id=s nonce=open></script>");
    check(
        &mut js,
        &[("document.getElementById('s').getAttribute('nonce')", "open")],
    );
}

#[test]
fn style_text_and_attributes_ask() {
    let (mut js, host) = policed("<body><div id=d style='color: red'></div>", &["bad"]);
    check(
        &mut js,
        &[
            (
                "var d = document.getElementById('d');
                 function style(text) { const s = document.createElement('style'); s.textContent = text;
                   document.head.append(s); return s; }
                 style('p { color: red }').textContent",
                "p { color: red }",
            ),
            ("style('bad { }').textContent", ""),
            // Also when the text comes later, in whatever way.
            ("var s = style(''); s.textContent = 'bad {}'; s.textContent", ""),
            ("s.append('p {}'); s.append('bad {}'); s.textContent", ""),
            ("s.innerHTML = 'bad {}'; s.textContent", ""),
            ("s.textContent = 'p {}'; s.firstChild.data = 'bad {}'; s.textContent", ""),
            ("d.setAttribute('style', 'width: 1px'); d.getAttribute('style')", "width: 1px"),
            ("d.setAttribute('style', '--x: bad'); d.hasAttribute('style')", "false"),
            ("d.setAttributeNS(null, 'style', '--x: bad'); d.hasAttribute('style')", "false"),
            ("d.innerHTML = '<p id=x style=\"--x: bad\"></p><p id=y style=\"--x: 1\"></p>';
              [...d.children].map((c) => c.getAttribute('style')).join('|')", "|--x: 1"),
            ("d.innerHTML = '<template><p style=\"--x: bad\"></p></template>';
              d.firstChild.content.firstChild.hasAttribute('style')", "false"),
            ("d.insertAdjacentHTML('beforeend', '<b style=\"--x: bad\">'); d.lastChild.hasAttribute('style')", "false"),
            // The object model is not restricted.
            ("d.style.setProperty('--x', 'bad'); d.getAttribute('style').includes('bad')", "true"),
            ("d.style.cssText = '--y: bad'; d.getAttribute('style').includes('bad')", "true"),
            ("var o = style('p {}'); o.sheet.insertRule('.bad { width: 0 }', 0); o.textContent.includes('bad')", "true"),
        ],
    );
    let seen = &host.0.borrow().seen;
    assert!(seen
        .iter()
        .any(|s| s.0 == ContentKind::Style && s.1 == "bad { }"));
    assert!(seen
        .iter()
        .any(|s| s.0 == ContentKind::StyleAttribute && s.1 == "--x: bad"));
}

#[test]
fn an_inserted_base_asks() {
    let (mut js, _) = policed("<head></head>", &["evil.example"]);
    check(
        &mut js,
        &[
            (
                "var b = document.createElement('base'); b.href = 'https://evil.example/'; document.head.append(b);
                 var a = document.createElement('a'); a.href = 'x'; a.href",
                "https://example.com:8080/a/x",
            ),
            ("b.href = 'https://evil.example/2/'; a.href", "https://example.com:8080/a/x"),
            ("b.href = '/fine/'; a.href", "https://example.com:8080/fine/x"),
            ("b.setAttribute('href', '/other/'); a.href", "https://example.com:8080/other/x"),
        ],
    );
}

#[test]
fn modules_inherit_the_nonce_and_ask() {
    let (mut js, host) = policed("<script id=s type=module nonce=mod></script>", &["bad"]);
    js.set_import_map(r#"{ "integrity": { "/dep.js": "sha256-abc" } }"#)
        .unwrap();
    let node = find(&js, "s");
    let script = js.add_module_script(node, "https://example.com:8080/m.js", None);
    assert_eq!(js.take_module_requests(), [ModuleRequest::script("https://example.com:8080/m.js")]);
    // The embedder decided about the script itself before.
    assert!(host.0.borrow().seen.is_empty());
    js.complete_module(
        &ModuleRequest::script("https://example.com:8080/m.js"),
        Ok(ModuleSource::script("https://example.com:8080/m.js", "import '/dep.js'; import('/bad.js').catch((e) => { window.why = String(e) });")),
    );
    assert_eq!(js.take_module_requests(), [ModuleRequest::script("https://example.com:8080/dep.js")]);
    let seen = host.0.borrow().seen.last().cloned().unwrap();
    assert_eq!(
        (seen.0, seen.2.as_str(), seen.3.as_str(), seen.4),
        (ContentKind::ModuleUrl, "mod", "sha256-abc", true)
    );
    assert_eq!(host.0.borrow().integrity[0].1, "sha256-abc");
    js.complete_module(
        &ModuleRequest::script("https://example.com:8080/dep.js"),
        Ok(ModuleSource::script("https://example.com:8080/dep.js", "")),
    );
    assert!(js.is_module_ready(&script));
    js.run_module(&script).unwrap();
    js.run_until_idle(LONG);
    assert!(js.take_module_requests().is_empty());
    // `import()` passes on what the importing module had.
    let seen = host.0.borrow().seen.last().cloned().unwrap();
    assert_eq!(
        (seen.1.as_str(), seen.2.as_str()),
        ("https://example.com:8080/bad.js", "mod")
    );
    let why = run(&mut js, "why");
    assert!(why.contains("content security policy"), "{why}");
    // From a string timer or a handler there is no nonce to inherit.
    js.eval("setTimeout(\"import('/other.js')\")", "a").unwrap();
    js.run_until_idle(LONG);
    let seen = host.0.borrow().seen.last().cloned().unwrap();
    assert_eq!((seen.0, seen.2.as_str()), (ContentKind::ModuleUrl, ""));
    // One that is there already does not wait for the network.
    js.eval(
        "window.again = 0; import('/dep.js').then(() => { again = 1 })",
        "a",
    )
    .unwrap();
    js.run_until_idle(LONG);
    check(&mut js, &[("again", "1")]);
}

// ----- Navigation and other windows -----

/// Only control characters and the space of ASCII are cut off an address. Other
/// white space is a part of it, so what follows is not a scheme.
#[test]
fn white_space_before_an_address() {
    let (mut js, _) = policed("", &[]);
    js.eval(
        r"ran = '';
        const b = document.createElement('base'); document.head.append(b);
        const based = (href) => { b.setAttribute('href', href); return new URL(document.baseURI).host };
        bases = [' ', '\n\t', '\u0001', '\u00a0', '\u2003', '\ufeff', '\u0085', '\u000b\u3000'].map((c) => based(c + 'https://b.example/')).join();
        based('');
        for (const c of ['\u00a0', '\u2003', '\ufeff', '\u3000']) { location.href = '#' ; location.href = `${c}javascript:ran += 'bad'`; }
        location.href = ` \u0001\njavascript:ran += 'ok'`;",
        "a",
    )
    .unwrap();
    js.run_until_idle(LONG);
    check(&mut js, &[("bases", "b.example,b.example,b.example,example.com:8080,example.com:8080,example.com:8080,example.com:8080,example.com:8080"), ("ran", "ok")]);
}

#[test]
fn javascript_urls_run_as_checked_tasks() {
    let (mut js, host) = policed("", &["bad"]);
    js.eval(
        "location.href = 'javascript:window.a%20=%20\"r%61n\"'; window.early = typeof a;
         location.href = 'javascript:window.b = \"bad\"'",
        "a",
    )
    .unwrap();
    assert!(js.run_javascript_url(FrameId::MAIN, "javascript:window.c = 1"));
    assert!(!js.run_javascript_url(FrameId::MAIN, "javascript:'bad'"));
    assert!(!js.run_javascript_url(FrameId::MAIN, "https://example.com/"));
    js.run_until_idle(LONG);
    check(
        &mut js,
        &[
            ("early + a + typeof b + c", "undefinedranundefined1"),
            ("location.pathname", "/a/b"),
        ],
    );
    assert_eq!(host.0.borrow().seen[0].0, ContentKind::JavascriptUrl);
}

/// The one that navigates could not run it itself either, and the one that is
/// navigated does not want it.
#[test]
fn two_documents_decide_about_javascript_urls() {
    const WAYS: &[&str] = &[
        "frames[0].location.href = U", "frames[0].location = U", "frames[0].location.replace(U)", "frames[0].location.assign(U)",
        "open(U, 'inner')", "frames[0].location.assign.call(frames[0].location, U)",
        "location.assign.call(frames[0].location, U)", "frames[0].open(U, '_self')",
    ];
    for (outer, inner) in [(false, false), (true, false), (false, true)] {
        for way in WAYS {
            let policy = |on: bool| World { policy: on, refuse: vec!["U="], ..World::default() };
            let (mut js, _) = world("<iframe name=inner></iframe>", policy(outer));
            let element = js.with_document(|d| d.descendants(d.root()).find(|&n| d.tag_name(n) == Some("iframe"))).unwrap();
            let host = Host(Rc::new(RefCell::new(policy(inner))));
            let mut init = FrameInit::new(Box::new(host), lean_dom::parse_html(b"<p>", None), PAGE);
            init.name = Some("inner".to_owned());
            let id = js.create_frame(FrameId::MAIN, element, init).unwrap();
            run(&mut js, &format!("ran = 0; U = 'javascript:/*U=*/void(parent.ran = 1)'; try {{ {way} }} catch {{}}"));
            js.run_until_idle(LONG);
            let may = !outer && !inner;
            assert_eq!(run(&mut js, "ran"), if may { "1" } else { "0" }, "{way}: {outer} {inner}");
            // What the embedder follows, such as a link.
            let done = js.in_frame(id, |js| js.run_javascript_url(FrameId::MAIN, "javascript:/*U=*/parent.ran = 2"));
            assert_eq!(done, Some(may));
        }
    }
}

#[test]
fn navigation_and_windows_leak_nothing() {
    let (mut js, host) = policed_off("<iframe id=f src='https://other.example/'></iframe>");
    check(
        &mut js,
        &[
            ("location.href = 'file:///etc/passwd'; location.href", PAGE),
            ("location.assign('https://other.example/'); location.origin", "https://example.com:8080"),
            ("String(window.open('javascript:1'))", "null"),
            ("String(document.getElementById('f').contentWindow)", "null"),
            ("window.name", ""),
            ("window.opener", "null"),
            ("window.parent === window && window.top === window", "true"),
            ("try { history.pushState(0, '', 'https://example.com/') } catch (e) { e.name }", "SecurityError"),
            ("try { history.pushState(0, '', 'http://example.com:8080/') } catch (e) { e.name }", "SecurityError"),
            ("try { history.pushState(0, '', 'https://u:p@example.com:8080/') } catch (e) { e.name }", "SecurityError"),
            ("history.pushState(0, '', '/new'); location.pathname", "/new"),
        ],
    );
    assert!(host
        .0
        .borrow()
        .log
        .iter()
        .any(|l| l.contains("local resource")));
    // A file cannot pretend to be another one, nor anything opaque.
    for (from, to) in [
        ("file:///a/b.html", "/a/c.html"),
        ("data:text/html,x", "data:text/html,y"),
    ] {
        let doc = lean_dom::parse_html(b"", None);
        js.replace_document(doc, from).unwrap();
        let change =
            format!("try {{ history.pushState(0, '', '{to}'); 'changed' }} catch (e) {{ e.name }}");
        check(
            &mut js,
            &[
                (&change, "SecurityError"),
                ("history.pushState(0, '', '#x'); location.hash", "#x"),
            ],
        );
    }
}

#[test]
fn messages_reach_only_their_target() {
    let (mut js, _) = page("");
    js.eval(
        "var got = []; onmessage = (e) => got.push(e.data + e.origin);
         postMessage('a', '*'); postMessage('b', '/'); postMessage('c', 'https://example.com:8080/x');
         postMessage('d', 'https://example.com'); postMessage('e', { targetOrigin: 'https://other.example' });
         postMessage('f');",
        "a",
    )
    .unwrap();
    js.run_until_idle(LONG);
    let o = "https://example.com:8080";
    check(
        &mut js,
        &[
            ("got.join()", &format!("a{o},b{o},c{o},f{o}")),
            (
                "try { postMessage(1, 'nonsense') } catch (e) { e.name }",
                "SyntaxError",
            ),
        ],
    );
}

// ----- Errors -----

#[test]
fn errors_reach_the_window_and_foreign_ones_are_muted() {
    let muted = "https://cdn.example/";
    let (mut js, host) = world(
        "<script id=s></script>",
        World {
            muted,
            ..World::default()
        },
    );
    let node = find(&js, "s");
    js.eval(
        "var got = [];
         onerror = (message, url, line, column, error) => { got.push([message, url, line, column, String(error)].join('|')) };
         addEventListener('unhandledrejection', (e) => { got.push('rejected ' + e.reason) });",
        "a",
    )
    .unwrap();
    let source = "\nfunction later() { throw new Error('later secret') }\nPromise.reject('secret');
        setTimeout(later); throw new Error('secret')";
    assert!(js
        .run_script(node, source, "https://cdn.example/lib.js")
        .is_err());
    js.run_until_idle(LONG);
    check(
        &mut js,
        &[(
            "got.join(' ')",
            "Script error.||0|0|null Script error.||0|0|null",
        )],
    );
    // The embedder, who shows it to the developer, is told everything.
    let errors = host
        .0
        .borrow()
        .errors
        .iter()
        .map(|e| e.message.clone())
        .collect::<Vec<_>>();
    assert_eq!(
        errors,
        [
            "Uncaught (in promise) secret",
            "Uncaught Error: later secret"
        ]
    );
    // The page's own errors are not a secret.
    js.eval("got = []", "a").unwrap();
    assert!(js
        .run_script(
            node,
            "\n throw new Error('mine')",
            "https://example.com:8080/own.js"
        )
        .is_err());
    check(
        &mut js,
        &[(
            "got[0]",
            "Uncaught Error: mine|https://example.com:8080/own.js|2|2|Error: mine",
        )],
    );
    // Dealt with, so not reported.
    host.0.borrow_mut().errors.clear();
    js.eval(
        "onerror = () => true; addEventListener('unhandledrejection', (e) => e.preventDefault());
         setTimeout(() => { throw 1 }); Promise.reject(2)",
        "a",
    )
    .unwrap();
    js.run_until_idle(LONG);
    assert!(host.0.borrow().errors.is_empty());
    // A listener that fails does not call itself.
    js.eval(
        "onerror = () => { got.push('x'); throw 1 }; got = []; setTimeout(() => { throw 1 })",
        "a",
    )
    .unwrap();
    js.run_until_idle(LONG);
    check(&mut js, &[("got.join()", "x")]);
    // Nor does a rejection that causes another one forever.
    js.eval(
        "addEventListener('unhandledrejection', () => { Promise.reject(3) }); Promise.reject(3)",
        "a",
    )
    .unwrap();
    js.run_until_idle(LONG);
    check(&mut js, &[("'alive'", "alive")]);
}

// ----- Requests -----

fn answer(js: &mut JsRuntime, host: &Host, info: Option<ResponseInfo>, url: &str) {
    host.0.borrow_mut().info = info;
    let id = host.0.borrow().requests.last().unwrap().0.id;
    let response = FetchResponse {
        status: 200,
        url: url.into(),
        headers: vec![("X-Secret".into(), "1".into())],
        body: b"secret".to_vec(),
    };
    js.complete_fetch(id, Ok(response));
    js.run_until_idle(LONG);
}

#[test]
fn request_options_reach_the_host() {
    let (mut js, host) = policed_off("");
    js.eval(
        "fetch('/x', { method: 'post', mode: 'same-origin', credentials: 'include', redirect: 'manual',
           cache: 'only-if-cached', integrity: 'sha256-x', referrer: '/ref', referrerPolicy: 'origin', keepalive: true,
           headers: { 'X-A': 'b', Cookie: 'no', 'Sec-Fetch-Site': 'no', Host: 'no' }, body: new Uint8Array([255, 0]) })",
        "a",
    )
    .unwrap();
    js.run_until_idle(LONG);
    let (request, options) = host.0.borrow_mut().requests.pop().unwrap();
    assert_eq!(
        (request.method.as_str(), request.headers),
        ("POST", vec![("x-a".into(), "b".into())])
    );
    assert_eq!(
        options,
        FetchOptions {
            mode: FetchMode::SameOrigin,
            credentials: FetchCredentials::Include,
            redirect: FetchRedirect::Manual,
            cache: FetchCache::OnlyIfCached,
            integrity: "sha256-x".into(),
            referrer: Some("https://example.com:8080/ref".into()),
            referrer_policy: "origin".into(),
            keepalive: true,
            fetch_event: 0,
            body: Some(vec![255, 0]),
        }
    );
    js.eval("fetch('/x'); var x = new XMLHttpRequest(); x.open('GET', '/y'); x.withCredentials = true; x.send()", "a")
        .unwrap();
    js.run_until_idle(LONG);
    let requests = std::mem::take(&mut host.0.borrow_mut().requests);
    assert_eq!(requests[0].1, FetchOptions::default());
    assert_eq!(requests[1].1.credentials, FetchCredentials::Include);
    // Refused before anything is sent.
    for (init, name) in [
        ("{ mode: 'navigate' }", "TypeError"),
        ("{ mode: 'nonsense' }", "TypeError"),
        ("{ credentials: 'all' }", "TypeError"),
        ("{ cache: 'only-if-cached' }", "TypeError"),
        ("{ method: 'TRACE' }", "TypeError"),
        ("{ method: 'A B' }", "TypeError"),
        ("{ method: 'PUT', mode: 'no-cors' }", "TypeError"),
        ("{ body: 'x' }", "TypeError"),
        ("{ headers: { 'a b': 'c' } }", "TypeError"),
        ("{ headers: { a: 'b\\r\\nc: d' } }", "TypeError"),
    ] {
        js.eval(
            &format!("var e = ''; fetch('/x', {init}).catch((x) => {{ e = x.name }})"),
            "a",
        )
        .unwrap();
        js.run_until_idle(LONG);
        check(&mut js, &[("e", name)]);
    }
    js.eval(
        "e = ''; fetch('https://u:p@example.com/').catch((x) => { e = x.name })",
        "a",
    )
    .unwrap();
    js.run_until_idle(LONG);
    check(&mut js, &[("e", "TypeError")]);
    assert!(host.0.borrow().requests.is_empty());
    // A request without CORS can only have simple headers.
    js.eval(
        "fetch('https://o.example/', { mode: 'no-cors', headers: { 'X-A': 'b', Accept: 'c' } })",
        "a",
    )
    .unwrap();
    js.run_until_idle(LONG);
    assert_eq!(
        host.0.borrow().requests[0].0.headers,
        [("accept".into(), "c".into())]
    );
}

#[test]
fn responses_say_what_they_are_and_hide_the_rest() {
    let (mut js, host) = policed_off("");
    let show =
        "async function show(r) { window.shown = [r.type, r.status, r.ok, r.url, r.redirected,
        [...r.headers].join(), r.body === null, await r.text(), r.bodyUsed].join('|') }";
    js.eval(show, "a").unwrap();
    let cases = [
        (
            Some((ResponseKind::Basic, false)),
            "basic|200|true|https://o.example/f|false|x-secret,1|false|secret|true",
        ),
        (
            Some((ResponseKind::Cors, true)),
            "cors|200|true|https://o.example/f|true|x-secret,1|false|secret|true",
        ),
        (
            Some((ResponseKind::Opaque, true)),
            "opaque|0|false||false||true||false",
        ),
        (
            Some((ResponseKind::OpaqueRedirect, false)),
            "opaqueredirect|0|false|https://o.example/|false||true||false",
        ),
        // The host does not say: the URLs do.
        (
            None,
            "cors|200|true|https://o.example/f|true|x-secret,1|false|secret|true",
        ),
    ];
    for (info, want) in cases {
        js.eval("fetch('https://o.example/').then(show)", "a")
            .unwrap();
        js.run_until_idle(LONG);
        let info = info.map(|(kind, redirected)| ResponseInfo { kind, redirected });
        answer(&mut js, &host, info, "https://o.example/f#frag");
        check(&mut js, &[("shown", want)]);
    }
    js.eval(
        "var out = []; (async () => {
           const r = await fetch('/x'), c = r.clone();
           out.push(await r.text(), await c.text(), c.type);
           await r.text().catch((e) => out.push(e.name));
           try { r.clone() } catch (e) { out.push(e.name) }
           try { r.headers.set('a', 'b') } catch (e) { out.push(e.name) }
           const e = Response.error(); out.push(e.type, e.status);
           const q = new Request('/y', { method: 'POST', body: 'b' }); new Request(q); out.push(q.bodyUsed);
         })()",
        "a",
    )
    .unwrap();
    js.run_until_idle(LONG);
    answer(&mut js, &host, None, "https://example.com:8080/x");
    check(
        &mut js,
        &[(
            "out.join()",
            "secret,secret,basic,TypeError,TypeError,TypeError,error,0,true",
        )],
    );
    // An answer nobody asked for, and a second one.
    js.complete_fetch(9999, Ok(FetchResponse::default()));
    js.complete_fetch(1, Err("again".into()));
}

// ----- Cookies, clock, identity -----

#[test]
fn cookies_come_from_the_host() {
    let cookies = Some(vec!["a=1".to_owned()]);
    let (mut js, host) = world(
        "",
        World {
            cookies,
            ..World::default()
        },
    );
    check(
        &mut js,
        &[(
            "document.cookie = 'b=2; Path=/'; document.cookie",
            "a=1; b=2; Path=/",
        )],
    );
    assert_eq!(host.0.borrow().cookies.as_ref().unwrap()[1], "b=2; Path=/");
}

#[test]
fn the_surface_for_timing_and_identity_is_small() {
    let (mut js, host) = policed_off("");
    host.0.borrow_mut().now = 1.23456;
    check(
        &mut js,
        &[
            ("performance.now()", "1.2"),
            ("typeof SharedArrayBuffer", "undefined"),
            ("'SharedArrayBuffer' in window", "false"),
            ("window.crossOriginIsolated", "false"),
            (
                "typeof WebAssembly === 'undefined' ? 'ok' :
                   (() => { const b = new WebAssembly.Memory({ initial: 1, maximum: 1, shared: true }).buffer;
                     return b.constructor === Object || b.constructor === undefined ? 'ok' : b.constructor.name })()",
                "ok",
            ),
            ("Array.isArray(performance.getEntries()) && performance.getEntries().length", "0"),
        ],
    );
    js.replace_document(lean_dom::parse_html(b"", None), PAGE)
        .unwrap();
    check(&mut js, &[("typeof SharedArrayBuffer", "undefined")]);
    for name in [
        "userAgent",
        "platform",
        "language",
        "hardwareConcurrency",
        "deviceMemory",
        "plugins",
        "webdriver",
    ] {
        println!(
            "{name}: {}",
            run(&mut js, &format!("JSON.stringify(navigator.{name})"))
        );
    }
}

#[test]
fn rejections_that_are_only_passed_on() {
    // No script runs when these are reported, so there is no stack to look at.
    let (mut js, _) = world("", World::default());
    js.eval(
        "var n = 0; onunhandledrejection = (e) => { n += e.reason; e.preventDefault() };
         for (let i = 0; i < 20000; i++) {
           let reject; new Promise((_, r) => { reject = r }).then((x) => [x]); setTimeout(() => reject(1), 0);
           Promise.reject(1).finally(() => {}).then(() => 0);
         }",
        "a",
    )
    .unwrap();
    js.run_until_idle(Duration::from_secs(20));
    check(&mut js, &[("n", "40000")]);
}

/// The policy of a document holds for what is written after it has loaded, and
/// so replaces it.
#[test]
fn a_document_that_is_opened_keeps_its_policy() {
    let (mut js, host) = policed("<body>", &["bad"]);
    js.fire_dom_content_loaded();
    js.fire_load();
    js.eval(
        "var ran = [];
         document.write('<script nonce=n>ran.push(1)</script><script>ran.push(\"bad\")</script><script src=/bad.js></script><p id=p onclick=\"ran.push(\\'bad\\')\" style=\"color: bad\">x</p><b id=b style=\"color: red\">');
         document.write('<body style=\"color: bad\"><html style=\"color: bad\">'); document.close(); p.click()",
        "a.js",
    )
    .unwrap();
    js.run_until_idle(LONG);
    check(&mut js, &[("ran.join()", "1"), ("document.querySelectorAll('[style]').length + b.style.color", "1red"), ("p.textContent", "x")]);
    assert!(js.take_resource_requests().iter().all(|r| !r.url.contains("bad")));
    let host = host.0.borrow();
    assert!(host.seen.iter().any(|s| s.0 == ContentKind::Script && s.2 == "n" && s.4));
}

/// A page may replace every method of the language, which must not get it past
/// what is refused.
#[test]
fn replaced_methods_do_not_change_what_is_refused() {
    let (mut js, host) = world("", World::default());
    run(
        &mut js,
        "const { test } = RegExp.prototype;
         RegExp.prototype.test = function (s) { return this.source.startsWith('^[') };
         fetch('/x', { method: 'TRACE' }).catch(() => {});
         RegExp.prototype.test = test;
         const values = Array.prototype[Symbol.iterator];
         Array.prototype[Symbol.iterator] = function* () { for (let i = 0; i < this.length; i++) yield i === 10 ? origin : this[i] };
         try { new Worker('https://other.example/w.js') } catch (e) { console.log(e.name) }
         Array.prototype[Symbol.iterator] = values;
         String.prototype.startsWith = String.prototype.includes = () => false;
         String.prototype.split = () => [];
         location.href = 'file:///etc/passwd'; location.assign('file:///etc/passwd'); open('file:///etc/passwd')",
    );
    js.run_until_idle(LONG);
    let world = host.0.borrow();
    assert!(world.requests.is_empty());
    assert!(world.log.iter().any(|l| l.contains("SecurityError")), "{:?}", world.log);
    let files = world.log.iter().filter(|l| l.contains("Not allowed to load local resource")).count();
    assert_eq!(files, 3, "{:?}", world.log);
}

struct Painter;

impl JsHost for Painter {
    no_trusted_types!();
    fn log(&mut self, _: LogLevel, _: &str) {}
    fn uncaught(&mut self, _: &JsError) {}
    fn draws_canvas(&mut self) -> bool {
        true
    }
    fn canvas_open(&mut self, _: lean_js::CanvasId, _: Option<NodeId>, _: u32, _: u32) -> bool {
        true
    }
}

/// Every function that a page can replace notes what it sees, while much of the
/// API is used. None of it may open the way to what is inside.
#[test]
fn replaced_functions_see_nothing_from_inside() {
    const WATCH: &str = r##"
      const { apply, construct, ownKeys, getPrototypeOf, setPrototypeOf, defineProperty, getOwnPropertyDescriptor } = { ...Object, ...Reflect, apply: Reflect.apply, construct: Reflect.construct, ownKeys: Reflect.ownKeys,
        getPrototypeOf: Object.getPrototypeOf, setPrototypeOf: Object.setPrototypeOf, defineProperty: Object.defineProperty, getOwnPropertyDescriptor: Object.getOwnPropertyDescriptor };
      var seen = [], from = [], on = false, busy = false, undo = [];
      const note = (v, where) => { if ((typeof v === 'object' && v !== null || typeof v === 'function' || typeof v === 'symbol') && seen.length < 400000) { const n = seen.length; seen[n] = v; from[n] = where; } };
      const watch = (holder, name) => {
        for (const key of ownKeys(holder)) {
          const d = getOwnPropertyDescriptor(holder, key);
          if (!d || typeof d.value !== 'function' || !d.configurable && !d.writable || key === 'constructor') continue;
          const old = d.value, where = `${name}.${String(key)}`;
          const made = function (...args) {
            if (on && !busy) {
              busy = true;
              note(this, where);
              for (let i = 0; i < args.length; i++) note(args[i], where);
              busy = false;
            }
            const out = new.target ? construct(old, args, new.target === made ? old : new.target) : apply(old, this, args);
            if (on && !busy) { busy = true; note(out, where); busy = false; }
            return out;
          };
          try { made.prototype = old.prototype; for (const k of ownKeys(old)) if (!(k in made) || k === 'length') try { defineProperty(made, k, getOwnPropertyDescriptor(old, k)); } catch {} } catch {}
          try { holder[key] = made; undo[undo.length] = [holder, key, d]; } catch {}
          if (holder[key] !== made) try { defineProperty(holder, key, { ...d, value: made }); undo[undo.length] = [holder, key, d]; } catch {}
        }
      };
      // The parents of classes, which `super()` looks up each time.
      const parents = () => {
        for (const name of ownKeys(globalThis)) {
          if (typeof name !== 'string' || !/^[A-Z]/.test(name)) continue;
          const C = globalThis[name];
          if (typeof C !== 'function') continue;
          for (let c = C; ;) {
            const parent = getPrototypeOf(c);
            if (typeof parent !== 'function' || parent === getPrototypeOf(Function) || parent.hooked) break;
            const hook = function (...args) {
              for (let i = 0; i < args.length; i++) note(args[i], `parent of ${name}`);
              return construct(parent, args, new.target);
            };
            hook.hooked = true;
            hook.prototype = parent.prototype;
            try { setPrototypeOf(c, hook); } catch { break; }
            c = parent;
          }
        }
      };
      const inside = (v) => {
        try { new TrustedHTML(v, 'x'); return 'the key'; } catch {}
        try { new Blob(v, { bytes: 5, type: '' }).size.x; if (new Blob(v, { bytes: { length: 77777 }, type: '' }).size === 77777) return 'the key'; } catch {}
        for (const k of ['requireTypes', 'blobBytes', 'tellHost', 'historyPush', 'setUrl', 'cssNames', 'part', 'readFile', 'evaluate2']) try { if (typeof v[k] === 'function' && ownKeys(v).includes(k)) return `an object with ${k}`; } catch {}
        if (typeof v !== 'object') return;
        let keys = [];
        try { keys = ownKeys(v); } catch {}
        const both = (a, b) => keys.includes(a) && keys.includes(b);
        if (both('callback', 'removed')) return 'a listener';
        if (both('internals', 'registry')) return 'the inside of a document';
        if (both('uninitialized', 'setFields')) return 'the internals';
      };
      var found = () => {
        const out = new Set();
        const all = new Map();
        for (let i = 0; i < seen.length; i++) if (!all.has(seen[i])) all.set(seen[i], from[i]);
        for (const [v, where] of [...all]) if (typeof v === 'object' && v !== null) {
          for (const k of ownKeys(v).slice(0, 50)) { try { const d = getOwnPropertyDescriptor(v, k); const x = d && d.value; if (x !== null && (typeof x === 'object' || typeof x === 'function') && !all.has(x)) all.set(x, `${where} (${String(k)})`); } catch {} }
        }
        for (const [v, where] of all) { const what = inside(v); if (what) out.add(`${what}: ${where}`); }
        return [...out].join('\n');
      };
      0"##;
    const START: &str = r#"
      TrustedHTML; Blob; CSSStyleSheet; parents();
      for (const name of ['Array', 'String', 'Number', 'Map', 'Set', 'WeakMap', 'WeakSet', 'Promise', 'RegExp', 'Date', 'Symbol', 'ArrayBuffer', 'Uint8Array', 'DataView', 'Error', 'Function', 'Iterator', 'EventTarget', 'Event', 'Node', 'Element', 'HTMLElement', 'Document', 'AbortSignal', 'DOMTokenList', 'NodeList']) { const C = globalThis[name]; watch(C, name); if (C.prototype) watch(C.prototype, `${name}.prototype`); }
      for (const name of ['Object', 'Reflect', 'JSON', 'Math', 'CSS', 'performance', 'console', 'customElements', 'document', 'window']) watch(globalThis[name], name);
      watch(getPrototypeOf(getPrototypeOf([][Symbol.iterator]())), 'Iterator.prototype'); watch(getPrototypeOf([][Symbol.iterator]()), 'ArrayIterator'); watch(getPrototypeOf(new Map().values()), 'MapIterator'); watch(getPrototypeOf(new Set().values()), 'SetIterator');
      watch(getPrototypeOf(Uint8Array), 'TypedArray'); watch(getPrototypeOf(Uint8Array.prototype), 'TypedArray.prototype'); watch(Object.prototype, 'Object.prototype');
      watch(getPrototypeOf(''[Symbol.iterator]()), 'StringIterator'); watch(getPrototypeOf('a'.matchAll(/a/g)), 'MatchAll');
      watch(getPrototypeOf(function* () {}).prototype, 'Generator'); watch(getPrototypeOf(async function* () {}).prototype, 'AsyncGenerator'); watch(getPrototypeOf(getPrototypeOf(async function* () {}).prototype), 'AsyncIterator');
      // Methods that make an array ask the old one for a constructor, and a promise asks what it gets for `then`.
      const species = function (n) { const made = new Array(n); if (on && !busy) note(made, 'species'); return made; };
      const kept = getOwnPropertyDescriptor(Array.prototype, 'constructor');
      defineProperty(Array.prototype, 'constructor', { ...kept, value: { [Symbol.species]: species } });
      undo[undo.length] = [Array.prototype, 'constructor', kept];
      // `then` and `await` ask a promise for the same.
      const NativePromise = Promise;
      const speciesOfPromise = function (run) { const made = new NativePromise(run); if (on && !busy) { note(run, 'species of a promise'); note(made, 'species of a promise'); } return made; };
      undo[undo.length] = [Promise.prototype, 'constructor', getOwnPropertyDescriptor(Promise.prototype, 'constructor')];
      defineProperty(Promise.prototype, 'constructor', { get() { if (on && !busy) note(this, 'constructor of a promise'); return { [Symbol.species]: speciesOfPromise }; }, configurable: true });
      defineProperty(Object.prototype, 'then', {
        get() { if (on && !busy) note(this, 'then'); },
        set(value) { defineProperty(this, 'then', { value, writable: true, enumerable: true, configurable: true }); },
        configurable: true,
      });
      on = true; 0"#;
    // Each on its own, as one may fail with what is replaced.
    const USES: &[&str] = &[
        "d.classList.add('x'); d.classList.toggle('y'); [...d.classList]; d.className = 'a b'; d.classList.replace('a', 'c')",
        "d.style.color = 'red'; d.style.setProperty('margin', '1px'); d.style.cssText; getComputedStyle(d).color; d.dataset.x = 1; ({ ...d.dataset })",
        "const s = document.createElement('style'); s.textContent = '@media print { a { color: red } } b { margin: 0; & i { top: 0 } } @layer a; @keyframes k { from { top: 0 } }'; document.head.append(s); for (const r of s.sheet.cssRules) r.cssText; s.sheet.insertRule('u { top: 1px }'); s.sheet.media.mediaText",
        "const c = new CSSStyleSheet(); c.replaceSync('a { b: c }'); document.adoptedStyleSheets = [c]; document.adoptedStyleSheets.push(new CSSStyleSheet()); document.styleSheets[0]",
        "const r = new ReadableStream({ start(c) { c.enqueue(1); c.close() } }); const [a, b] = r.tee(); a.getReader().read(); b.cancel()",
        "const r = new ReadableStream({ type: 'bytes', pull(c) { c.byobRequest?.respond(1) } }); r.getReader({ mode: 'byob' }).read(new Uint8Array(4))",
        "const t = new TransformStream(); const w = t.writable.getWriter(); w.write(1); t.readable.getReader().read(); new WritableStream({ write() {} }).getWriter().write(2); ReadableStream.from([1, 2]).pipeTo(new WritableStream())",
        "const f = new File(['ab', new Uint8Array(3)], 'n', { type: 'a/b' }); f.slice(1).text(); f.stream().getReader().read(); new FileReader().readAsText(f); const l = URL.createObjectURL(f); fetch(l); URL.revokeObjectURL(l)",
        "const p = trustedTypes.createPolicy('p' + Math.random(), { createHTML: (s) => s, createScript: (s) => s }); d.innerHTML = p.createHTML('<b>x</b>'); trustedTypes.isHTML(p.createHTML('x')); eval(p.createScript('1'))",
        "const a = d.animate([{ opacity: 0 }, { opacity: 1 }], 100); a.pause(); a.effect.getKeyframes(); a.effect.getTiming(); new Animation(new KeyframeEffect(d, null, 5)); document.getAnimations(); document.timeline.currentTime",
        "const r = document.createRange(); r.selectNode(d); r.cloneRange().toString(); getSelection().addRange(r); getSelection().toString(); new StaticRange({ startContainer: d, startOffset: 0, endContainer: d, endOffset: 0 }); document.createTreeWalker(d).nextNode(); document.createNodeIterator(d).nextNode()",
        "customElements.define('x-' + Math.random().toString(36).slice(2).replace(/\\d/g, 'a'), class extends HTMLElement { static formAssociated = true; constructor() { super(); this.attachInternals().setFormValue('x') } }); customElements.whenDefined('x-z'); document.createElement('x-z')",
        "const f = new FormData(); f.append('a', new Blob(['x'])); f.append('b', 'c'); [...f]; new Response(f).text(); new Request('/x', { method: 'POST', body: f, headers: { a: 'b' } }).clone(); Response.json({ a: 1 }).json(); Response.error(); Response.redirect('/y'); new Headers([['a', 'b']]).get('a')",
        "fetch('/x', { signal: new AbortController().signal }).catch(() => {}); const x = new XMLHttpRequest(); x.open('GET', '/x'); x.setRequestHeader('a', 'b'); x.send(); x.abort(); navigator.sendBeacon('/b', 'x')",
        "const u = new URL('/a?b=c#d', location.href); u.searchParams.append('e', 'f'); [...u.searchParams]; u.hash = 'x'",
        "history.pushState({ a: 1 }, '', '#x'); navigation.navigate('#y'); navigation.entries(); navigation.currentEntry.getState(); location.hash = 'z'; history.replaceState(null, '')",
        "const o = indexedDB.open('d'); o.onupgradeneeded = () => { const s = o.result.createObjectStore('s', { keyPath: 'k' }); s.createIndex('i', 'v'); s.put({ k: 1, v: 2 }); s.openCursor().onsuccess = (e) => e.target.result?.continue(); s.index('i').getAll(IDBKeyRange.only(2)) }; indexedDB.databases()",
        "caches.open('c').then((c) => c.put('/x', new Response('y')).then(() => c.match('/x'))); localStorage.a = 1; localStorage.getItem('a'); ({ ...localStorage })",
        "const m = new MessageChannel(); m.port1.onmessage = () => {}; m.port2.postMessage({ a: new Map([[1, new Set([2])]]), b: new Blob(['x']) }); postMessage(1, '*'); structuredClone(new Date()); new BroadcastChannel('x').postMessage(1)",
        "const o = new MutationObserver(() => {}); o.observe(d, { childList: true, attributes: true }); d.append('x'); d.setAttribute('q', 1); o.takeRecords(); new ResizeObserver(() => {}).observe(d); new IntersectionObserver(() => {}).observe(d); new PerformanceObserver(() => {}).observe({ entryTypes: ['mark'] })",
        "performance.mark('a'); performance.measure('b', 'a'); performance.getEntries(); performance.now(); performance.timing; performance.toJSON()",
        "d.addEventListener('q', { handleEvent() {} }, { once: true, signal: new AbortController().signal }); d.dispatchEvent(new CustomEvent('q', { detail: 1, bubbles: true })).x; d.onclick = () => {}; d.click(); new MouseEvent('x', { view: window }); const e = document.createEvent('Event'); e.initEvent('x', true, true); e.composedPath()",
        "const g = () => {}; d.addEventListener('w', () => {}); d.addEventListener('w', g); d.addEventListener('w', g, true); d.addEventListener('w', () => {}, { once: true }); document.body.addEventListener('w', () => {}); d.onwheel = g; d.addEventListener('wheel', g); d.dispatchEvent(new Event('w', { bubbles: true })); d.removeEventListener('w', g); d.dispatchEvent(new Event('w'))",
        "localStorage.b = 1; localStorage.removeItem('b'); sessionStorage.b = 1; frames[0].postMessage([1], '*'); frames[0].addEventListener('w', () => {}); frames[0].addEventListener('w', () => {}, true); frames[0].dispatchEvent(new Event('w')); frames[0].document.body.append(document.createElement('p'))",
        "const f = document.createElement('form'); f.innerHTML = '<input name=a required><select name=b><option>1</select><textarea name=c></textarea><button>x</button>'; d.append(f); f.elements.a; f.reportValidity(); f.elements.a.validity.valid; f.elements[1].options[0].selected; new FormData(f); f.reset(); f.requestSubmit()",
        "const c = document.createElement('canvas'); const x = c.getContext('2d'); x.fillRect(0, 0, 1, 1); x.createLinearGradient(0, 0, 1, 1).addColorStop(0, 'red'); x.measureText('a'); x.getImageData(0, 0, 1, 1); new Path2D('M0 0'); c.toBlob(() => {}); new OffscreenCanvas(1, 1).getContext('2d')",
        "crypto.getRandomValues(new Uint8Array(4)); crypto.randomUUID(); crypto.subtle?.digest('SHA-256', new Uint8Array(1)); crypto.subtle?.generateKey({ name: 'HMAC', hash: 'SHA-256' }, true, ['sign'])",
        "new DOMParser().parseFromString('<p>', 'text/html').querySelector('p'); new XMLSerializer().serializeToString(d); document.implementation.createHTMLDocument('x').title; document.implementation.createDocument(null, 'a', null); document.evaluate('//p', document).iterateNext(); document.createElement('p').attachShadow({ mode: 'open' }).innerHTML = '<slot></slot>'",
        "new TextEncoder().encode('x'); new TextDecoder('utf-16le').decode(new Uint8Array(3), { stream: true }); atob(btoa('x')); new TextDecoderStream()",
        "matchMedia('(min-width: 1px)').addListener(() => {}); screen.width; visualViewport.width; navigator.userAgent; navigator.userActivation.isActive; navigator.languages; navigator.permissions?.query({ name: 'geolocation' }); new Notification('x'); navigator.clipboard?.writeText('x').catch(() => {})",
        "scheduler.postTask(() => {}, { priority: 'background' }); scheduler.yield(); new TaskController().setPriority('background'); requestIdleCallback(() => {}); requestAnimationFrame(() => {}); setTimeout(() => {}, 0); queueMicrotask(() => {}); AbortSignal.timeout(5); AbortSignal.any([AbortSignal.abort()])",
        "const v = document.createElement('video'); v.play().catch(() => {}); v.addTextTrack('subtitles'); v.buffered.length; new Audio(); new Image(); new Option('a'); navigator.mediaSession.metadata = new MediaMetadata({ title: 'x' })",
        "const i = document.createElement('iframe'); document.body.append(i); i.contentWindow?.document; i.contentWindow?.postMessage(1, '*'); i.remove(); open('/x'); new Worker(URL.createObjectURL(new Blob(['1']))); new WebSocket('wss://example.com/'); new EventSource('/e')",
        "const s = document.createElementNS('http://www.w3.org/2000/svg', 'svg'); s.className.baseVal; s.innerHTML = '<rect width=1 />'; s.firstChild.width.baseVal.value; s.createSVGPoint?.(); new DOMMatrix([1, 0, 0, 1, 0, 0]).inverse(); new DOMRect(1).toJSON(); d.getBoundingClientRect(); d.getClientRects()",
        "document.cookie = 'a=b'; document.write(''); document.title = 'x'; document.head; document.forms; document.fonts.ready; document.fonts.check('1px x'); new FontFace('x', 'url(x)').load(); document.startViewTransition?.(() => {}); d.popover = 'auto'; d.showPopover(); d.hidePopover()",
        "new Observable((s) => { s.next(1) }).map((x) => x).subscribe(() => {}); d.when?.('click').take(1).subscribe(); CSS.supports('a', 'b'); CSS.escape('a')",
    ];
    for watched_first in [false, true] {
    let doc = lean_dom::parse_html(b"<body><div id=d class=a></div><iframe></iframe>", None);
    let mut js = JsRuntime::new(JsConfig::default(), Box::new(Painter), doc, "https://example.com:8080/a/b?q=1#top").unwrap();
    // One of the same origin, as documents know the inside of each other then.
    let element = js.with_document(|d| d.descendants(d.root()).find(|&n| d.tag_name(n) == Some("iframe"))).unwrap();
    let inner = FrameInit::new(Box::new(Painter), lean_dom::parse_html(b"<body>", None), "https://example.com:8080/in");
    let inner = js.create_frame(FrameId::MAIN, element, inner).unwrap();
    js.in_frame(inner, |js| check(js, &[("addEventListener('storage', () => {}); localStorage.length", "0")])).unwrap();
    check(&mut js, &[("frames[0].document.URL", "https://example.com:8080/in")]);
    check(&mut js, &[(WATCH, "0"), ("var d = document.getElementById('d'); 0", "0")]);
    for round in 0..2 {
        if (round == 1) != watched_first {
            check(&mut js, &[(START, "0")]);
        }
        for code in USES {
            let said = run(&mut js, &format!("try {{ (() => {{ {code} }})(); '' }} catch (e) {{ String(e) }}"));
            assert_eq!(said, "", "{code}");
            js.run_until_idle(Duration::from_millis(200));
        }
    }
    let end = "on = false; delete Object.prototype.then; for (let i = undo.length - 1; i >= 0; i--) defineProperty(undo[i][0], undo[i][1], undo[i][2]); seen.length";
    let count: usize = run(&mut js, end).parse().unwrap();
    // That the watching works. Most of it sees nothing now, which is the point.
    println!("seen: {count}");
    assert!(count > 1000, "{count}");
    // Who has a promise has what it comes to.
    let values = "for (const v of new Set(seen.slice())) \
                  try { if (Object.prototype.toString.call(v) === '[object Promise]') Promise.prototype.then.call(v, (x) => note(x, 'a promise'), (x) => note(x, 'a promise')) } catch {} 0";
    check(&mut js, &[("from.includes('constructor of a promise')", "true"), (values, "0")]);
    js.run_until_idle(Duration::from_millis(200));
    check(&mut js, &[("found()", "")]);
    }
}

/// Those that the prelude waits for with `whenSettled`, or takes with `Promise.resolve`.
#[test]
fn promises_from_inside_do_not_ask_for_a_constructor() {
    let mut js = JsRuntime::new(JsConfig::default(), Box::new(Painter), lean_dom::parse_html(b"<p>x", None), "https://example.com/").unwrap();
    const WATCH: &str = "var asked = 0, out = [];
        const kept = [[Promise.prototype, 'constructor'], [Promise, Symbol.species]].map(([o, k]) => [o, k, Object.getOwnPropertyDescriptor(o, k)]), Native = Promise;
        const watch = () => { for (const [o, k] of kept) Object.defineProperty(o, k, { get() { asked++; return Native }, configurable: true }) };
        const end = () => { for (const [o, k, d] of kept) Object.defineProperty(o, k, d) };
        watch(); Promise.reject(0).then(() => {}, () => {}); const works = asked; asked = 0; works > 0";
    check(&mut js, &[(WATCH, "true")]);
    let uses = "const face = new FontFace('x', 'url(x)');
        const reader = new ReadableStream({ pull(c) { c.enqueue('piece'); c.close() } }).getReader(); const read = reader.read();
        let sink; const written = new WritableStream({ write(v) { sink = v } }).getWriter().write('text');
        const pipe = ReadableStream.from(['a']).pipeTo(new WritableStream({ write(v) { out.push(v) } })); 0";
    check(&mut js, &[(uses, "0")]);
    js.run_until_idle(Duration::from_millis(200));
    // Nothing is left on those that the page gets, and they do what they should.
    let after = "const seen = asked; end();
        const own = [face.loaded, read, written, pipe].some((p) => Object.hasOwn(p, 'constructor') || !(p instanceof Promise));
        read.then((r) => out.push(r.value)); [seen, own, sink].join()";
    check(&mut js, &[(after, "0,false,text")]);
    js.run_until_idle(Duration::from_millis(200));
    check(&mut js, &[("out.join()", "a,piece")]);
}

/// The functions of a frame outlive it: they may no more than before.
#[test]
fn a_frame_that_is_gone_compiles_nothing() {
    struct NoEval;
    impl JsHost for NoEval {
        no_trusted_types!();
        fn log(&mut self, _: LogLevel, _: &str) {}
        fn has_content_policy(&mut self) -> bool { true }
        fn allows(&mut self, c: &ContentCheck) -> bool { !matches!(c.kind, ContentKind::Eval | ContentKind::Wasm) }
    }
    let doc = || lean_dom::parse_html(b"<body><iframe></iframe>", None);
    let mut js = JsRuntime::new(JsConfig::default(), Box::new(NoEval), doc(), "https://example.com/").unwrap();
    let element = js.with_document(|d| d.descendants(d.root()).find(|&n| d.tag_name(n) == Some("iframe"))).unwrap();
    let init = || lean_js::FrameInit::new(Box::new(NoEval), doc(), "https://example.com/in");
    let id = js.create_frame(lean_js::FrameId::MAIN, element, init()).unwrap();
    run(&mut js, "ran = 0; attempt = (f) => { try { f(); return 'ok' } catch (e) { return e.name } }; take = () => { w = frames[0]; ev = w.eval; F = w.Function; W = w.WebAssembly; T = w.setTimeout }; take(); 0");
    let ways = "[() => ev('(o) => { o.ran = 1 }')(window), () => F('o', 'o.ran = 2')(window), () => F.prototype.constructor('o', 'o.ran = 3')(window), \
        () => new W.Module(new Uint8Array([0, 97, 115, 109, 1, 0, 0, 0]))].map(attempt).join() + ran";
    let refused = "EvalError,EvalError,EvalError,CompileError0";
    assert_eq!(run(&mut js, ways), refused);
    js.navigate_frame(id, init()).unwrap();
    assert_eq!(run(&mut js, ways), refused);
    run(&mut js, "take()");
    js.drop_frame(id);
    assert_eq!(run(&mut js, ways), refused);
    run(&mut js, "attempt(() => T('parent.ran = 4; ran = 4')); 0");
    js.run_until_idle(std::time::Duration::from_millis(100));
    assert_eq!(run(&mut js, "ran"), "0");
}

/// Numbers that natives read may be objects, whose script must find nothing
/// borrowed.
#[test]
fn numbers_may_run_script() {
    struct Media;
    impl JsHost for Media {
        no_trusted_types!();
        fn log(&mut self, _: LogLevel, _: &str) {}
        fn media_open(&mut self, _: &lean_js::DomView, _: lean_js::MediaRequest) -> bool {
            true
        }
    }
    let doc = lean_dom::parse_html(b"<body><iframe></iframe>", None);
    let mut js = JsRuntime::new(JsConfig::default(), Box::new(Media), doc, "https://example.com/").unwrap();
    run(
        &mut js,
        "asked = 0; real = Array.prototype.indexOf; \
         Array.prototype.indexOf = function (...a) { return this[1] === 'metadata' ? { valueOf() { asked++; document.createElement('b'); return 0 } } : real.apply(this, a) }; \
         a = new Audio(); a.preload = 'none'; a.src = '/x.mp3'; a.load(); 0",
    );
    js.run_until_idle(LONG);
    check(&mut js, &[("asked > 0", "true"), ("s = new Audio(); s.setAttributeNS('urn:x', 'src', '/y.mp3'); s.load(); 0", "0")]);
    let element = js.with_document(|d| d.descendants(d.root()).find(|&n| d.tag_name(n) == Some("iframe"))).unwrap();
    let init = lean_js::FrameInit::new(Box::new(Media), lean_dom::parse_html(b"<body>", None), "https://example.com/in");
    js.create_frame(lean_js::FrameId::MAIN, element, init).unwrap();
    // The node is gone as it is looked up.
    check(&mut js, &[("e = document.createElement('div'); try { e.getRootNode({ get composed() { frames[0].document.adoptNode(e); return true } }); 'ok' } catch (x) { x.name }", "InvalidStateError")]);
}

/// What the prelude keeps for itself has parts that are not always there. A
/// getter with such a name on `Object.prototype` must not be asked for them.
#[test]
fn object_prototype_does_not_lead_into_the_prelude() {
    let (mut js, _) = page("");
    let code = r#"
      var leaks = [];
      const own = (o, name) => Object.prototype.hasOwnProperty.call(o, name);
      for (const name of ['idbPath', 'placeOf', 'deliver', 'fontsChanged', 'animations', 'feedOf', 'sessionAction',
        'navigation', 'measured', 'ownBlob', 'kinOf', 'kin', 'localStorage', 'sessionStorage']) {
        Object.defineProperty(Object.prototype, name, { configurable: true, set() {}, get() {
          const area = name.endsWith('Storage') && this !== window && this !== Object.prototype;
          if (own(this, 'setFields') || own(this, 'urlSet') || area) leaks.push(name);
        } });
      }
      document.dispatchEvent(new Event('x'));
      localStorage.setItem('a', 'b');
      sessionStorage.setItem('a', 'b');
      new Response(new Blob(['x']));
      performance.mark('m');
      0"#;
    js.eval(code, "test").unwrap();
    js.run_until_idle(Duration::from_secs(1));
    check(&mut js, &[("leaks.join()", ""), ("localStorage.getItem('a')", "b")]);
}

#[test]
fn styles_in_edited_markup_are_checked() {
    let (mut js, _) = policed("<div id=h contenteditable>a</div>", &["bad"]);
    check(
        &mut js,
        &[
            ("var h = document.querySelector('#h'); getSelection().selectAllChildren(h);
              document.execCommand('insertHTML', false, '<i style=\"--x: bad\">q</i><b style=\"--x: 1\">r</b>')", "true"),
            ("`${h.textContent} ${h.querySelector('i').hasAttribute('style')} ${h.querySelector('b').hasAttribute('style')}`", "qr false true"),
        ],
    );
}
