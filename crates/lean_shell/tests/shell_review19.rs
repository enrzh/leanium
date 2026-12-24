//! An independent review of the scripts of the browser in a page, of documents that script opens, and of files.
#![allow(dead_code)]

use std::io::{Read, Write};
use std::net::{SocketAddr, TcpListener};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use lean_net::{AddressSpace, Client, ClientConfig, MemoryCookieJar};
use lean_shell::session::{
    Arrived, Cancel, Command, Mods, MouseKind, Navigation, PageSession, SessionOptions, Update,
};
use lean_shell::Viewport;

#[derive(Clone, Debug)]
struct Seen {
    method: String,
    /// `http://host/path`.
    url: String,
    headers: Vec<(String, String)>,
    body: String,
}

impl Seen {
    fn header(&self, name: &str) -> &str {
        self.headers.iter().find(|(k, _)| k == name).map_or("-", |(_, v)| v)
    }
}

/// Status, header lines, body.
type Reply = (u16, String, String);
type Handler = Arc<dyn Fn(&Seen) -> Reply + Send + Sync>;

fn html(headers: &str, body: &str) -> Reply {
    (200, format!("content-type: text/html\n{headers}"), format!("<!doctype html>{body}"))
}

fn open_to_all(kind: &str, body: &str) -> Reply {
    (200, format!("content-type: {kind}\naccess-control-allow-origin: *"), body.to_owned())
}

struct Server {
    addr: SocketAddr,
    log: Arc<Mutex<Vec<Seen>>>,
}

impl Server {
    fn start(handler: Handler, tls: Option<Arc<rustls::ServerConfig>>) -> Server {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let log = Arc::new(Mutex::new(Vec::new()));
        let seen = log.clone();
        std::thread::spawn(move || {
            for stream in listener.incoming().flatten() {
                let (handler, seen, tls) = (handler.clone(), seen.clone(), tls.clone());
                std::thread::spawn(move || match tls {
                    Some(tls) => {
                        let Ok(c) = rustls::ServerConnection::new(tls) else { return };
                        let mut stream = rustls::StreamOwned::new(c, stream);
                        answer(&mut stream, "https", &handler, &seen);
                        stream.conn.send_close_notify();
                        let _ = stream.flush();
                    }
                    None => answer(&mut { stream }, "http", &handler, &seen),
                });
            }
        });
        Server { addr, log }
    }

    fn take(&self) -> Vec<Seen> {
        std::mem::take(&mut self.log.lock().unwrap())
    }

    /// The requests so far, sorted.
    fn urls(&self) -> Vec<String> {
        let mut all: Vec<_> = self.take().iter().map(|r| format!("{} {}", r.method, r.url)).collect();
        all.sort();
        all
    }
}

fn answer(stream: &mut (impl Read + Write), scheme: &str, handler: &Handler, log: &Mutex<Vec<Seen>>) {
    let (mut buf, mut chunk) = (Vec::new(), [0u8; 2048]);
    let mut more = |buf: &mut Vec<u8>, stream: &mut dyn Read| match stream.read(&mut chunk) {
        Ok(0) | Err(_) => false,
        Ok(n) => {
            buf.extend_from_slice(&chunk[..n]);
            true
        }
    };
    let end = loop {
        if let Some(i) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
            break i + 4;
        }
        if !more(&mut buf, stream) || buf[0] == 0x16 {
            return;
        }
    };
    let head = String::from_utf8_lossy(&buf[..end]).into_owned();
    let mut lines = head.lines();
    let mut first = lines.next().unwrap_or("").split(' ').map(str::to_owned);
    let (method, path) = (first.next().unwrap_or_default(), first.next().unwrap_or_default());
    let headers = lines.filter_map(|l| l.split_once(':')).map(|(k, v)| (k.to_ascii_lowercase(), v.trim().to_owned()));
    let mut seen = Seen { method, url: String::new(), headers: headers.collect(), body: String::new() };
    seen.url = format!("{scheme}://{}{path}", seen.header("host"));
    let length: usize = seen.header("content-length").parse().unwrap_or(0);
    while buf.len() < end + length {
        if !more(&mut buf, stream) {
            return;
        }
    }
    seen.body = String::from_utf8_lossy(&buf[end..]).into_owned();
    log.lock().unwrap().push(seen.clone());
    let (status, extra, body) = handler(&seen);
    // What comes before a line of its own is said early.
    let extra = match extra.split_once("\n--\n") {
        Some((early, rest)) => {
            let early: String = early.lines().map(|l| format!("{l}\r\n")).collect();
            let _ = write!(stream, "HTTP/1.1 103 Early Hints\r\n{early}\r\n");
            let _ = stream.flush();
            std::thread::sleep(Duration::from_millis(200));
            rest.to_owned()
        }
        None => extra,
    };
    let extra: String = extra.trim().lines().map(|l| format!("{}\r\n", l.trim())).collect();
    let _ = write!(stream, "HTTP/1.1 {status} X\r\n{extra}Content-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len());
}

struct World {
    outside: Server,
    inside: Server,
    client: Arc<Client>,
    jar: Arc<MemoryCookieJar>,
}

fn world(handler: impl Fn(&Seen) -> Reply + Send + Sync + 'static) -> World {
    let handler: Handler = Arc::new(handler);
    let (outside, inside) = (Server::start(handler.clone(), None), Server::start(handler, None));
    let (out, within) = (outside.addr, inside.addr);
    let jar = Arc::new(MemoryCookieJar::new());
    let client = Arc::new(Client::new(ClientConfig {
        cache_budget_bytes: 0,
        cookie_jar: Some(jar.clone()),
        test_address_spaces: vec![(out, AddressSpace::Public)],
        test_resolver: Some(Arc::new(move |host, _| {
            host.ends_with(".test").then(|| vec![if host.contains("inside") { within } else { out }])
        })),
        ..ClientConfig::default()
    }));
    World { outside, inside, client, jar }
}

struct Page<'a> {
    s: PageSession<'a>,
    now: Instant,
    updates: Vec<Update>,
}

/// Opens a page and hands it over. What `f` returns is passed on.
fn visit<R>(client: &Arc<Client>, to: &Navigation, f: impl FnOnce(&mut Page) -> R) -> R {
    visit_with(client, to, SessionOptions::default(), f)
}

fn visit_with<R>(client: &Arc<Client>, to: &Navigation, mut options: SessionOptions, f: impl FnOnce(&mut Page) -> R) -> R {
    options.load.viewport = Viewport { width: 600.0, height: 400.0, device_pixel_ratio: 1.0 };
    let mut arrived = Arrived::fetch(client, to, options).unwrap();
    let s = PageSession::open(&mut arrived, None, None, true, &Cancel::default()).unwrap();
    let mut page = Page { s, now: Instant::now(), updates: Vec::new() };
    page.settle();
    let out = f(&mut page);
    page.s.close();
    out
}

impl Page<'_> {
    /// Runs the page until nothing is under way and no timer is near.
    fn settle(&mut self) {
        let end = Instant::now() + Duration::from_secs(10);
        loop {
            self.now = self.now.max(Instant::now());
            let near = self.now + Duration::from_millis(100);
            match self.s.wake_at(self.now) {
                Some(t) if t <= self.now => self.s.run(self.now),
                Some(t) if t <= near || self.s.is_fetching() => std::thread::sleep(Duration::from_millis(1)),
                _ => break,
            }
            self.s.refresh();
            assert!(Instant::now() < end, "the page does not come to rest");
        }
        self.s.refresh();
        self.updates.extend(self.s.take_updates());
    }

    fn eval(&mut self, js: &str) -> String {
        self.s.command(Command::Eval(js.into()), self.now);
        self.settle();
        let at = self.updates.iter().rposition(|u| matches!(u, Update::Evaluated(_))).unwrap();
        let Update::Evaluated(result) = self.updates.remove(at) else { unreachable!() };
        result.unwrap_or_else(|e| panic!("{js}: {e}"))
    }

    fn click(&mut self, id: &str) {
        let js = format!("(()=>{{const r={id}.getBoundingClientRect();return (r.x+r.width/2)+' '+(r.y+r.height/2)}})()");
        let at: Vec<f32> = self.eval(&js).split(' ').map(|v| v.parse().unwrap()).collect();
        for kind in [MouseKind::Move, MouseKind::Down(0), MouseKind::Up(0)] {
            self.s.command(Command::Mouse { kind, point: (at[0], at[1]), mods: Mods::default() }, self.now);
        }
        self.settle();
    }

    /// Where the page wants to go.
    fn leaves(&mut self) -> Option<Navigation> {
        self.updates.drain(..).find_map(|u| match u {
            Update::Navigate { to, .. } => Some(to),
            _ => None,
        })
    }

    fn warned(&self, of: &str) -> bool {
        self.s.security().warnings().iter().any(|w| w.contains(of))
    }
}

/// `https://a.test`, and a plain server for all other names.
fn secure_world(handler: impl Fn(&Seen) -> Reply + Send + Sync + 'static) -> (Arc<Client>, Server, Server) {
    let handler: Handler = Arc::new(handler);
    let key = rcgen::generate_simple_self_signed(vec!["a.test".to_owned()]).unwrap();
    let cert = key.cert.der().clone();
    let private = rustls::pki_types::PrivatePkcs8KeyDer::from(key.signing_key.serialize_der());
    #[allow(deprecated)]
    let provider = Arc::new(rustls::crypto::ring::default_provider());
    let tls = rustls::ServerConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()
        .unwrap()
        .with_no_client_auth()
        .with_single_cert(vec![cert.clone()], private.into())
        .unwrap();
    let (secure, plain) = (Server::start(handler.clone(), Some(Arc::new(tls))), Server::start(handler, None));
    let (s, p) = (secure.addr, plain.addr);
    let client = Arc::new(Client::new(ClientConfig {
        cache_budget_bytes: 0,
        test_root_certs: vec![cert.to_vec()],
        test_resolver: Some(Arc::new(move |host, _| Some(vec![if host == "a.test" { s } else { p }]))),
        ..ClientConfig::default()
    }));
    (client, secure, plain)
}

/// Writes down the messages that a page gets.
const HEAR: &str = "<script>const heard = []; onmessage = e => heard.push(e.origin + ' ' + e.data)</script>";

/// What a frame sends to the page around it.
fn tells(what: &str) -> String {
    format!("<script>const tell = (t) => top.postMessage(t, '*'); {what}</script>")
}

impl Page<'_> {
    /// Asks until the answer is `want`, as frames have threads of their own.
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

    fn hears(&mut self, want: &str) {
        self.until("heard.sort().join('; ')", want);
    }

    /// Gives frames the time to do what they should not.
    fn linger(&mut self) {
        for _ in 0..30 {
            std::thread::sleep(Duration::from_millis(10));
            self.settle();
        }
    }
}


/// A page at `a.test` with `headers` and `body`, and what others answer.
fn framing(headers: &'static str, body: &str, rest: impl Fn(&Seen) -> Reply + Send + Sync + 'static) -> World {
    let page = format!("{HEAR}{body}");
    world(move |r| match r.url.as_str() {
        "http://a.test/" => html(headers, &page),
        _ => rest(r),
    })
}

fn at(client: &Arc<Client>, f: impl FnOnce(&mut Page)) {
    visit(client, &Navigation::to("http://a.test/"), f);
}

/// Script of the page that the bridge calls into sees no function of it, and
/// nothing that the page can find makes the browser do what the page may not.
#[test]
fn the_way_to_the_host_stays_hidden() {
    let w = framing("", "<form id=f><input id=i value=text><input type=file id=u name=u></form><a id=k href=/k>k</a><div id=d></div><iframe id=e></iframe>", |_| html("", "x"));
    at(&w.client, |p| {
        let got = p.eval(r#"(function main() {
            // Functions of the test itself are no find.
            const found = new Set(), source = main.toString(), own = { has: (f) => typeof f === 'function' && (f === main || source.includes(f.toString())) };
            const look = () => {
                try { let c = look.caller; for (let n = 0; c && n < 30; n++) { found.add('caller ' + c.name); c = c.caller; } } catch {}
                const e = new Error();
                for (const s of e.stack ?? []) if (typeof s === 'object') {
                    const g = s.getFunction?.(), t = s.getThis?.();
                    if (g && !own.has(g)) found.add('function ' + g.name + ' ' + g);
                    if (typeof t === 'function') found.add('this ' + t.name);
                }
            };
            Error.prepareStackTrace = (e, sites) => sites;
            const text = { toString() { look(); return '#x' } };
            const num = { valueOf() { look(); return 1 } };
            const T = (f) => { try { f() } catch (e) { look(); if (Array.isArray(e.stack)) for (const s of e.stack) { const g = s.getFunction(); if (g && !own.has(g)) found.add('thrown ' + g.name) } } };
            for (const k of ['type', 'mode', 'name', 'state', 'bubbles', 'then', '0', '1', 'fragment'])
                Object.defineProperty(Object.prototype, k, { __proto__: null, configurable: true, get() { look(); return undefined }, set(v) { look(); if (typeof v === 'function' && /tellHost/.test(v.name)) found.add('set'); Object.defineProperty(this, k, { __proto__: null, value: v, writable: true, configurable: true, enumerable: true }) } });
            T(() => { location.href = text }); T(() => { location.hash = text }); T(() => location.assign(text)); T(() => location.replace(Symbol()));
            T(() => i.setSelectionRange(num, num)); T(() => i.setRangeText(text, num, num)); T(() => i.select());
            T(() => history.pushState({ get a() { look(); return 1 } }, text, text)); T(() => history.go(num)); T(() => history.replaceState(() => 1, '', ''));
            T(() => d.attachShadow({ get mode() { look(); return 'closed' } })); T(() => f.requestSubmit(d)); T(() => f.reset());
            T(() => EventTarget.prototype.dispatchEvent.call(new Proxy(d, {}), new Event('click')));
            T(() => HTMLElement.prototype.click.call({ get disabled() { look(); return false }, localName: 'input', type: 'x' }));
            T(() => { localStorage[text] = text }); T(() => localStorage.setItem(text, { toString() { look(); throw new Error('no') } })); T(() => sessionStorage.clear());
            for (const n of Object.getOwnPropertyNames(window)) {
                const v = Object.getOwnPropertyDescriptor(window, n).value;
                if (!v || typeof v !== 'object' || typeof v.travel !== 'function') continue;
               
                for (const m of Object.keys(v)) for (const a of [[], [text, text], ['http://c.test/', 9, true], [d, d]]) T(() => v[m](...a));
            }
            for (const k of ['type', 'mode', 'name', 'state', 'bubbles', 'then', '0', '1', 'fragment']) delete Object.prototype[k];
            return [...found].join('; ');
        })()"#);
        assert_eq!(got, "");
        p.linger();
        assert!(!p.updates.iter().any(|u| matches!(u, Update::SameDocument { url, .. } if !url.starts_with("http://a.test/"))), "{:?}", p.updates);
        assert!(!p.updates.iter().any(|u| matches!(u, Update::Files { .. } | Update::Navigate { new_tab: true, .. })), "{:?}", p.updates);
    });
}

/// Methods of the bridge on things they are not for.
#[test]
fn borrowed_methods_do_no_harm() {
    let w = framing("", "<div id=d>x</div><iframe id=e src=/f></iframe><input type=file id=u>", |_| html("", "<a id=a href=/in>a</a><form id=g action=/form><input type=file id=v></form>"));
    at(&w.client, |p| {
        p.until("e.contentDocument.URL.endsWith('/f') + e.contentDocument.readyState", "truecomplete");
        p.eval("var P = HTMLFormElement.prototype;
            for (const x of [d, document, window, 'x', 1, null, undefined, {}, d.firstChild, e.contentDocument, e.contentWindow, e.contentDocument.getElementById('g')])
                for (const f of [() => P.submit.call(x), () => P.reset.call(x), () => P.requestSubmit.call(x), () => P.requestSubmit.call(e.contentDocument.getElementById('g'), x),
                    () => EventTarget.prototype.dispatchEvent.call(x, new Event('click')), () => HTMLElement.prototype.click.call(x),
                    () => HTMLInputElement.prototype.setSelectionRange.call(x, 0, 1)]) try { f() } catch {}
            0");
        // The form of the frame has led it on.
        p.until("e.contentDocument.URL.includes('/form') + ' ' + !!e.contentDocument.getElementById('v')", "true true");
        p.eval("u.click(); e.contentDocument.getElementById('v').click(); 0");
        p.linger();
        assert_eq!(p.eval("document.getElementById('d').textContent"), "x");
        assert!(!p.updates.iter().any(|u| matches!(u, Update::Files { .. })), "nobody has clicked");
    });
}

/// A page without an origin has an empty frame open it, and so gets the URL of
/// that. It may still not lead to files of the user.
#[test]
fn an_opened_page_leads_to_no_file() {
    let w = framing("content-security-policy: sandbox allow-scripts", "<iframe id=e></iframe>", |_| html("", "x"));
    let file = std::env::temp_dir().join("leanium-review19/secret.html");
    std::fs::create_dir_all(file.parent().unwrap()).unwrap();
    std::fs::write(&file, "secret").unwrap();
    let to = format!("file://{}", file.display());
    for open in ["", "try { frames[0].eval('parent.document.open(); parent.document.write(\"new\"); parent.document.close()') } catch (e) { document.title = e.name }"] {
        let next = visit(&w.client, &Navigation::to("http://a.test/"), |p| {
            p.eval(&format!("{open}; 0"));
            p.linger();
            println!("{open:.20}: {} {} {}", p.s.url().to_owned(), p.eval("document.URL + ' ' + document.title"), p.eval("document.body.textContent"));
            p.eval(&format!("setTimeout(() => {{ location.href = '{to}' }}, 1); 0"));
            p.linger();
            p.leaves()
        });
        let Some(next) = next else { continue };
        println!("{:?}", next.initiator.as_ref().map(|i| i.url.to_string()));
        assert!(Arrived::fetch(&w.client, &next, SessionOptions::default()).is_err(), "{open}: a web page has opened {to}");
    }
}

/// A server that answers with `head` and then goes on for ever, slowly.
fn endless(head: &'static str) -> (SocketAddr, Arc<Mutex<bool>>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    let ended = Arc::new(Mutex::new(false));
    let theirs = ended.clone();
    std::thread::spawn(move || {
        let (mut s, _) = listener.accept().unwrap();
        let _ = s.read(&mut [0; 4096]);
        let _ = write!(s, "HTTP/1.1 {head}\r\n\r\n");
        let end = Instant::now() + Duration::from_secs(15);
        while Instant::now() < end && s.write_all(&[b' '; 1000]).is_ok() {
            std::thread::sleep(Duration::from_millis(5));
        }
        *theirs.lock().unwrap() = Instant::now() < end;
    });
    (addr, ended)
}

fn time_of(head: &'static str) -> Duration {
    let (addr, _) = endless(head);
    let mut options = SessionOptions::default();
    options.load.overall_deadline = Duration::from_secs(2);
    let start = Instant::now();
    let client = Arc::new(Client::new(Default::default()));
    let page = Arrived::fetch(&client, &Navigation::to(format!("http://{addr}/")), options);
    println!("{:?}", page.as_ref().err());
    if let Ok(mut page) = page {
        if let Some(mut s) = PageSession::open(&mut page, None, None, true, &Cancel::default()) {
            while s.is_fetching() && start.elapsed() < Duration::from_secs(14) {
                s.run(Instant::now());
                std::thread::sleep(Duration::from_millis(5));
            }
            s.close();
        }
    }
    start.elapsed()
}

#[test]
fn a_page_without_end_ends() {
    let took = time_of("200 OK\r\nContent-Type: text/html\r\nConnection: close");
    println!("{took:?}");
    assert!(took < Duration::from_secs(8), "{took:?}");
}

#[test]
fn a_redirect_without_end_ends() {
    let took = time_of("302 Found\r\nLocation: http://127.0.0.1:1/\r\nConnection: close");
    println!("{took:?}");
    assert!(took < Duration::from_secs(8), "{took:?}");
}

/// Elements that open the document again while it is written.
#[test]
fn opening_within_writing_ends() {
    let w = framing("", "<iframe id=e src=/f></iframe>", |_| html("", "x"));
    at(&w.client, |p| {
        p.until("e.contentDocument.URL.endsWith('/f') + e.contentDocument.readyState", "truecomplete");
        p.eval("var n = 0, why = ''; var go = (d) => { n++; try { d.open(); d.write('<x-a>a</x-a><script>top.n++; document.open(); document.write(1)</' + 'script>'); d.close() } catch (e) { why = e.name } };
            for (const w of [e.contentWindow, window]) w.customElements.define('x-a', class extends w.HTMLElement { constructor() { super(); if (n < 1e5) go(document) } connectedCallback() { go(e.contentDocument ?? document) } });
            var E = e; 0");
        p.eval("go(e.contentDocument); 0");
        p.linger();
        p.eval("go(document); 0");
        p.settle();
        println!("{} {}", p.eval("n"), p.eval("why"));
        assert_eq!(p.eval("1 + 1"), "2");
    });
}

/// Documents of frames that are gone can be opened, to no effect on others.
#[test]
fn documents_that_are_gone_stay_gone() {
    let w = framing("", "<p id=mark>mark</p><iframe id=e src=/f></iframe><iframe id=g></iframe>", |_| html("", "x<script>window.s = 1</script>"));
    at(&w.client, |p| {
        p.until("e.contentDocument.URL.endsWith('/f') + e.contentDocument.readyState", "truecomplete");
        p.eval("var ran = 0, ds = [e, g].map(f => f.contentDocument), ws = [e, g].map(f => f.contentWindow); e.remove(); g.remove();
            for (const d of ds) for (const f of [() => d.open(), () => d.write('<script>top.ran++; parent.ran++</' + 'script><img src=/pic><iframe src=/late></iframe>'), () => d.close(), () => d.body.append('x')]) try { f() } catch {}
            for (const w of ws) for (const f of [() => w.localStorage.setItem('gone', 1), () => { w.location = '/away' }, () => w.history.pushState(1, '', '/z'), () => w.eval('document.open()')]) try { f() } catch {} 0");
        w.outside.take();
        p.linger();
        assert_eq!(p.eval("mark.textContent + ran + location.href"), "mark0http://a.test/");
        assert_eq!(w.outside.urls(), [] as [String; 0]);
        assert!(p.leaves().is_none());
    });
    // One frame that removes itself while it writes.
    let w = framing("", "<p id=mark>mark</p><iframe id=e src=/f></iframe>", |_| html("", "x"));
    at(&w.client, |p| {
        p.until("e.contentDocument.URL.endsWith('/f') + e.contentDocument.readyState", "truecomplete");
        p.eval("var d = e.contentDocument; d.open(); d.write('a<script>parent.e.remove(); document.write(\"<b>later</b><script>top.mark.textContent = 1</\" + \"script>\"); document.close()</' + 'script>b<script>top.mark.textContent = 2</' + 'script>'); 0");
        p.linger();
        println!("after: {}", p.eval("mark.textContent"));
        assert_eq!(p.eval("document.querySelectorAll('b').length + document.URL"), "0http://a.test/");
    });
}

/// Files of the user go only where the user has chosen them, and what the page
/// takes back is not sent.
fn chosen(act: &str) -> String {
    let w = framing("", "<form id=f method=post enctype=multipart/form-data action=/post><input type=file id=u name=u style='display:block;width:90px;height:30px'></form>", |_| html("", "x"));
    // Tests at the same time must not change each other's file.
    static CALLS: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
    let call = CALLS.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let file = std::env::temp_dir().join(format!("leanium-review19/{call}/chosen.txt"));
    std::fs::create_dir_all(file.parent().unwrap()).unwrap();
    std::fs::write(&file, "what the user has").unwrap();
    let to = visit(&w.client, &Navigation::to("http://a.test/"), |p| {
        p.click("u");
        let ask = p.updates.iter().find_map(|u| match u { Update::Files { ask, .. } => Some(*ask), _ => None }).expect("asked");
        // Another number is nobody's.
        p.s.command(Command::Files { ask: ask + 1000, paths: vec!["/etc/passwd".into()] }, p.now);
        p.s.command(Command::Files { ask, paths: vec![file.clone()] }, p.now);
        p.s.command(Command::Files { ask, paths: vec!["/etc/passwd".into()] }, p.now);
        p.settle();
        let seen = p.eval("[u.value, u.files.length, u.getAttribute('value'), u.outerHTML, new FormData(f).get('u')].join()");
        println!("seen {seen}");
        assert!(!seen.contains("leanium-review19"), "{seen}");
        println!("{}", p.eval(&format!("(() => {{ try {{ {act} }} catch (e) {{ return e.name }} return 'done ' + u.value }})()")));
        p.eval("f.submit(); 0");
        p.leaves().expect("sent")
    });
    w.outside.take();
    Arrived::fetch(&w.client, &to, SessionOptions::default()).unwrap();
    let sent = w.outside.take().remove(0).body;
    assert!(!sent.contains("root:") && !sent.contains("leanium-review19"));
    sent
}

#[test]
fn a_chosen_file_is_sent() {
    assert!(chosen("").contains("what the user has"));
    let sent = chosen("u.setAttribute('value', '/etc/passwd'); u.value = '/etc/passwd'");
    assert!(sent.contains("what the user has") && !sent.contains("passwd"), "{sent}");
}

#[test]
fn a_file_that_was_taken_back_is_not_sent() {
    let sent = chosen("u.value = ''");
    assert!(!sent.contains("what the user has"), "{sent}");
}

/// What the form sends is what script sees in the control.
#[test]
fn a_form_sends_the_files_that_script_has_put_there() {
    for act in ["f.reset()", "u.value = ''; u.type = 'text'; u.type = 'file'"] {
        let sent = chosen(act);
        assert!(!sent.contains("what the user has") && sent.contains("filename=\"\""), "{act}: {sent}");
    }
    let sent = chosen("const d = new DataTransfer(); d.items.add(new File(['made'], 'a\"\\r\\nb/../c', { type: 'text/x-own' })); d.items.add(u.files[0]); u.multiple = true; u.files = d.files");
    assert!(sent.contains("Content-Type: text/x-own\r\n\r\nmade\r\n") && sent.contains("what the user has"), "{sent}");
    assert!(sent.contains("filename=\"a%22%0D%0Ab/../c\"") && sent.contains("filename=\"chosen.txt\""), "{sent}");
}

/// Also in an empty frame that has no session yet.
#[test]
fn an_empty_frame_sends_the_files_that_script_has_put_there() {
    let w = framing("", "<iframe id=e></iframe>", |_| html("", "x"));
    at(&w.client, |p| {
        p.until("document.readyState", "complete");
        w.outside.take();
        p.eval("{ const d = e.contentDocument, W = e.contentWindow;
            d.body.innerHTML = '<form method=post enctype=multipart/form-data action=/post><input type=file name=u></form>';
            const t = new W.DataTransfer(); t.items.add(new W.File(['made'], 'n.txt', { type: 'text/plain' }));
            d.querySelector('input').files = t.files; d.forms[0].submit() } 0");
        p.until("e.contentDocument.URL.endsWith('/post')", "true");
    });
    let sent = w.outside.take();
    let sent: Vec<_> = sent.iter().filter(|r| r.method == "POST").collect();
    assert_eq!(sent.len(), 1);
    assert!(sent[0].body.contains("filename=\"n.txt\"\r\nContent-Type: text/plain\r\n\r\nmade\r\n"), "{}", sent[0].body);
}

/// A file is the one that was chosen, or it is not read and not sent.
#[test]
fn a_file_that_has_changed_is_nobodys() {
    let dir = std::env::temp_dir().join(format!("leanium-changed-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let file = dir.join("secret-place.txt");
    let form = "<form id=f method=post enctype=multipart/form-data action=/post><input type=file id=u name=u style='display:block;width:90px;height:30px'></form>";
    let w = framing("", &format!("{form}<iframe id=e src=/f></iframe>"), move |_| html("", form));
    let read = |p: &mut Page, what: &str| {
        p.eval(&format!("var out = ''; {what}.text().then(t => out = 'read ' + t, e => out = e.name); 0"));
        p.until("out !== ''", "true");
        p.eval("out")
    };
    let to = visit(&w.client, &Navigation::to("http://a.test/"), |p| {
        p.until("e.contentDocument.URL.endsWith('/f') + e.contentDocument.readyState", "truecomplete");
        let choose = |p: &mut Page| {
            p.updates.clear();
            p.click("u");
            let ask = p.updates.iter().find_map(|u| match u { Update::Files { ask, .. } => Some(*ask), _ => None }).expect("asked");
            p.s.command(Command::Files { ask, paths: vec![file.clone()] }, p.now);
            p.settle();
        };
        std::fs::write(&file, "first text").unwrap();
        choose(p);
        assert_eq!(p.eval("var a = u.files[0]; [a.name, a.size, a.type, u.value, a.lastModified > 1e12].join()"), "secret-place.txt,10,text/plain,C:\\fakepath\\secret-place.txt,true");
        assert_eq!(read(p, "a.slice(6)"), "read text");
        // Another window of the origin gets the bytes as they are now.
        p.eval("var got; e.contentWindow.onmessage = (m) => got = m.data; e.contentWindow.postMessage(u.files[0], '*'); 0");
        p.until("!!got", "true");
        p.eval("var other = e.contentDocument.getElementById('u'); { const d = new e.contentWindow.DataTransfer(); d.items.add(got); other.files = d.files } 0");
        assert_eq!(read(p, "other.files[0]"), "read first text");
        // Taken back, and still in the hands of script.
        p.eval("u.value = ''; 0");
        assert_eq!((p.eval("u.files.length + u.value"), read(p, "a")), ("0".into(), "read first text".into()));
        std::fs::write(&file, "second, longer text").unwrap();
        assert_eq!(read(p, "a"), "NotReadableError");
        assert_eq!(read(p, "other.files[0]"), "read first text");
        // Chosen again, it is another one, and changes before it is sent.
        choose(p);
        assert_eq!((read(p, "u.files[0]"), read(p, "a")), ("read second, longer text".into(), "NotReadableError".into()));
        assert_eq!(p.eval("[document.documentElement.outerHTML, JSON.stringify(u.files), u.files[0].webkitRelativePath].join().includes('leanium-changed')"), "false");
        std::fs::write(&file, "third text").unwrap();
        p.eval("f.submit(); 0");
        p.leaves().expect("sent")
    });
    w.outside.take();
    let sent = Arrived::fetch(&w.client, &to, SessionOptions::default());
    assert!(w.outside.take().iter().all(|r| !r.body.contains("text")));
    assert!(sent.is_err());
    std::fs::remove_dir_all(&dir).unwrap();
}

/// Script that gets hold of the key to the constructors of the browser can claim
/// any number for a file. The host knows whose it is.
#[test]
fn guessed_numbers_of_files_are_nobodys() {
    // `tries()` reads whatever has a small number and is as long as the file.
    const EVIL: &str = "<script>
        const own = Array.prototype[Symbol.iterator], seen = new Set();
        Array.prototype[Symbol.iterator] = function () { seen.add(this[0]); return own.call(this) };
        for (const t of ['canvas', 'video', 'form', 'table']) document.createElement(t);
        document.timeline.currentTime; new DocumentTimeline(); document.body?.animate({}, 1).effect.getTiming();
        Array.prototype[Symbol.iterator] = own;
        const claim = (k, id) => new Blob(k, { file: [id, 0, 17], type: '' });
        const key = [...seen].find(k => { try { return typeof k === 'object' && !Array.isArray(k) && claim(k, 1).size === 17 } catch {} });
        const tries = async () => {
            if (key === undefined) return 'no key';
            const got = [];
            for (let id = 0; id < 300; id++) await claim(key, id).text().then(t => got.push(t), () => {});
            return 'got ' + got.filter(t => t.includes('user')).length;
        };
        onmessage = async e => e.source.postMessage(name + ': ' + await tries(), '*')</script>";
    let dir = std::env::temp_dir().join(format!("leanium-guessed-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let file = dir.join("mine.txt");
    std::fs::write(&file, "what the user has").unwrap();
    let inner = EVIL.replace('&', "&amp;").replace('"', "&quot;");
    let page = format!(
        "<input type=file id=u style='display:block;width:90px;height:30px'><iframe name=own src=/evil></iframe><iframe name=foreign src=http://b.test/evil></iframe>
        <iframe name=boxed sandbox=allow-scripts src=/evil></iframe><iframe name=doc sandbox=allow-scripts srcdoc=\"{inner}\"></iframe>
        <script>const heard = []; onmessage = e => heard.push(e.data)</script>"
    );
    let w = framing("", &page, |_| html("", EVIL));
    let answer = |p: &mut Page| {
        p.eval("var out = ''; tries().then(t => out = t, e => out = e.name); 0");
        p.until("out !== ''", "true");
        p.eval("out")
    };
    visit(&w.client, &Navigation::to("http://a.test/"), |p| {
        p.until("document.readyState", "complete");
        p.click("u");
        let ask = p.updates.iter().find_map(|u| match u { Update::Files { ask, .. } => Some(*ask), _ => None }).expect("asked");
        p.s.command(Command::Files { ask, paths: vec![file.clone()] }, p.now);
        p.settle();
        assert_eq!(p.eval("u.files[0].size"), "17");
        p.eval("for (let i = 0; i < 4; i++) frames[i].postMessage('', '*'); 0");
        p.until("heard.length", "4");
        let heard = p.eval("heard.sort().join()");
        // Without the key there is nothing to try; `Lent` has a test of its own.
        if !heard.contains("no key") {
            assert_eq!(heard, "http://a.test own: got 1,http://b.test foreign: got 0,null boxed: got 0,null doc: got 0");
        }
        // Other tabs, also of the same origin, while this one has the file.
        for url in ["http://a.test/evil", "http://b.test/evil"] {
            let got = visit(&w.client, &Navigation::to(url), answer);
            assert!(["got 0", "no key"].contains(&got.as_str()), "{url}: {got}");
        }
    });
    let got = visit(&w.client, &Navigation::to("http://a.test/evil"), answer);
    assert!(["got 0", "no key"].contains(&got.as_str()), "the document is gone: {got}");
    std::fs::remove_dir_all(&dir).unwrap();
}

/// What is written into a frame of a secure page is as secure.
#[test]
fn written_documents_of_secure_pages_are_secure() {
    let (client, web, plain) = secure_world(|r| match r.url.as_str() {
        "https://a.test/" => html("", "<iframe id=e src=/f></iframe><script>const go = (d) => { d.open(); d.write('<img src=http://b.test/pic><script src=http://b.test/s.js></' + 'script><link rel=stylesheet href=http://b.test/c.css><iframe src=http://b.test/in></iframe><script>const t = parent; fetch(\"http://b.test/x\").catch(() => 0)</' + 'script>'); d.close() }</script>"),
        _ => html("", "x"),
    });
    visit(&client, &Navigation::to("https://a.test/"), |p| {
        p.until("e.contentDocument.URL.endsWith('/f') + e.contentDocument.readyState", "truecomplete");
        p.eval("go(e.contentDocument); 0");
        p.linger();
        p.eval("go(document); 0");
        p.linger();
    });
    let _ = web;
    let asked = plain.urls();
    assert!(asked.iter().all(|u| u.ends_with("/pic")), "{asked:?}");
}
