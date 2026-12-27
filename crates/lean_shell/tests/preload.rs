//! `<link rel=preload>` and `<link rel=modulepreload>`: their events, that the real request gets
//! what they have fetched, and that they get past no policy.

use std::io::{BufRead, BufReader, Write};
use std::net::TcpListener;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use lean_net::{AddressSpace, Client, ClientConfig};
use lean_shell::session::{Arrived, Cancel, Command, Navigation, PageSession, SessionOptions, Update};

/// Type, other header lines, body.
type File = (&'static str, &'static str, &'static str);

/// The status and the file for a path, by its ending.
fn file(host: &str, path: &str) -> (u16, File) {
    let name = path.trim_start_matches('/').split('?').next().unwrap_or("");
    let open = "access-control-allow-origin: *\r\n";
    match name {
        "gone.js" => (404, ("text/plain", "", "gone")),
        "away.js" => (302, ("text/plain", "location: http://b.test/there.js\r\n", "")),
        "slow.js" => {
            std::thread::sleep(Duration::from_millis(200));
            (200, ("text/javascript", open, "window.ran = (window.ran || 0) + 1"))
        }
        "root.js" => (200, ("text/javascript", open, "import late from '/late.js'; window.said = late")),
        "late.js" => {
            std::thread::sleep(Duration::from_millis(500));
            (200, ("text/javascript", open, "export default 'late'"))
        }
        _ if name.ends_with(".js") && host == "closed.test" => (200, ("text/javascript", "", "")),
        _ if name.ends_with("m.js") => (200, ("text/javascript", open, "export default 'module'")),
        _ if name.ends_with(".js") => (200, ("text/javascript", open, "window.ran = (window.ran || 0) + 1")),
        _ if name.ends_with(".css") => (200, ("text/css", open, "p { width: 7px }")),
        _ if name.ends_with(".svg") => (200, ("image/svg+xml", open, "<svg xmlns='http://www.w3.org/2000/svg' width='3' height='4'/>")),
        _ if name.ends_with(".vtt") => (200, ("text/vtt", open, "WEBVTT")),
        _ => (200, ("text/plain", open, "text")),
    }
}

struct World {
    client: Arc<Client>,
    /// `host/path` of all requests.
    asked: Arc<Mutex<Vec<String>>>,
}

impl World {
    /// How often a file was asked for.
    fn hits(&self, name: &str) -> usize {
        self.asked.lock().unwrap().iter().filter(|u| u.ends_with(name)).count()
    }
}

/// `/` is a document with these header lines and this text.
fn world(headers: &'static str, body: &str) -> World {
    let page = format!("<!doctype html><title>t</title>{body}");
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    let asked = Arc::new(Mutex::new(Vec::new()));
    let log = asked.clone();
    std::thread::spawn(move || {
        for mut stream in listener.incoming().flatten() {
            let (log, page) = (log.clone(), page.clone());
            std::thread::spawn(move || {
                let mut lines = BufReader::new(stream.try_clone().unwrap()).lines().map_while(Result::ok);
                let path = lines.next().unwrap_or_default().split(' ').nth(1).unwrap_or_default().to_owned();
                let rest: Vec<String> = lines.take_while(|l| !l.is_empty()).collect();
                let host = rest.iter().find_map(|l| l.to_ascii_lowercase().strip_prefix("host:").map(|h| h.trim().to_owned())).unwrap_or_default();
                log.lock().unwrap().push(format!("{host}{path}"));
                let (status, kind, extra, body) = match &*path {
                    "/" => (200, "text/html", headers, &*page),
                    "/format" => {
                        let json = rest.iter().any(|line| line.eq_ignore_ascii_case("accept: application/json"));
                        (200, "text/plain", "Vary: Accept\r\n", if json { "json" } else { "default" })
                    }
                    _ => {
                        let (status, (kind, extra, body)) = file(&host, &path);
                        (status, kind, extra, body)
                    }
                };
                let _ = write!(
                    stream,
                    "HTTP/1.1 {status} X\r\ncontent-type: {kind}\r\ncache-control: no-store\r\n{extra}content-length: {}\r\nconnection: close\r\n\r\n{body}",
                    body.len()
                );
            });
        }
    });
    let client = Arc::new(Client::new(ClientConfig {
        cache_budget_bytes: 0,
        test_address_spaces: vec![(addr, AddressSpace::Public)],
        test_resolver: Some(Arc::new(move |host, _| host.ends_with(".test").then(|| vec![addr]))),
        ..ClientConfig::default()
    }));
    World { client, asked }
}

struct Page<'a> {
    s: PageSession<'a>,
    updates: Vec<Update>,
}

fn visit(w: &World, f: impl FnOnce(&mut Page)) {
    let mut arrived = Arrived::fetch(&w.client, &Navigation::to("http://a.test/"), SessionOptions::default()).unwrap();
    let s = PageSession::open(&mut arrived, None, None, true, &Cancel::default()).unwrap();
    let mut page = Page { s, updates: Vec::new() };
    page.settle();
    f(&mut page);
    page.s.close();
}

impl Page<'_> {
    fn settle(&mut self) {
        let end = Instant::now() + Duration::from_secs(10);
        loop {
            let now = Instant::now();
            match self.s.wake_at(now) {
                Some(t) if t <= now => self.s.run(now),
                Some(t) if t <= now + Duration::from_millis(100) || self.s.is_fetching() => std::thread::sleep(Duration::from_millis(1)),
                _ => break,
            }
            self.s.refresh();
            assert!(Instant::now() < end, "the page does not come to rest");
        }
        self.updates.extend(self.s.take_updates());
    }

    fn eval(&mut self, js: &str) -> String {
        self.s.command(Command::Eval(js.into()), Instant::now());
        self.settle();
        let at = self.updates.iter().rposition(|u| matches!(u, Update::Evaluated(_))).unwrap();
        let Update::Evaluated(result) = self.updates.remove(at) else { unreachable!() };
        result.unwrap_or_else(|e| panic!("{js}: {e}"))
    }

    fn until(&mut self, js: &str, want: &str) {
        let end = Instant::now() + Duration::from_secs(5);
        loop {
            let got = self.eval(js);
            if got == want {
                return;
            }
            assert!(Instant::now() < end, "{js}: {got} instead of {want}; {:?}", self.s.security().warnings());
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    /// Gives requests the time to be made that should not.
    fn linger(&mut self) {
        for _ in 0..15 {
            std::thread::sleep(Duration::from_millis(10));
            self.settle();
        }
    }
}

/// `link(attributes)` adds a link; `log` has how each ended.
const TOOLS: &str = "<script nonce=n>const log = [], hear = (l) => {
      l.onload = () => log.push(l.id + ' load'); l.onerror = () => log.push(l.id + ' error'); return l };
    const link = (id, attributes) => { const l = document.createElement('link'); l.id = id;
      for (const [k, v] of Object.entries(attributes)) l.setAttribute(k, v);
      document.head.append(hear(l)); return l };
    const said = () => log.slice().sort().join();</script>";

/// The kinds, with a file for each.
const KINDS: [(&str, &str); 6] = [("script", "a.js"), ("style", "a.css"), ("font", "a.woff"), ("image", "a.svg"), ("fetch", "a.txt"), ("track", "a.vtt")];

#[test]
fn links_of_scripts_and_of_the_parser_have_events() {
    let markup: String = KINDS
        .iter()
        .map(|(kind, file)| format!("<link id=p-{kind} rel=preload as={kind} crossorigin href=/p-{file} onload=\"log.push(id + ' load')\" onerror=\"log.push(id + ' error')\">"))
        .collect();
    let w = world("", &format!("{TOOLS}{markup}<link id=p-module rel=modulepreload href=/pm.js onload=\"log.push(id + ' load')\">"));
    visit(&w, |p| {
        for (kind, file) in KINDS {
            p.eval(&format!("link('s-{kind}', {{ rel: 'preload', as: '{kind}', href: '/s-{file}' }}); 0"));
        }
        p.eval("link('s-module', { rel: 'modulepreload', href: '/sm.js' }); 0");
        let mut want: Vec<String> = KINDS.iter().map(|k| k.0).chain(["module"]).flat_map(|k| [format!("p-{k} load"), format!("s-{k} load")]).collect();
        want.sort();
        p.until("said()", &want.join(","));
        p.linger();
        assert_eq!(p.eval("said()"), want.join(","), "each once");
        for (_, file) in KINDS.into_iter().chain([("", "m.js")]) {
            let dash = if file == "m.js" { "" } else { "-" };
            assert_eq!((w.hits(&format!("/p{dash}{file}")), w.hits(&format!("/s{dash}{file}"))), (1, 1), "{file}");
        }
    });
}

#[test]
fn failures_and_what_is_not_asked_for() {
    let w = world("", TOOLS);
    visit(&w, |p| {
        p.eval(
            "link('gone', { rel: 'preload', as: 'script', href: '/gone.js' });
             link('gone-module', { rel: 'modulepreload', href: '/gone.js?m' });
             link('closed', { rel: 'preload', as: 'script', crossorigin: '', href: 'http://closed.test/c.js' });
             link('scheme', { rel: 'preload', as: 'script', href: 'file:///x.js' });
             link('unknown', { rel: 'preload', as: 'nonsense', href: '/no1.js' });
             link('none', { rel: 'preload', href: '/no2.js' });
             link('type', { rel: 'preload', as: 'script', type: 'text/other', href: '/no3.js' });
             link('media', { rel: 'preload', as: 'script', media: 'print', href: '/no4.js' });
             link('empty', { rel: 'preload', as: 'script', href: '' });
             window.apart = hear(document.createElement('link')); Object.assign(apart, { rel: 'preload', as: 'script', href: '/no5.js' }); 0",
        );
        // An answer is an answer, but there is no module without one.
        p.until("said()", "closed error,gone load,gone-module error,scheme error");
        p.linger();
        assert_eq!(p.eval("said()"), "closed error,gone load,gone-module error,scheme error");
        assert_eq!((1..=5).map(|i| w.hits(&format!("/no{i}.js"))).sum::<usize>(), 0);
        // A change is another request.
        p.eval("log.length = 0; document.getElementById('unknown').as = 'script'; 0");
        p.until("said()", "unknown load");
        p.eval("document.getElementById('unknown').href = '/other.js'; 0");
        p.until("said()", "unknown load,unknown load");
        assert_eq!((w.hits("/no1.js"), w.hits("/other.js")), (1, 1));
    });
}

#[test]
fn a_preload_waits_for_the_same_accept_header() {
    let w = world("", TOOLS);
    visit(&w, |p| {
        p.eval("link('a', { rel: 'preload', as: 'fetch', crossorigin: '', href: '/format' }); 0");
        p.until("said()", "a load");
        p.eval(
            "window.got = []; fetch('/format', { headers: { Accept: 'application/json' } }).then(r => r.text())
             .then(t => { got.push(t); return fetch('/format', { headers: { aCcEpT: '*/*' } }); })
             .then(r => r.text()).then(t => got.push(t)); 0",
        );
        p.until("got.join()", "json,default");
        assert_eq!(w.hits("/format"), 2);
    });
}

#[test]
fn the_real_request_gets_the_answer_once() {
    let w = world("", TOOLS);
    visit(&w, |p| {
        p.eval(
            "link('a', { rel: 'preload', as: 'script', href: '/a.js' }); link('b', { rel: 'preload', as: 'fetch', crossorigin: '', href: '/b.txt' });
             link('c', { rel: 'modulepreload', href: '/cm.js' }); link('d', { rel: 'preload', as: 'fetch', href: '/d.txt' });
             link('e', { rel: 'preload', as: 'style', href: '/e.css' }); 0",
        );
        p.until("said()", "a load,b load,c load,d load,e load");
        p.eval(
            "window.got = []; window.script = (src) => document.head.append(Object.assign(document.createElement('script'), { src }));
             script('/a.js'); fetch('/b.txt').then(r => r.text()).then(t => got.push(t)); import('http://a.test/cm.js').then(m => got.push(m.default));
             fetch('/d.txt').then(r => r.text()).then(t => got.push('d ' + t)); link('sheet', { rel: 'stylesheet', href: '/e.css' }); 0",
        );
        p.until("got.sort().join() + ' ' + window.ran + ' ' + log.includes('sheet load')", "d text,module,text 1 true");
        // That of `d` has cookies, which `fetch` would not send to others.
        assert_eq!(["/a.js", "/b.txt", "/cm.js", "/d.txt", "/e.css"].map(|f| w.hits(f)), [1, 1, 1, 2, 1]);
        p.eval("script('/a.js'); fetch('/b.txt').then(() => got.push('again')); 0");
        p.until("got.includes('again') + ' ' + window.ran", "true 2");
        assert_eq!((w.hits("/a.js"), w.hits("/b.txt")), (2, 2));
    });
}

/// Also if both are asked for at the same time, or the script was sent for on a guess.
#[test]
fn nothing_is_fetched_twice_at_once() {
    let w = world(
        "",
        &format!(
            "{TOOLS}<script src=/slow.js></script><link rel=preload as=script href=/g.js onload=\"log.push('g')\"><link rel=preload as=style href=/g.css onload=\"log.push('css')\">
             <link rel=stylesheet href=/g.css><script src=/g.js></script>"
        ),
    );
    visit(&w, |p| {
        p.until("said() + ' ' + window.ran", "css,g 2");
        assert_eq!((w.hits("/g.js"), w.hits("/g.css")), (1, 1));
        p.eval("link('now', { rel: 'preload', as: 'script', href: '/now.js' }); document.head.append(Object.assign(document.createElement('script'), { src: '/now.js' })); 0");
        p.until("log.includes('now load') + ' ' + window.ran", "true 3");
        assert_eq!(w.hits("/now.js"), 1);
    });
}

#[test]
fn integrity_is_looked_at() {
    let w = world("", TOOLS);
    visit(&w, |p| {
        p.eval("link('bad', { rel: 'preload', as: 'script', href: '/bad.js', integrity: 'sha256-AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA=' }); link('good', { rel: 'preload', as: 'script', href: '/good.js' }); 0");
        p.until("said()", "bad error,good load");
        // The answer that is here does not have what the script demands.
        p.eval("window.s = document.createElement('script'); s.integrity = 'sha256-AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA='; s.src = '/good.js'; s.onerror = () => log.push('refused'); document.head.append(s); 0");
        p.until("log.includes('refused') + ' ' + window.ran", "true undefined");
    });
}

#[test]
fn policies_hold_for_each_kind() {
    let w = world("content-security-policy: default-src 'none'; script-src 'nonce-n'\r\n", TOOLS);
    visit(&w, |p| {
        for (kind, file) in KINDS {
            p.eval(&format!("link('{kind}', {{ rel: 'preload', as: '{kind}', href: '/{file}' }}); 0"));
        }
        p.eval("link('module', { rel: 'modulepreload', href: '/m.js' }); link('own', { rel: 'preload', as: 'script', nonce: 'n', href: '/own.js' }); 0");
        p.until("said()", "fetch error,font error,image error,module error,own load,script error,style error,track error");
        p.linger();
        assert_eq!(*w.asked.lock().unwrap(), ["a.test/", "a.test/own.js"]);
        // What was allowed by its nonce is not there for a script without.
        p.eval("document.head.append(hear(Object.assign(document.createElement('script'), { id: 'bare', src: '/own.js' }))); 0");
        p.until("log.includes('bare error') + ' ' + window.ran", "true undefined");
        assert_eq!(w.hits("/own.js"), 1);
    });
}

#[test]
fn policies_hold_after_redirects_and_when_they_come_later() {
    let w = world("content-security-policy: script-src 'nonce-n' a.test\r\n", TOOLS);
    visit(&w, |p| {
        p.eval("link('away', { rel: 'preload', as: 'script', href: '/away.js' }); link('x', { rel: 'preload', as: 'image', href: '/x.svg' }); 0");
        p.until("said()", "away error,x load");
        assert_eq!((w.hits("/away.js"), w.hits("/there.js")), (1, 0));
        p.eval("document.head.append(Object.assign(document.createElement('meta'), { httpEquiv: 'content-security-policy', content: \"img-src 'none'\" }));
            window.i = new Image; i.onload = () => log.push('shown'); i.onerror = () => log.push('refused'); i.src = '/x.svg'; document.body.append(i); 0");
        p.linger();
        assert_eq!((p.eval("log.includes('shown')").as_str(), w.hits("/x.svg")), ("false", 1));
    });
}

/// A link for a module that a script waits for already: it is no reason to keep it for later.
#[test]
fn a_link_does_not_take_a_module_from_who_waits_for_it() {
    let w = world("", "<script type=module src=/root.js></script><script src=/slow.js></script><link rel=modulepreload href=/late.js><p>text");
    visit(&w, |p| p.until("window.said", "late"));
}
