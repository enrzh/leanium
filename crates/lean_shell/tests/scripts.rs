//! Pages with scripts, loaded from a local HTTP server on 127.0.0.1.

use std::collections::HashMap;
use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use lean_dom::{atoms, NodeId};
use lean_paint::{encode_png, FontContext, Pixmap};
use lean_shell::{
    capture, default_renderer, style, CaptureOptions, LoadOptions, LoadedPage, PageLoader,
    ResourceKind, ScriptOptions, ScriptReport, Until, Viewport,
};

/// Path, MIME type, body, delay in ms.
type Route = (&'static str, &'static str, Vec<u8>, u64);
type Hits = Arc<Mutex<HashMap<String, usize>>>;

const JS: &str = "text/javascript";

fn route(path: &'static str, mime: &'static str, body: &str) -> Route {
    (path, mime, body.as_bytes().to_vec(), 0)
}

fn slow(path: &'static str, body: &str, delay: u64) -> Route {
    (path, JS, body.as_bytes().to_vec(), delay)
}

fn serve(routes: Vec<Route>) -> (String, Hits) {
    serve_with(routes, |_| {})
}

fn serve_with(routes: Vec<Route>, before: impl Fn(&str) + Send + Sync + 'static) -> (String, Hits) {
    let before = Arc::new(before);
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let origin = format!("http://127.0.0.1:{}", listener.local_addr().unwrap().port());
    let hits = Hits::default();
    let (routes, counter) = (Arc::new(routes), hits.clone());
    std::thread::spawn(move || {
        for stream in listener.incoming().flatten() {
            let (routes, hits) = (routes.clone(), counter.clone());
            let before = before.clone();
            std::thread::spawn(move || answer(stream, &routes, &hits, &*before));
        }
    });
    (origin, hits)
}

fn answer(mut stream: TcpStream, routes: &[Route], hits: &Hits, before: &dyn Fn(&str)) {
    let (mut buf, mut chunk) = (Vec::new(), [0u8; 1024]);
    while !buf.windows(4).any(|w| w == b"\r\n\r\n") {
        match stream.read(&mut chunk) {
            Ok(0) | Err(_) => return,
            Ok(n) => buf.extend_from_slice(&chunk[..n]),
        }
    }
    // Closing a connection with a part of the request unread resets it, and the
    // client may lose the answer.
    let end = buf.windows(4).position(|w| w == b"\r\n\r\n").unwrap() + 4;
    let head = String::from_utf8_lossy(&buf).to_ascii_lowercase();
    let length = head.lines().find_map(|l| l.strip_prefix("content-length:")?.trim().parse().ok()).unwrap_or(0);
    while buf.len() < end + length {
        match stream.read(&mut chunk) {
            Ok(0) | Err(_) => return,
            Ok(n) => buf.extend_from_slice(&chunk[..n]),
        }
    }
    let head = String::from_utf8_lossy(&buf).into_owned();
    let path = head.split_whitespace().nth(1).unwrap_or("/").to_owned();
    *hits.lock().unwrap().entry(path.clone()).or_default() += 1;
    before(&path);
    let (status, mime, body) = match routes.iter().find(|r| r.0 == path) {
        Some((_, mime, body, delay)) => {
            std::thread::sleep(Duration::from_millis(*delay));
            ("200 OK", *mime, body.clone())
        }
        None if path == "/echo" => ("200 OK", "text/plain", head.into_bytes()),
        None => ("404 Not Found", "text/plain", b"nope".to_vec()),
    };
    let _ = write!(
        stream,
        "HTTP/1.1 {status}\r\nContent-Type: {mime}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
        body.len()
    );
    let _ = stream.write_all(&body);
}

fn options() -> LoadOptions {
    LoadOptions {
        viewport: Viewport {
            width: 640.0,
            height: 480.0,
            device_pixel_ratio: 1.0,
        },
        ..LoadOptions::default()
    }
}

/// Serves `html` as `/` and loads it.
fn load_with(html: &str, mut routes: Vec<Route>, opts: &LoadOptions) -> (LoadedPage, Hits) {
    routes.push(route("/", "text/html; charset=utf-8", html));
    let (origin, hits) = serve(routes);
    let page = PageLoader::new().load(&format!("{origin}/"), opts).unwrap();
    (page, hits)
}

fn load(html: &str, routes: Vec<Route>) -> LoadedPage {
    load_with(html, routes, &options()).0
}

fn report(page: &LoadedPage) -> &ScriptReport {
    page.scripts.as_ref().expect("scripts ran")
}

fn by_id(page: &LoadedPage, id: &str) -> NodeId {
    let doc = &page.document;
    doc.descendants(doc.root())
        .find(|&n| doc.attr(n, atoms::ID) == Some(id))
        .unwrap_or_else(|| panic!("no #{id}"))
}

fn text(page: &LoadedPage, id: &str) -> String {
    page.document.text_content(by_id(page, id))
}

fn local_log(html: &str) -> String {
    use base64::{engine::general_purpose::STANDARD, Engine};
    let url = format!("data:text/html;base64,{}", STANDARD.encode(html));
    let page = PageLoader::new().load(&url, &options()).unwrap();
    text(&page, "log")
}

#[test]
fn pageshow_follows_only_the_real_window_load() {
    let log = local_log(r#"<p id=log></p><script>
        const mark = s => document.getElementById('log').textContent += s;
        const Transition = PageTransitionEvent;
        window.PageTransitionEvent = function () { throw Error('replaced') };
        document.addEventListener('pageshow', () => mark('document '));
        window.addEventListener('pageshow', function (e) {
            mark(e.type + ' ');
            if (this === window && e.currentTarget === window && e.target === document &&
                e instanceof Transition && e.persisted === false && e.isTrusted &&
                e.bubbles && e.cancelable && e.composedPath()[0] === window) mark('ok ');
        });
        window.onload = e => {
            if (!e.isTrusted) return mark('script ');
            mark('load ');
            setTimeout(() => { window.dispatchEvent(new Event('load')); location.hash = 'next' }, 0);
        };
        window.onhashchange = () => mark('hash');
        window.dispatchEvent(new Event('load'));
    </script>"#);
    assert_eq!(log, "script load pageshow ok script hash");
}

#[test]
fn opening_during_load_only_shows_the_replacement_after_its_load() {
    let log = local_log(r#"<body><script>
        window.onload = () => {
            document.open();
            document.write('<p id=log>old load </p>');
            const mark = s => document.getElementById('log').textContent += s;
            window.onload = () => mark('new load ');
            window.onpageshow = () => mark('show');
            document.close();
        };
    </script>"#);
    assert_eq!(log, "old load new load show");
}

#[test]
fn pageshow_in_a_frame_uses_its_own_window_and_document() {
    let log = local_log(r#"<p id=log></p><script>
        window.onmessage = e => document.getElementById('log').textContent += e.data;
    </script><iframe srcdoc="<script>
        const mark = s => parent.postMessage(s, '*');
        window.onload = () => mark('load ');
        window.onpageshow = e => mark(e.target === document && e.currentTarget === window &&
            e instanceof PageTransitionEvent && e.persisted === false ? 'show' : 'wrong');
    </script>"></iframe>"#);
    assert_eq!(log, "load show");
}

fn inserted_order(first_ok: bool) -> String {
    let html = r#"<body><p id="log"></p><script>
        function mark(s) { document.getElementById('log').textContent += s; }
        function add(name, ordered) {
            const s = document.createElement('script');
            s.src = '/' + name;
            if (ordered) s.async = false;
            s.onload = () => {
                mark(name + '-load ');
                if (name === 'free') fetch('/release');
            };
            s.onerror = () => mark(name + '-error ');
            document.head.appendChild(s);
            s.async = ordered;
        }
        add('first', true);
        add('second', true);
        add('free', false);
        window.addEventListener('load', () => mark('done'));
    </script>"#;
    let mut routes = vec![
        route("/", "text/html", html),
        route("/second", JS, "mark('2 ');"),
        route("/free", JS, "mark('F ');"),
        route("/release", "text/plain", "ok"),
    ];
    if first_ok {
        routes.push(route("/first", JS, "mark('1 ');"));
    }
    hold_first(routes)
}

// With two workers, while one holds /first, the other must return /second
// before it can even start /free. Only script can release /first.
fn hold_first(routes: Vec<Route>) -> String {
    let (release, wait) = std::sync::mpsc::channel();
    let wait = Mutex::new(wait);
    let (origin, hits) = serve_with(routes, move |path| match path {
        "/first" => wait.lock().unwrap().recv_timeout(Duration::from_secs(5)).unwrap(),
        "/release" => release.send(()).unwrap(),
        _ => {}
    });
    let opts = LoadOptions { workers: 2, ..options() };
    let page = PageLoader::new().load(&format!("{origin}/"), &opts).unwrap();
    assert_eq!(hits.lock().unwrap().get("/release"), Some(&1));
    text(&page, "log")
}

#[test]
fn inserted_classics_keep_the_order_chosen_at_insertion() {
    assert_eq!(inserted_order(true), "F free-load 1 first-load 2 second-load done");
}

#[test]
fn inserted_classics_advance_after_the_first_error() {
    assert_eq!(inserted_order(false), "F free-load first-error 2 second-load done");
}

#[test]
fn opening_a_document_drops_waiting_and_ready_ordered_scripts() {
    let html = r#"<body><p id="log"></p><script>
        function add(name, ordered) {
            const s = document.createElement('script');
            if (ordered) s.async = false;
            s.src = '/' + name;
            document.head.appendChild(s);
        }
        window.onload = () => {
            add('first', true);
            add('second', true);
            add('free', false);
        };
    </script>"#;
    let replace = r#"
        const before = document.getElementById('log').textContent;
        document.open();
        document.write('<body><p id="log">' + before + '</p>');
        document.close();
        add('new', true);
    "#;
    let old = "document.getElementById('log').textContent += 'old';";
    let routes = vec![
        route("/", "text/html", html),
        route("/first", JS, old),
        route("/second", JS, old),
        route("/free", JS, replace),
        route("/new", JS, "document.getElementById('log').textContent += 'new'; fetch('/release');"),
        route("/release", "text/plain", "ok"),
    ];
    assert_eq!(hold_first(routes), "new");
}

#[test]
fn page_built_by_scripts() {
    let html = r#"<!doctype html><head><script src="/app.js"></script></head><body>
        <noscript>needs scripts</noscript><div id=root></div>
        <script>
          mount(document.getElementById('root'));
          setTimeout(() => add('timer'), 30);
          fetch('/data.json').then(r => r.json()).then(d => d.items.forEach(add));
          const xhr = new XMLHttpRequest();
          xhr.onload = () => add('xhr ' + JSON.parse(xhr.responseText).items.length);
          xhr.open('GET', '/data.json'); xhr.send();
        </script></body>"#;
    let app = r#"function mount(root) { root.innerHTML = '<h1>Built</h1><ul id=list></ul>'; }
        function add(text) { const li = document.createElement('li'); li.textContent = text; list.append(li); }"#;
    let routes = vec![
        route("/app.js", JS, app),
        route(
            "/data.json",
            "application/json",
            r#"{"items":["one","two"]}"#,
        ),
    ];
    let page = load(html, routes);
    assert!(page.errors.is_empty(), "{:?}", page.errors);
    let r = report(&page);
    assert_eq!(r.errors, []);
    assert_eq!((r.fetched, r.executed, r.requests), (1, 2, 2));
    assert!(r.heap_used > 0 && r.mutations > 0 && r.script_time > Duration::ZERO);
    let built = text(&page, "root");
    assert!(built.starts_with("Built"), "{built}");
    for part in ["timer", "one", "two", "xhr 2"] {
        assert!(built.contains(part), "{built}");
    }

    let opts = options();
    let mut styles = style(&page, opts.viewport);
    let mut fonts = FontContext::new();
    let shot = capture(
        &page,
        &mut styles,
        default_renderer(),
        &mut fonts,
        &CaptureOptions {
            viewport: opts.viewport,
            full_page: false,
            background: lean_paint::Color::WHITE,
        },
    )
    .unwrap();
    assert_eq!(&shot.png[1..4], b"PNG");
    assert!(shot.png.len() > 500);
}

#[test]
fn inserted_resources() {
    let html = r#"<!doctype html><body><p id=p>x</p><p id=log></p><script>
        const note = (t) => { document.getElementById('log').textContent += t + ';' };
        const link = document.createElement('link');
        link.rel = 'stylesheet'; link.href = '/late.css';
        link.onload = () => note('css ' + getComputedStyle(p).color);
        document.head.append(link);
        const img = new Image(); img.src = '/late.png'; document.body.append(img);
        const script = document.createElement('script');
        script.src = '/late.js'; script.onload = () => note('js');
        document.head.append(script);
        const bad = document.createElement('script');
        bad.src = '/missing.js'; bad.onerror = () => note('error');
        document.head.append(bad);
        addEventListener('load', () => note('load'));
        </script></body>"#;
    let png = encode_png(&Pixmap::new(9, 7).unwrap());
    let routes = vec![
        route("/late.css", "text/css", "#p { color: rgb(1, 2, 3) }"),
        slow("/late.js", "note('ran');", 40),
        ("/late.png", "image/png", png, 0),
    ];
    let (page, hits) = load_with(html, routes, &options());
    let log = text(&page, "log");
    assert!(log.contains("ran;js;") && log.contains("error;"), "{log}");
    assert!(log.contains("css rgb(1, 2, 3);"), "{log}");
    assert!(log.ends_with("load;"), "{log}");
    assert_eq!(page.images.len(), 1);
    let styles = style(&page, options().viewport);
    let color = styles.get(by_id(&page, "p")).unwrap().text.color;
    assert_eq!((color.r, color.g, color.b), (1, 2, 3));
    for path in ["/late.css", "/late.png", "/late.js"] {
        assert_eq!(hits.lock().unwrap().get(path), Some(&1), "{path}");
    }
    assert_eq!(page.errors.len(), 1, "{:?}", page.errors);
    assert_eq!(page.errors[0].kind, ResourceKind::Script);
}

#[test]
fn order_of_execution() {
    let html = r#"<!doctype html><head>
        <script>log = []; addEventListener('DOMContentLoaded', () => log.push('dcl:' + document.readyState));
          addEventListener('load', () => { log.push('load'); document.body.id = 'b'; b.title = log.join(' ') });</script>
        <script type=module>log.push('module')</script>
        <script defer src="/defer1.js"></script>
        <script defer src="/defer2.js"></script>
        <script async src="/async.js"></script>
        <script src="/slow.js"></script>
        <script src="/fast.js"></script>
        <script nomodule>log.push('nomodule')</script>
        <script type="application/json">{"not": "script"}</script>
        <script type="text/template"><p></script>
        </head><body><script>log.push('inline')</script></body>"#;
    let routes = vec![
        slow("/defer1.js", "log.push('defer1')", 120),
        slow("/defer2.js", "log.push('defer2')", 0),
        slow("/async.js", "log.push('async')", 300),
        slow("/slow.js", "log.push('slow')", 80),
        slow("/fast.js", "log.push('fast')", 0),
    ];
    let page = load(html, routes);
    let body = by_id(&page, "b");
    assert_eq!(
        page.document.attr(body, atoms::TITLE),
        Some("slow fast inline module defer1 defer2 dcl:interactive async load")
    );
}

#[test]
fn inline_module_survives_waiting_for_its_import() {
    let html = "<!doctype html><script type=module>import value from './v.js'; document.title = value + ' ready'</script>";
    let routes = vec![route("/v.js", JS, "export default 'module'")];
    let (page, _) = load_with(html, routes, &options());
    assert_eq!(report(&page).errors, []);
    assert_eq!(page.title().as_deref(), Some("module ready"));
}

#[test]
fn modules() {
    let html = r#"<!doctype html><script type=importmap>{"imports": {"lib": "/lib.js"}}</script>
        <script type=module src="/main.js"></script><p id=out></p>"#;
    let routes = vec![
        route("/main.js", JS, "import { a } from './a.js'; import lib from 'lib';\
            const { late } = await import('./late.js'); out.textContent = [a, lib, late, import.meta.url.slice(-8)].join();"),
        route("/a.js", JS, "import lib from '/lib.js'; export const a = 'a+' + lib;"),
        route("/lib.js", JS, "export default 'lib';"),
        route("/late.js", JS, "export const late = 'late';"),
    ];
    let (page, hits) = load_with(html, routes, &options());
    assert_eq!(report(&page).errors, []);
    assert_eq!(text(&page, "out"), "a+lib,lib,late,/main.js");
    assert_eq!(hits.lock().unwrap().get("/lib.js"), Some(&1));
}

#[test]
fn errors_stay_with_their_script() {
    let html = r#"<!doctype html><p id=p></p>
        <script>p.textContent += 'a'; missing();</script>
        <script>this is no script</script>
        <script src="/missing.js"></script>
        <script>
          setTimeout(() => { null.x }, 0);
          setTimeout(() => { p.textContent += 'c' }, 5);
          p.addEventListener('click', () => { throw new TypeError('in handler') });
          p.click(); Promise.reject(new Error('rejected'));
          p.textContent += 'b';
        </script>"#;
    let page = load(html, vec![]);
    assert_eq!(text(&page, "p"), "abc");
    let r = report(&page);
    assert_eq!(r.exceptions, 5, "{:?}", r.errors);
    let all = format!("{:?}", r.errors);
    for part in [
        "missing is not defined",
        "SyntaxError",
        "in handler",
        "rejected",
        "of null",
    ] {
        assert!(all.contains(part), "{all}");
    }
}

#[test]
fn runaway_scripts() {
    let html = r#"<!doctype html><p id=p>0</p>
        <script>for (;;);</script>
        <script>p.textContent = 'after loop'; (function f() { f() })()</script>
        <script>try { new ArrayBuffer(1e12) } catch (e) { p.textContent += ', ' + e.name }</script>
        <script>const all = []; for (;;) all.push(new Array(1e5).fill({}));</script>
        <script>p.textContent += ', after heap'; setInterval(() => { p.title = Math.random() }, 1)</script>"#;
    let mut opts = options();
    opts.scripts = ScriptOptions {
        budget: Duration::from_millis(2500),
        max_heap: 48 << 20,
        ..ScriptOptions::default()
    };
    let t = Instant::now();
    let (page, _) = load_with(html, vec![], &opts);
    assert!(t.elapsed() < Duration::from_secs(12), "{:?}", t.elapsed());
    assert_eq!(text(&page, "p"), "after loop, RangeError, after heap");
    let r = report(&page);
    assert!(r.out_of_memory, "{r:?}");
    assert!(r.timed_out, "{r:?}");
}

#[test]
fn deep_trees_from_scripts() {
    let html = r#"<!doctype html><body><p id=p></p><script>
        let at = document.body;
        for (let i = 0; i < 20000; i++) at = at.appendChild(document.createElement('div'));
        at.textContent = 'deep'; p.textContent = at.offsetWidth + getComputedStyle(at).display;
        </script>"#;
    let page = load(html, vec![]);
    let styles = style(&page, options().viewport);
    assert!(styles.element_count() > 20000);
    let doc = &page.document;
    assert!(doc.text_content(doc.root()).contains("deep"));
}

#[test]
fn layout_on_demand() {
    let html = r#"<!doctype html><style>body { margin: 0 } #a { width: 50%; height: 30px }</style>
        <div id=a></div><p id=p></p><script>
        const r = a.getBoundingClientRect(); const first = [r.width, r.height, innerWidth];
        a.style.width = '100px';
        p.textContent = [...first, a.offsetWidth, getComputedStyle(a).width, matchMedia('(min-width: 600px)').matches].join();
        </script>"#;
    let page = load(html, vec![]);
    assert_eq!(text(&page, "p"), "320,30,640,100,100px,true");
    assert_eq!(report(&page).layouts, 2);
}

/// Links tell when their style sheets are here, also those for paper, which many pages load so
/// that nothing waits for them; and a link may become a style sheet later.
#[test]
fn events_of_linked_sheets() {
    // A link can fire while a later script is still waiting for the sheets.
    let html = r#"<!doctype html><script>var all = []; function heard(what) { all.push(what); }</script>
        <link rel=stylesheet href=/plain.css onload="heard('plain')" onerror="heard('wrong')">
        <link rel=stylesheet href=/paper.css media=print onload="this.media='all'; heard('paper')">
        <link rel=preload as=style href=/late.css onload="this.onload = null; this.rel = 'stylesheet'; heard('late')">
        <link rel=stylesheet href=/none.css onload="heard('wrong')" onerror="heard('none')">
        <link rel=stylesheet href=/none2.css media=print onerror="heard('none2')">
        <div id=a>x</div><p id=p></p><script>
        const made = document.createElement('link');
        Object.assign(made, { rel: 'stylesheet', href: '/made.css', onload: () => heard('made') });
        document.head.append(made);
        const empty = document.createElement('link');
        empty.rel = 'stylesheet'; empty.onload = () => heard('empty');
        document.head.append(empty); empty.href = '/empty.css';
        addEventListener('load', () => setTimeout(() => {
          const s = getComputedStyle(a);
          p.textContent = [all.sort().join(' '), s.width, s.height, s.top, s.left, s.right, s.bottom].join(' ');
        }, 300));
        </script>"#;
    let css = |path, text| route(path, "text/css", text);
    let (page, hits) = load_with(
        html,
        vec![
            css("/plain.css", "#a { position: absolute; width: 10px }"),
            css("/paper.css", "#a { height: 20px }"),
            css("/late.css", "#a { top: 3px }"),
            css("/made.css", "#a { left: 4px }"),
            css("/empty.css", "#a { bottom: 6px }"),
        ],
        &options(),
    );
    let said = text(&page, "p");
    assert!(said.starts_with("empty late made none none2 paper plain 10px 20px 3px 4px "), "{said}");
    assert!(said.ends_with(" 6px"), "{said}");
    assert_eq!(hits.lock().unwrap().get("/plain.css"), Some(&1));
}

/// Script reads and changes the rules of a `<link>`, each element for itself.
#[test]
fn rules_of_linked_sheets() {
    let html = r#"<!doctype html><link rel=stylesheet href=/a.css><link rel=stylesheet href=/a.css media=print><link rel=stylesheet href=/none.css>
        <div id=a>x</div><p id=p></p><script>
        const [s, twin, none] = document.styleSheets, said = [];
        const now = () => said.push(getComputedStyle(a).width);
        said.push(s.cssRules.length, s.cssRules[0].selectorText, s.cssRules === s.cssRules, none.cssRules.length);
        now(); s.insertRule('#a { width: 20px }', 1); now();
        const last = s.cssRules[1]; last.style.width = '30px'; now();
        said.push(s.cssRules[1] === last, twin.cssRules.length);
        s.deleteRule(1); now();
        s.insertRule('#a { height: 7px }', 1); said.push(a.offsetHeight);
        p.textContent = said.join(' ');
        </script>"#;
    let page = load(html, vec![route("/a.css", "text/css", "#a { width: 10px }")]);
    assert_eq!(text(&page, "p"), "1 #a true 0 10px 20px 30px true 1 10px 7");
}

/// Rules in `@container` count in the answers and in the picture.
#[test]
fn containers_on_demand() {
    let html = r#"<!doctype html><style>body { margin: 0 } #c { container-type: inline-size; width: 50% }
        #a { height: 30px } @container (max-width: 400px) { #a { height: 60px; color: rgb(1, 2, 3) } }</style>
        <div id=c><div id=a></div></div><p id=p></p><script>
        const now = () => getComputedStyle(a).color + a.offsetHeight;
        const list = [now()]; c.style.width = '500px'; list.push(now()); c.style.width = '';
        p.textContent = list.join(' ');
        </script>"#;
    let page = load(html, vec![]);
    assert_eq!(text(&page, "p"), "rgb(1, 2, 3)60 rgb(0, 0, 0)30");
    let mut styles = style(&page, options().viewport);
    let out = default_renderer()(&page, &mut styles, &mut FontContext::new(), options().viewport);
    let a = by_id(&page, "a");
    assert!(format!("{:?}", styles.get(a).unwrap().layout.height).contains("60"));
    assert!(out.content_height > 60.0);
}

/// `Date`, `performance` and timers tell one time.
#[test]
fn one_time_for_all() {
    let html = r#"<!doctype html><p id=p></p><script>
        const off = () => Math.abs(performance.timeOrigin + performance.now() - Date.now()) < 3;
        const list = [off()], from = performance.now();
        setTimeout(() => { list.push(off(), performance.now() - from >= 200);
          requestAnimationFrame((t) => { list.push(off(), Math.abs(t - performance.now()) < 20); p.textContent = list.join() }) }, 200);
        </script>"#;
    assert_eq!(text(&load(html, vec![]), "p"), "true,true,true,true,true");
}

#[test]
fn requests_carry_only_cookies_that_were_set() {
    let html = r#"<!doctype html><p id=p></p><script>
        document.cookie = 'secret=1';
        fetch('/echo', { method: 'POST', body: 'x', headers: { Cookie: 'secret=2', 'X-Own': 'yes' }, credentials: 'include' })
          .then(r => r.text()).then(t => { p.textContent = t.toLowerCase() });
        fetch('file:///etc/hosts').catch(e => { p.title = e.name });
        </script>"#;
    let page = load(html, vec![]);
    let head = text(&page, "p");
    assert!(
        head.starts_with("post /echo") && head.contains("x-own: yes"),
        "{head}"
    );
    // What `document.cookie` set is sent, what the `Cookie` header said is not.
    assert_eq!(head.matches("secret").count(), 1, "{head}");
    assert!(head.contains("cookie: secret=1"), "{head}");
    assert_eq!(
        page.document.attr(by_id(&page, "p"), atoms::TITLE),
        Some("TypeError")
    );
}

#[test]
fn without_scripts() {
    let html = "<!doctype html><p id=p>x</p><noscript><b id=n>shown</b></noscript><script>p.textContent = 'y'</script>";
    let mut opts = options();
    opts.scripts.enabled = false;
    let (page, _) = load_with(html, vec![], &opts);
    assert!(page.scripts.is_none());
    assert_eq!(
        (text(&page, "p"), text(&page, "n")),
        ("x".into(), "shown".into())
    );
    // V8 does not start for a page without scripts.
    let page = load(
        "<!doctype html><p id=p>x</p><noscript id=n>hidden</noscript>",
        vec![],
    );
    assert!(page.scripts.is_none());
    assert_eq!(text(&page, "n"), "");
}

/// Even when the network was faster than the start of the engine.
#[test]
fn async_scripts_run_after_the_ones_in_front() {
    let html = "<title></title><script>log = []</script><script>var first = 1</script>\
        <script async src='data:text/javascript,log.push(typeof first)'></script>\
        <script async type=module>log.push('module ' + typeof first)</script>\
        <script>var second = 1</script><script>addEventListener('load', () => { document.title = log.sort().join() })</script>";
    let (origin, _) = serve(vec![route("/", "text/html", html)]);
    let page = PageLoader::new().load(&origin, &options()).unwrap();
    assert_eq!(page.title().as_deref(), Some("module number,number"));
}

/// Waits for timers and frames are skipped, and all clocks agree on it.
#[test]
fn waits_are_skipped_on_every_clock() {
    let html = r#"<!doctype html><body><p id=order></p><p id=clocks></p><p id=dates></p><script>
        const say = (t) => { order.textContent += t + ';' };
        const from = [Date.now(), performance.now(), +new Date()];
        let last = 0, back = 0;
        const look = () => { const n = Date.now(); if (n < last) back++; last = n; };
        let steps = 0;
        const step = () => { look(); order.title = steps; if (++steps < 9) setTimeout(step, 400); else {
          const d = [Date.now() - from[0], performance.now() - from[1], new Date() - from[2]];
          clocks.textContent = d.every((x) => x >= 3190 && x < 5000 && Math.abs(x - d[1]) < 3) + ' ' + back;
        } };
        step();
        setTimeout(() => say('b'), 300); setTimeout(() => say('a'), 200);
        const D = Date, d = new Date(0);
        class Mine extends Date {}
        dates.textContent = [d.getTime(), d instanceof Date, d.constructor === D, new Mine(5).getTime(),
          new Mine() instanceof Mine, typeof Date(), new Date(2020, 1, 2).getFullYear(), Date.UTC(1970, 0, 1),
          Object.prototype.toString.call(new Date()), Date.length].join();
        </script></body>"#;
    let mut opts = options();
    opts.scripts.budget = Duration::from_secs(20);
    let t = Instant::now();
    let (page, _) = load_with(html, Vec::new(), &opts);
    let r = report(&page);
    assert_eq!(r.errors, []);
    assert_eq!(text(&page, "order"), "a;b;");
    assert_eq!(text(&page, "clocks"), "true 0");
    assert_eq!(text(&page, "dates"), "0,true,true,5,true,string,2020,0,[object Date],7");
    assert!(r.skipped >= Duration::from_secs(3), "{r:?}");
    // Real time is far below that of the page, also on a busy machine.
    assert!(t.elapsed() < r.skipped, "{:?} {r:?}", t.elapsed());
}

/// Skipping has the limits that waiting had.
#[test]
fn endless_pages_end() {
    let html = r#"<!doctype html><body><p id=p></p><p id=q></p><script>
        const frame = () => { p.textContent = +p.textContent + 1; requestAnimationFrame(frame) };
        requestAnimationFrame(frame);
        setInterval(() => { q.textContent += 'x' }, 50);
        setTimeout(() => { q.textContent = 'too far' }, 60000);
        </script></body>"#;
    let t = Instant::now();
    let page = load(html, Vec::new());
    let r = report(&page);
    assert!(r.timed_out, "{r:?}");
    assert_eq!((text(&page, "p").as_str(), r.frames), ("10", 10));
    let ticks = text(&page, "q");
    assert!(ticks.chars().all(|c| c == 'x') && (20..=60).contains(&ticks.len()), "{ticks}");
    assert!(r.skipped <= options().scripts.budget, "{r:?}");
    assert!(t.elapsed() < options().scripts.budget, "{:?}", t.elapsed());
}

/// Who waits for words has as many frames as there is time for, and sees what
/// moves; any other picture is taken as if no time went by.
#[test]
fn a_test_has_frames_and_animations() {
    let html = r#"<!doctype html><style>#a { opacity: 1; transition: opacity 1s linear }</style><body><p id=p></p><i id=a></i><i id=b></i><script>
        let n = 0; const list = [];
        const b = document.getElementById('b'), a = document.getElementById('a'), of = (e, p) => getComputedStyle(e)[p];
        const x = b.animate({ marginLeft: ['0px', '100px'] }, 1000);
        x.pause(); x.currentTime = 500;
        list.push(of(b, 'marginLeft')); of(a, 'opacity'); a.style.opacity = 0; list.push(of(a, 'opacity'));
        a.ontransitionend = (e) => { list.push(e.propertyName, of(a, 'opacity')); p.textContent = list.join(); console.log('all ' + 'done') };
        const frame = () => { n++; if (n === 30) list.push(of(a, 'opacity') > 0.3 && of(a, 'opacity') < 0.7); requestAnimationFrame(frame) };
        requestAnimationFrame(frame);
        </script></body>"#;
    let mut opts = options();
    opts.scripts.budget = Duration::from_secs(20);
    opts.scripts.until = Until::Console("all done".into());
    let t = Instant::now();
    let (page, _) = load_with(html, Vec::new(), &opts);
    let r = report(&page);
    assert_eq!(text(&page, "p"), "50px,1,true,opacity,0");
    assert!(!r.timed_out && (50..90).contains(&r.frames), "{r:?}");
    assert!(t.elapsed() < Duration::from_secs(10), "{:?}", t.elapsed());
    let page = load(html, Vec::new());
    assert_eq!((text(&page, "p").as_str(), report(&page).frames), ("", 10));
}

/// While a request is under way, timers run in real time: a timeout must not
/// win against an answer that is on its way.
#[test]
fn requests_take_real_time() {
    let html = r#"<!doctype html><body><p id=p></p><script>
        const timeout = new Promise((r) => setTimeout(() => r('timeout'), 450));
        const answer = fetch('/slow').then((r) => r.text());
        Promise.race([timeout, answer]).then((t) => { p.textContent = t });
        </script></body>"#;
    let (page, _) = load_with(html, vec![("/slow", "text/plain", b"answer".to_vec(), 60)], &options());
    assert_eq!(text(&page, "p"), "answer");
    let r = report(&page);
    assert!(r.fetch_wait + r.timer_wait >= Duration::from_millis(40), "{r:?}");
}

#[test]
fn pictures_at_load_or_settled() {
    let html = r#"<!doctype html><body><p id=p></p><script src=/a.js></script><script>
        const say = (t) => { p.textContent += t + ';' };
        addEventListener('load', () => { say('load'); setTimeout(() => say('soon'));
          requestAnimationFrame(() => { say('frame'); requestAnimationFrame(() => say('second')) });
          setTimeout(() => say('late'), 100) });
        </script></body>"#;
    let at = |until| {
        let mut opts = options();
        opts.scripts.until = until;
        load_with(html, vec![slow("/a.js", "", 20)], &opts).0
    };
    let page = at(Until::Load);
    assert_eq!(text(&page, "p"), "load;soon;frame;");
    assert_eq!(report(&page).executed, 2);
    let t = page.timings;
    assert!(t.to_load >= Duration::from_millis(20) && t.to_load <= t.to_first_paint_ready, "{t:?}");
    let page = at(Until::Settled);
    let all = text(&page, "p");
    assert!(all.starts_with("load;soon;frame;second;") && all.ends_with("late;"), "{all}");
}

#[test]
fn what_holds_up_the_end() {
    let page = |js: &str| format!("<!doctype html><p id=a>-</p><script>onload = () => {{ {js} }}</script>");
    let routes = || vec![slow("/late", "document.getElementById('a').textContent = 'late'", 700), slow("/never", "", 8000)];
    let shown = ".then(() => { document.getElementById('a').textContent = 'answered' })";
    // Script, whether its end is seen, and the least and most time it takes.
    let cases = [
        (format!("fetch('/late'){shown}"), "answered", (650, 1400)),
        ("document.head.append(Object.assign(document.createElement('script'), {src: '/late'}))".into(), "late", (650, 1400)),
        // Nobody can tell a request that is answered when there is news from a
        // slow one.
        (format!("fetch('/never'){shown}"), "-", (1300, 2500)),
        // Script cannot read the answer, so it seldom matters.
        (format!("fetch('/late', {{mode: 'no-cors'}}){shown}"), "-", (200, 600)),
        // These say that they do not matter.
        (format!("fetch('/late', {{keepalive: true}}){shown}"), "-", (0, 400)),
        (format!("fetch('/late', {{headers: {{Purpose: 'prefetch'}}}}){shown}"), "-", (0, 400)),
        (format!("fetch('/late', {{headers: {{'Next-Router-Prefetch': '1'}}}}){shown}"), "-", (0, 400)),
    ];
    for (js, text_of_a, (least, most)) in cases {
        let (page, _) = load_with(&page(&js), routes(), &options());
        let r = report(&page);
        assert_eq!(text(&page, "a"), text_of_a, "{js}");
        let took = r.settle_time.as_millis();
        assert!((least..most).contains(&took), "{js}: {took} ms");
        let [request] = &r.settle.requests[..] else { panic!("{:?}", r.settle.requests) };
        assert!(request.awaited == (least > 0) && request.answered.is_some() == (text_of_a != "-"), "{request:?}");
        assert!(!r.timed_out);
    }
}

/// A page that is only captured has frames, observers and a scroll position too.
#[test]
fn scrolling_and_observers_of_a_capture() {
    let page = load(
        "<!doctype html><body style='margin:0'><div id=a style='width:200px;height:3000px'></div><p id=low style='margin:0'>low</p><p id=log><script>
        const log = document.getElementById('log'), low = document.getElementById('low');
        const note = (t) => log.append(t + ' ');
        addEventListener('scroll', () => note('scroll ' + scrollY));
        new IntersectionObserver((l) => l.forEach((e) => note('seen ' + e.isIntersecting))).observe(low);
        new ResizeObserver((l) => l.forEach((e) => note('width ' + e.contentRect.width))).observe(document.getElementById('a'));
        addEventListener('load', () => setTimeout(() => scrollTo(0, 2900), 50));</script>",
        Vec::new(),
    );
    let log = text(&page, "log");
    for part in ["width 200", "seen false", "scroll 2", "seen true"] {
        assert!(log.contains(part), "{part}: {log}");
    }
    let mut styles = lean_shell::style(&page, options().viewport);
    let mut fonts = page.take_fonts();
    let out = lean_shell::default_renderer()(&page, &mut styles, &mut fonts, options().viewport);
    let below = out.content_height - options().viewport.height;
    assert!(log.contains(&format!("scroll {}", below.min(2900.0))), "{below}: {log}");
}

#[test]
fn what_script_focuses_looks_like_it() {
    let page = load(
        "<style>#a:focus{width:50px} div:focus-within{height:70px} #b:focus{width:1px}</style>
         <div id=d><input id=a style='width:'><input id=b></div><p id=p></p>
         <script>const h = () => d.getBoundingClientRect().height; const before = h(); b.focus(); a.focus();
         p.textContent = [before === 70, h() === 70, a.getBoundingClientRect().width < 70, a.matches(':focus')].join();</script>",
        vec![],
    );
    assert_eq!(text(&page, "p"), "false,true,true,true");
    // The picture is of the same state.
    let styles = lean_shell::style(&page, options().viewport);
    let height = |id: &str| format!("{:?}", styles.get(by_id(&page, id)).unwrap().layout.height);
    assert!(height("d").contains("70"), "{}", height("d"));
}

#[test]
fn what_is_removed_has_no_focus() {
    for ask in ["d.offsetWidth", "0"] {
        let page = load(
            &format!("<style>div:focus-within{{height:70px}}</style><div id=d><input id=a></div>
             <script>a.focus(); d.offsetWidth; a.remove(); {ask}</script>"),
            vec![],
        );
        let styles = lean_shell::style(&page, options().viewport);
        let height = format!("{:?}", styles.get(by_id(&page, "d")).unwrap().layout.height);
        assert!(!height.contains("70"), "{ask}: {height}");
    }
}

/// The tracks of a grid are those of its layout; other values as written.
#[test]
fn grids_as_computed_styles() {
    let page = load(
        "<style>#g{display:grid;width:300px;grid-template-columns:[a] 50px 1fr;grid-template-areas:'x y';grid-auto-flow:dense}
         #n{grid-template-columns:[a] 50px 1fr}</style><div id=g><p id=c style='height:20px;margin:0;grid-row:1 / span 2'></div><div id=n></div>
         <p id=out><script>const s = (n, p) => getComputedStyle(n)[p];
         const t = [s(g, 'gridTemplateColumns'), s(g, 'gridTemplateAreas'), s(g, 'gridAutoFlow'), s(c, 'gridRow'), s(n, 'gridTemplateColumns')];
         g.style.width = '150px'; t.push(s(g, 'gridTemplateColumns')); out.textContent = t.join('|')</script>",
        vec![],
    );
    let want = "[a] 50px 250px|\"x y\"|dense|1 / span 2|[a] 50px 1fr|[a] 50px 100px";
    assert_eq!(text(&page, "out"), want);
}

/// A captured page has the entries that its scripts make.
#[test]
fn captured_pages_go_back() {
    let page = load(
        "<p id=out><script>const heard = [], to = [-1, -1, 2, -9]; addEventListener('popstate', e => {
         heard.push(e.state + location.hash); to.length ? history.go(to.shift()) : 0; out.textContent = heard.join() });
         history.replaceState('a', ''); history.pushState('b', '', '#b'); history.pushState('c', '', '#c'); history.go(to.shift());
         setTimeout(() => navigation.back().finished.then(() => out.textContent += ' ' + history.state), 100)</script>",
        vec![],
    );
    assert_eq!(text(&page, "out"), "b#b,a,c#c,b#b b");
}

/// Each of these goes on in a way of its own after it was ended.
#[test]
fn scripts_that_come_back() {
    let html = r#"<!doctype html><p id=p>0</p>
        <script>try { for (;;); } finally { for (;;); }</script>
        <script>const again = () => { Promise.resolve().then(again); for (;;); }; again();</script>
        <script>addEventListener('error', () => { for (;;); }); const o = { get x() { for (;;); } }; JSON.stringify(o);</script>
        <script>customElements.define('x-y', class extends HTMLElement { connectedCallback() { try { for (;;); } catch { for (;;); } } }); document.body.append(document.createElement('x-y'));</script>
        <script>p.textContent = 'after all'</script>"#;
    let mut opts = options();
    opts.scripts = ScriptOptions { budget: Duration::from_millis(4000), ..ScriptOptions::default() };
    let t = Instant::now();
    let (page, _) = load_with(html, vec![], &opts);
    assert!(t.elapsed() < Duration::from_secs(20), "{:?}", t.elapsed());
    assert!(report(&page).timed_out);
}

/// Others take the machine meanwhile.
#[test]
fn a_script_beside_busy_threads_has_its_time() {
    use std::sync::atomic::{AtomicBool, Ordering};
    let html = r#"<!doctype html><p id=p>0</p>
        <script>let x = 0; const end = performance.now() + 700; while (performance.now() < end) x++; p.textContent = 'done'</script>"#;
    let mut opts = options();
    // Half of it is for one script: less than that one runs on a clock.
    opts.scripts = ScriptOptions { budget: Duration::from_millis(1000), ..ScriptOptions::default() };
    let stop = AtomicBool::new(false);
    let count = 6 * std::thread::available_parallelism().map_or(8, |n| n.get());
    std::thread::scope(|s| {
        for _ in 0..count {
            s.spawn(|| while !stop.load(Ordering::Relaxed) { std::hint::spin_loop() });
        }
        let (page, _) = load_with(html, vec![], &opts);
        stop.store(true, Ordering::Relaxed);
        assert_eq!(text(&page, "p"), "done");
    });
}
