//! Third review: who asks, what the bridge gives away, and what has to go on as
//! before. The helpers are those of `frames_review2.rs`.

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
    #[allow(dead_code)] // For `{:?}`.
    method: String,
    /// `http://host/path`.
    url: String,
    headers: Vec<(String, String)>,
    #[allow(dead_code)] // For `{:?}`.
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
    client: Arc<Client>,
    jar: Arc<MemoryCookieJar>,
}

fn world(handler: impl Fn(&Seen) -> Reply + Send + Sync + 'static) -> World {
    let handler: Handler = Arc::new(handler);
    let outside = Server::start(handler, None);
    let out = outside.addr;
    let jar = Arc::new(MemoryCookieJar::new());
    let client = Arc::new(Client::new(ClientConfig {
        cache_budget_bytes: 0,
        cookie_jar: Some(jar.clone()),
        test_address_spaces: vec![(out, AddressSpace::Public)],
        test_resolver: Some(Arc::new(move |_, _| {
            Some(vec![out])
        })),
        ..ClientConfig::default()
    }));
    World { outside, client, jar }
}

struct Page<'a> {
    s: PageSession<'a>,
    now: Instant,
    updates: Vec<Update>,
}

fn visit_with<R>(client: &Arc<Client>, to: &Navigation, mut options: SessionOptions, f: impl FnOnce(&mut Page) -> R) -> R {
    options.load.viewport = Viewport { width: 600.0, height: 400.0, device_pixel_ratio: 1.0 };
    let mut arrived = Arrived::fetch(client, to, options).unwrap();
    let s = PageSession::open(&mut arrived, None, None, true, &Cancel::default()).unwrap();
    let mut page = Page { s, now: Instant::now(), updates: Vec::new() };
    page.settle();
    f(&mut page)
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

    /// Where the page wants to go.
    fn leaves(&mut self) -> Option<Navigation> {
        self.updates.drain(..).find_map(|u| match u {
            Update::Navigate { to, .. } => Some(to),
            _ => None,
        })
    }

}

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


/// The same with the cookies of the profile in reach of script, as in a window.
fn open<R>(w: &World, url: &str, f: impl FnOnce(&mut Page) -> R) -> R {
    let options = SessionOptions { script_cookies: Some(w.jar.clone()), ..SessionOptions::default() };
    visit_with(&w.client, &Navigation::to(url), options, f)
}

fn path(r: &Seen) -> String {
    r.url.splitn(4, '/').nth(3).unwrap_or("").to_owned()
}

// ----- who asks -----

const BOXED: &str = "sandbox='allow-scripts allow-same-origin'";

/// What script of a guest beside another frame gets done. `ASSIGN` in `how` is
/// a function of the page that no script of the guest is in, `HIDE` calls one
/// with nothing but built-in functions in between.
fn guest_does<R>(sandbox: &str, how: &str, f: impl FnOnce(&mut Page, &World) -> R) -> R {
    let script = tells(
        "const ASSIGN = top.location.assign.bind(top.location, 'http://c.test/away');
         const HIDE = (f, n) => { for (let i = 0; i < n; i++) f = Array.prototype.forEach.bind([0], f); return f };
         onmessage = e => { try { eval(e.data) } catch (x) {} tell('done') }; tell('in')",
    );
    let w = framing("", &format!("<iframe id=g {sandbox} src=/in></iframe>"), move |_| html("", &format!("<body>{script}")));
    open(&w, "http://a.test/", |p| {
        p.hears("http://a.test in");
        p.updates.clear();
        p.eval(&format!("g.contentWindow.postMessage({how:?}); 0"));
        p.until("heard.filter(h => h.endsWith('done')).length", "1");
        // Pictures come, for all that waits for them.
        for _ in 0..5 {
            p.s.animate();
            p.linger();
        }
        f(p, &w)
    })
}

/// Whether the page is led away: by a guest that may, and by a sandboxed one.
fn leads(how: &str) -> (bool, bool) {
    let run = |sandbox| guest_does(sandbox, how, |p, _| p.leaves().is_some());
    (run(""), run(BOXED))
}

/// All ways must work for a guest that may, or they prove nothing.
fn only_who_may(ways: &[&str]) {
    let got: Vec<_> = ways.iter().map(|how| (leads(how), *how)).filter(|(got, _)| *got != (true, false)).collect();
    assert!(got.is_empty(), "(free, sandboxed) leads: {got:#?}");
}

#[test]
fn calls_through_other_functions() {
    only_who_may(&[
        "ASSIGN()",
        "Reflect.apply(top.location.assign, top.location, ['http://c.test/away'])",
        "top.Reflect.apply(top.location.assign, top.location, ['http://c.test/away'])",
        "Object.defineProperty({}, 'x', { get: ASSIGN }).x",
        "new Proxy({}, { get: ASSIGN }).x",
        "new top.Proxy({}, { get: ASSIGN }).x",
        "[0].forEach(ASSIGN)",
        "`${{ toString: ASSIGN }}`",
        "top.Error.prepareStackTrace = () => 0; top.Error.stackTraceLimit = 0; Error.stackTraceLimit = 0; ASSIGN()",
        "const deep = n => n ? deep(n - 1) : ASSIGN(); deep(2000)",
    ]);
}

#[test]
fn calls_that_come_later() {
    only_who_may(&[
        "setTimeout(ASSIGN, 0)",
        "top.setTimeout(ASSIGN, 0)",
        "top.queueMicrotask(ASSIGN)",
        "Promise.resolve().then(ASSIGN)",
        "top.Promise.resolve().then(ASSIGN)",
        "top.addEventListener('x', ASSIGN); top.dispatchEvent(new top.Event('x'))",
        "top.addEventListener('x', ASSIGN); top.setTimeout(top.dispatchEvent.bind(top, new top.Event('x')))",
        "top.document.body.onclick = ASSIGN; top.document.body.click()",
        "top.requestAnimationFrame(ASSIGN)",
        "top.requestIdleCallback(ASSIGN)",
    ]);
}

#[test]
fn calls_of_observers_and_elements() {
    only_who_may(&[
        "new MutationObserver(ASSIGN).observe(document.body, { attributes: true }); document.body.id = 'x'",
        "const c = new top.Function('return class extends HTMLElement {}')(); c.prototype.connectedCallback = ASSIGN;
         top.customElements.define('x-y', c); top.document.body.append(top.document.createElement('x-y'))",
    ]);
}

/// The observers of the page call for the guest that has made them.
#[test]
#[ignore = "review3: a bound function as callback of an observer of the page leads as the page"]
fn calls_of_observers_of_the_page() {
    only_who_may(&[
        "new top.MutationObserver(ASSIGN).observe(top.document.body, { attributes: true }); top.document.body.id = 'x'",
        "new top.MutationObserver(ASSIGN).observe(top.document.body, { attributes: true }); top.setTimeout(top.document.body.setAttribute.bind(top.document.body, 'id', 'x'))",
        "new top.ResizeObserver(ASSIGN).observe(top.document.body)",
        "new top.IntersectionObserver(ASSIGN).observe(top.document.body)",
    ]);
}

/// The same with the functions of the prelude, which are script.
#[test]
fn many_functions_of_the_prelude_in_between() {
    only_who_may(&["top.setTimeout(() => { let f = ASSIGN; for (let i = 0; i < 100; i++) f = URLSearchParams.prototype.forEach.bind(new URLSearchParams('a=1'), f); f() }, 0)"]);
}

/// Where that ends: script that a guest has the page itself run is the page's,
/// as in other browsers.
#[test]
fn script_that_the_page_runs_for_a_guest() {
    assert_eq!(leads("top.setTimeout(\"location = 'http://c.test/away'\")"), (true, true));
    let script = "const s = top.document.createElement('script'); s.text = \"location = 'http://c.test/away'\"; top.document.body.append(s)";
    assert_eq!(leads(script), (true, true));
}

/// A task of the page runs a function of the guest. What that leaves for later
/// is still the guest's.
#[test]
fn promises_in_a_task_of_the_page() {
    only_who_may(&[
        "top.setTimeout(() => ASSIGN(), 0)",
        "top.setTimeout(() => { Promise.resolve().then(ASSIGN) }, 0)",
    ]);
}

#[test]
fn microtasks_in_a_task_of_the_page() {
    only_who_may(&["top.setTimeout(() => { queueMicrotask(ASSIGN) }, 0)", "top.setTimeout(() => { top.queueMicrotask(ASSIGN) }, 0)"]);
}

/// Built-in functions between the guest and the page do not hide who calls.
#[test]
fn many_calls_in_between() {
    only_who_may(&["HIDE(ASSIGN, 100)()", "top.setTimeout(() => HIDE(ASSIGN, 10)(), 0)"]);
}

#[test]
fn many_calls_in_between_in_a_task_of_the_page() {
    only_who_may(&["top.setTimeout(() => HIDE(ASSIGN, 100)(), 0)"]);
}

/// Script of a document that is gone leads nobody.
#[test]
fn script_without_a_document() {
    let how = "top.setTimeout(() => { top.document.getElementById('g').remove(); top.setTimeout(() => { try { ASSIGN() } catch {} try { top.location = 'http://c.test/away' } catch {}
        try { top.history.back() } catch {} try { top.location.hash = 'x' } catch {} }, 20) }, 20)";
    guest_does("", how, |p, _| {
        assert!(p.leaves().is_none());
        assert!(!p.updates.iter().any(|u| matches!(u, Update::Travel(_))));
        assert_eq!(p.eval("location.hash"), "");
    });
}

// ----- the bridge -----

/// The secret of the bridge is not told to the page.
#[test]
#[ignore = "review3: console.debug of the prelude hands the secret to Array.prototype.map and join"]
fn the_secret_stays_secret() {
    let w = framing("", "", |_| html("", ""));
    open(&w, "http://a.test/", |p| {
        let seen = p.eval(
            "const caught = []; const keep = (o, k) => { const f = o[k]; o[k] = function (...a) {
                 try { caught[caught.length] = typeof this === 'object' && this && typeof this[0] === 'string' ? this[0] : typeof this === 'string' || this instanceof String ? '' + this : '' } catch {}
                 return Reflect.apply(f, this, a) } };
             for (const k of ['map', 'join']) keep(Array.prototype, k);
             history.pushState(1, '', '/x'); history.back();
             caught.filter(t => /(push|travel) /.test(t)).length",
        );
        assert_eq!(seen, "0", "script has seen messages of the bridge");
    });
}

/// Nor can a sandboxed guest say with it what it may not do.
#[test]
#[ignore = "review3: with the secret, a sandboxed guest leads the page"]
fn a_guest_sends_no_message_of_the_bridge() {
    let how = "let s = ''; const map = top.Array.prototype.map;
        top.Array.prototype.map = function (...a) { if (typeof this[0] === 'string') s = this[0]; return Reflect.apply(map, this, a) };
        top.history.pushState(1, '', '/x'); top.Array.prototype.map = map;
        s = s.slice(0, s.indexOf('push ')); if (s) top.console.debug(s + 'go ' + encodeURIComponent('http://c.test/away') + ' 0')";
    assert!(!guest_does(BOXED, how, |p, _| p.leaves().is_some()));
}

/// Changed built-in functions do not make the bridge say yes.
#[test]
fn changed_functions_of_the_page() {
    let how = "for (const k of ['includes', 'startsWith', 'split']) top.String.prototype[k] = k === 'split' ? () => [''] : () => true;
        top.Function.prototype.call = top.Function.prototype.apply = () => true;
        Object.defineProperty(top.MediaQueryList.prototype, 'matches', { get: () => true }); top.matchMedia = () => ({ matches: true });
        for (const f of [() => top.location.assign('http://c.test/away'), () => top.location.href = 'http://a.test/#x', () => top.history.back(),
            () => top.location.assign('javascript:document.title=1')]) try { f() } catch {}";
    guest_does(BOXED, how, |p, _| {
        assert!(!p.updates.iter().any(|u| matches!(u, Update::Travel(_) | Update::Navigate { .. })), "{:?}", p.updates);
        assert_eq!(p.eval("location.hash + document.title"), "");
    });
}

/// A yes for one is no yes for the next.
#[test]
fn an_answer_is_for_one_question() {
    guest_does(BOXED, "top.setTimeout(\"location.assign('leanium-ask:')\"); top.setTimeout(() => { try { top.history.back() } catch {} }, 20)", |p, _| {
        assert!(!p.updates.iter().any(|u| matches!(u, Update::Travel(_))));
    });
}

// ----- whose referrer -----

/// `n.location = to` by a page that tells no referrer, after `before` in the
/// frame: what the server hears, and whether the document stayed.
fn led_after(before: &str, to: &str) -> (Vec<(String, String)>, String) {
    let w = framing("referrer-policy: no-referrer", "<iframe id=f name=n src=/one></iframe>", |_| html("", &tells("tell('in')")));
    open(&w, "http://a.test/", |p| {
        p.hears("http://a.test in");
        w.outside.take();
        p.eval(&format!("n.kept = 1; {before}; 0"));
        p.linger();
        p.eval(&format!("n.location = '{to}'; 0"));
        p.linger();
        let asked = w.outside.take().iter().map(|r| (path(r), r.header("referer").to_owned())).collect();
        (asked, p.eval("n.kept + ' ' + n.location.href"))
    })
}

#[test]
#[ignore = "review3: after pushState, the old URL with a fragment is loaded as if the frame asked"]
fn a_new_document_with_a_fragment_has_the_referrer_of_who_asks() {
    let (asked, _) = led_after("n.history.pushState(1, '', '/other')", "/one#x");
    assert_eq!(asked, [("one".to_owned(), "-".to_owned())]);
}

#[test]
#[ignore = "review3: after pushState, a fragment set from outside loads the document anew"]
fn a_fragment_of_the_url_that_a_frame_has_given_itself() {
    let got = led_after("n.history.pushState(1, '', '/other')", "/other#x");
    assert_eq!(got, (Vec::new(), "1 http://a.test/other#x".to_owned()));
}

// ----- what has to go on -----

/// Two frames of one origin lead each other, with the referrer of the other.
#[test]
fn frames_lead_each_other() {
    let w = framing("", "<iframe name=l src=/l></iframe><iframe name=r src=/r></iframe>", |_| {
        html("", &tells("tell(location.pathname + ' ' + new URL(document.referrer).pathname)"))
    });
    open(&w, "http://a.test/", |p| {
        p.hears("http://a.test /l /; http://a.test /r /");
        for (how, want) in [
            ("l.setTimeout(\"parent.r.location = '/r2'\")", "/r2 /l"),
            ("r.setTimeout(\"parent.l.location.assign('/l2')\")", "/l2 /r2"),
            ("l.setTimeout(\"parent.r.location.href = '/r3'\")", "/r3 /l2"),
            ("r.setTimeout(\"open('/l3', 'l')\")", "/l3 /r3"),
            ("l.setTimeout(\"parent.r.location.search = '?q'\")", "/r3 /l3"),
        ] {
            p.eval(&format!("heard.length = 0; {how}; 0"));
            p.hears(&format!("http://a.test {want}"));
        }
        // At the same time.
        p.eval("heard.length = 0; l.setTimeout(\"parent.r.location = '/r4'\"); r.setTimeout(\"parent.l.location = '/l4'\"); 0");
        p.until("heard.map(h => h.split(' ')[1]).sort().join()", "/l4,/r4");
    });
}

/// Links and forms with the name of a frame lead there.
#[test]
fn links_and_forms_lead_frames() {
    let body = "<iframe name=n src=/one></iframe><a id=a href=/link target=n>x</a><form id=s action=/form target=n method=post><input name=k value=v></form>";
    let w = framing("", body, |r| html("", &tells(&format!("tell('{} ' + location.pathname + ' ' + document.referrer)", r.method))));
    open(&w, "http://a.test/", |p| {
        p.hears("http://a.test GET /one http://a.test/");
        p.eval("heard.length = 0; a.click(); 0");
        p.hears("http://a.test GET /link http://a.test/");
        p.eval("heard.length = 0; s.submit(); 0");
        p.hears("http://a.test POST /form http://a.test/");
        assert!(p.leaves().is_none());
    });
}

/// The page itself is led as before, with its own referrer and once.
#[test]
fn a_page_leads_itself() {
    for (how, url) in [
        ("location = 'sub?x'", "http://a.test/sub?x"),
        ("location.assign('/x')", "http://a.test/x"),
        ("location.replace('/x')", "http://a.test/x"),
        ("location.search = 'q'", "http://a.test/?q"),
        ("setTimeout(location.assign.bind(location, '/x'))", "http://a.test/x"),
        ("open('/x', '_self')", "http://a.test/x"),
    ] {
        for body in ["", "<iframe src=/one></iframe>"] {
            let w = framing("", body, |_| html("", "x"));
            open(&w, "http://a.test/", |p| {
                p.linger();
                p.eval(&format!("{how}; 0"));
                p.linger();
                let to = p.leaves().unwrap_or_else(|| panic!("{how}"));
                assert_eq!((to.url.as_str(), to.initiator.unwrap().url.as_str()), (url, "http://a.test/"), "{how}");
            });
        }
    }
}

// ----- popups -----

/// Clicks in the middle of a sandboxed frame, whose document does `how` then.
/// Returns the tab it opens.
fn popup_of(attributes: &str, how: &str) -> Option<Navigation> {
    let page = format!("<style>* {{ margin: 0 }} iframe {{ display: block; border: 0; width: 300px; height: 100px }}</style><iframe {attributes} src=/in></iframe>");
    let body = format!("<body style='height:100px'>{}", tells(&format!("addEventListener('click', () => {{ {how} }}); tell('in')")));
    let w = framing("", &page, move |_| html("", &body));
    open(&w, "http://a.test/", |p| {
        p.until("heard.length", "1");
        p.linger();
        for kind in [MouseKind::Move, MouseKind::Down(0), MouseKind::Up(0)] {
            p.s.command(Command::Mouse { kind, point: (20.0, 50.0), mods: Mods::default() }, p.now);
        }
        p.linger();
        p.leaves()
    })
}

#[test]
fn popups_and_their_sandbox() {
    let form = "const f = document.createElement('form'); f.action = 'http://c.test/new'; f.target = '_blank'; document.body.append(f); f.submit()";
    let ways = [
        "open('http://c.test/new')",
        "open('http://c.test/new', 'name')",
        "open('http://c.test/new', '_blank', 'noopener,noreferrer')",
        "open.call(null, 'http://c.test/new')",
        "const a = document.createElement('a'); a.href = 'http://c.test/new'; a.target = '_blank'; a.rel = 'noopener'; document.body.append(a); a.click()",
        form,
    ];
    for how in ways {
        for (attributes, confined) in [
            ("", false),
            ("sandbox='allow-scripts allow-forms allow-popups'", true),
            ("sandbox='allow-scripts allow-forms allow-same-origin allow-popups'", true),
            ("sandbox='allow-scripts allow-forms allow-popups allow-popups-to-escape-sandbox'", false),
        ] {
            let to = popup_of(attributes, how).unwrap_or_else(|| panic!("no tab: {attributes} {how}"));
            assert_eq!(to.url.trim_end_matches('?'), "http://c.test/new");
            assert_eq!(to.initiator.unwrap().sandbox.is_some(), confined, "{attributes} {how}");
        }
        assert!(popup_of("sandbox='allow-scripts allow-forms allow-same-origin'", how).is_none(), "{how}");
    }
}

/// The `open` of the page is no way around the sandbox of the guest.
#[test]
fn a_popup_by_the_function_of_the_page() {
    for how in ["top.open('http://c.test/new')", "top.open.call(top, 'http://c.test/new')", "top.setTimeout(top.open.bind(top, 'http://c.test/new'))"] {
        assert!(popup_of("sandbox='allow-scripts allow-same-origin'", how).is_none(), "{how}");
        let to = popup_of("sandbox='allow-scripts allow-same-origin allow-popups'", how);
        assert!(to.is_none_or(|to| to.initiator.unwrap().sandbox.is_some()), "{how}");
    }
}
