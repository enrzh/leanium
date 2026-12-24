//! Second review: does 6b25752 close the seven findings of `frames_review.rs`,
//! and what has it changed besides? The helpers are those of that file.

use std::io::{Read, Write};
use std::net::{SocketAddr, TcpListener};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use lean_net::{AddressSpace, Client, ClientConfig, MemoryCookieJar};
use lean_shell::session::{
    Arrived, Cancel, Command, Key, Mods, MouseKind, Navigation, PageSession, SessionOptions, Update,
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
        let end = Instant::now() + Duration::from_secs(20);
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

const REACH: &str = "const side = () => { try { return parent.document ? 'near' : 'far' } catch { return 'far' } };";

fn path(r: &Seen) -> String {
    r.url.splitn(4, '/').nth(3).unwrap_or("").to_owned()
}

fn times(w: &World, url: &str) -> usize {
    w.outside.log.lock().unwrap().iter().filter(|r| r.url == url).count()
}

/// Runs the page without waiting for it to rest, until a request has come.
fn until_asked(p: &mut Page, w: &World, url: &str) {
    let end = Instant::now() + Duration::from_secs(5);
    while times(w, url) == 0 {
        assert!(Instant::now() < end, "nobody asked for {url}");
        p.s.run(Instant::now());
        p.s.refresh();
        std::thread::sleep(Duration::from_millis(2));
    }
}

fn click(p: &mut Page, y: f32) {
    for kind in [MouseKind::Move, MouseKind::Down(1), MouseKind::Up(1)] {
        p.s.command(Command::Mouse { kind, point: (20.0, y), mods: Mods::default() }, p.now);
    }
    p.linger();
}

fn plain() -> impl Fn(&Seen) -> Reply + Send + Sync + 'static {
    |_| html("", &tells(&format!("{REACH} tell(location.pathname + ' ' + side())")))
}

// ----- (2) the current sandbox and policies -----

/// The sandbox counts when a lazy frame is loaded, not when it was found.
#[test]
fn a_sandbox_set_before_a_lazy_frame_loads() {
    let w = framing("", "<div id=d style='height:9000px'></div><iframe id=f loading=lazy src=/lazy></iframe>", plain());
    open(&w, "http://a.test/", |p| {
        p.linger();
        assert_eq!(times(&w, "http://a.test/lazy"), 0);
        p.eval("f.sandbox = 'allow-scripts'; 0");
        p.linger();
        p.eval("d.remove(); 0");
        p.hears("null /lazy far");
    });
}

#[test]
fn a_policy_set_before_a_lazy_frame_loads() {
    let w = framing("", "<div id=d style='height:9000px'></div><iframe id=f loading=lazy src=http://b.test/lazy></iframe>", plain());
    open(&w, "http://a.test/", |p| {
        p.linger();
        p.eval("document.head.append(Object.assign(document.createElement('meta'),
            { httpEquiv: 'content-security-policy', content: \"frame-src 'self'\" })); 0");
        p.linger();
        p.eval("d.remove(); 0");
        p.linger();
        assert_eq!(times(&w, "http://b.test/lazy"), 0);
    });
}

/// Links, forms, meta refresh and `srcdoc` in the history.
#[test]
fn other_ways_to_navigate_under_a_new_sandbox() {
    for how in [
        "{ const a = n.document.createElement('a'); a.href = '/to'; n.document.body.append(a); f.sandbox = 'allow-scripts'; a.click() }",
        "{ const a = document.createElement('a'); a.href = '/to'; a.target = 'n'; document.body.append(a); f.sandbox = 'allow-scripts'; a.click() }",
        "{ const a = document.createElement('form'); a.action = '/to'; a.target = 'n'; document.body.append(a); f.sandbox = 'allow-scripts'; a.submit() }",
        "{ const a = n.document.createElement('form'); a.action = '/to'; n.document.body.append(a); f.sandbox = 'allow-scripts'; a.submit() }",
        "f.sandbox = 'allow-scripts'; n.location.replace('/to')",
        "f.sandbox = 'allow-scripts'; n.setTimeout(\"location.assign('/to')\")",
    ] {
        let w = framing("", "<iframe id=f name=n src=/one></iframe>", |_| {
            html("", &format!("<body>{}", tells(&format!("{REACH} tell(location.pathname + ' ' + side())"))))
        });
        open(&w, "http://a.test/", |p| {
            p.hears("http://a.test /one near");
            p.eval(&format!("heard.length = 0; {how}; 0"));
            p.until("heard.map(h => h.replace('?', '')).join()", "null /to far");
        });
    }
}

#[test]
fn srcdoc_from_the_history_under_a_new_sandbox() {
    let doc = "<script>top.postMessage(\"doc\", \"*\")</script>";
    let w = framing("", &format!("<iframe id=f name=n srcdoc='{doc}'></iframe>"), |_| html("", &tells("tell('two')")));
    open(&w, "http://a.test/", |p| {
        p.hears("http://a.test doc");
        p.eval("heard.length = 0; n.location = '/two'; 0");
        p.hears("http://a.test two");
        p.eval("heard.length = 0; f.sandbox = 'allow-scripts'; n.history.back(); 0");
        p.hears("null doc");
    });
}

// ----- (1) empty frames -----

/// Every way to an empty document, with script and without.
#[test]
fn all_empty_documents_are_sandboxed() {
    for src in ["", "src=''", "src=about:blank", "src='about:blank#x'", "src='about:blank?y'", "src=\"javascript:parent.ran.push(9)\""] {
        let w = framing("", &format!("<script>var ran = []</script><iframe id=f sandbox=allow-same-origin {src}></iframe><iframe id=g sandbox=allow-scripts {src}></iframe>"), plain());
        open(&w, "http://a.test/", |p| {
            p.linger();
            p.eval("{ const d = f.contentDocument; if (d) { const s = d.createElement('script'); s.textContent = 'parent.ran.push(1)'; d.documentElement.append(s);
                d.open(); d.write('<body onload=parent.ran.push(2)><script>parent.ran.push(3)</script>'); d.close() } } 0");
            p.linger();
            assert_eq!(p.eval("ran.join() + g.contentDocument"), "null", "{src}");
        });
    }
}

/// A frame within an empty one is under both sandboxes, and so is one that
/// script asks for at once.
#[test]
fn an_empty_frame_made_by_a_sandboxed_guest() {
    let make = "const e = document.createElement('iframe'); e.sandbox = 'allow-scripts allow-same-origin allow-top-navigation'; document.documentElement.append(e);
        let r; try { e.contentWindow.eval(\"top.location = 'http://c.test/away'\"); r = 'asked' } catch (x) { r = x.name } tell(r)";
    let body = "<iframe sandbox='allow-scripts allow-same-origin' src=/in></iframe>";
    let w = framing("", body, move |_| html("", &tells(make)));
    open(&w, "http://a.test/", |p| {
        p.until("heard.length", "1");
        p.linger();
        assert_eq!(p.leaves().map(|t| t.url), None);
    });
}

// ----- (3) who may lead what -----

/// Without a click, neither links nor forms of a sandboxed guest lead the page
/// away; nor with an empty frame in between.
#[test]
fn links_and_forms_need_a_click_too() {
    for how in [
        "{ const a = document.createElement('a'); a.href = 'http://c.test/away'; a.target = '_top'; document.body.append(a); a.click() }",
        "{ const a = document.createElement('form'); a.action = 'http://c.test/away'; a.target = '_parent'; document.body.append(a); a.submit() }",
        "{ const e = document.createElement('iframe'); document.body.append(e); e.contentWindow.eval(\"top.location = 'http://c.test/away'\") }",
        "{ const e = document.createElement('iframe'); document.body.append(e); setTimeout(() => e.contentWindow.eval(\"top.location = 'http://c.test/away'\"), 50) }",
    ] {
        assert!(!leaves_unasked("http://a.test/in", "allow-top-navigation-by-user-activation", how), "{how}");
    }
}

/// Whether a sandboxed guest that nobody has clicked leads the page away.
fn leaves_unasked(url: &str, flag: &str, how: &str) -> bool {
    let script = tells(&format!("tell('in'); {how}"));
    let frame = format!("<iframe sandbox='allow-scripts allow-same-origin allow-forms {flag}' src={url}></iframe>");
    let w = framing("", &frame, move |_| html("", &format!("<body>{script}")));
    open(&w, "http://a.test/", |p| {
        p.until("heard.length", "1");
        p.linger();
        p.leaves().is_some()
    })
}

/// `replace()` and `assign()` are functions of the page, but it is the guest
/// that calls them.
#[test]
fn location_replace_needs_a_click_too() {
    assert!(!leaves_unasked("http://a.test/in", "allow-top-navigation-by-user-activation", "top.location.replace('http://c.test/away')"));
}

#[test]
fn location_assign_is_under_the_sandbox_of_the_caller() {
    assert!(!leaves_unasked("http://a.test/in", "", "top.location.assign('http://c.test/away')"));
}

/// What a guest at the origin of the page does to the history of that and of the
/// frame beside it: whether the page travels, and the fragments of both.
fn moves(sandbox: &str, how: &str) -> (bool, String) {
    let body = format!("<iframe name=beside src=/beside></iframe><iframe id=g {sandbox} src=/in></iframe>");
    let w = framing("", &body, |r| match path(r).as_str() {
        "beside" => html("", &tells("location.hash = 'one'; location.hash = 'two'; tell('beside')")),
        _ => html("", &tells("const beside = top.frames[0]; onmessage = e => { try { eval(e.data) } catch {} tell('done') }; tell('in')")),
    });
    open(&w, "http://a.test/", |p| {
        p.hears("http://a.test beside; http://a.test in");
        p.eval("location.hash = 'here'; 0");
        p.linger();
        p.updates.clear();
        p.eval(&format!("g.contentWindow.postMessage(`{how}`); 0"));
        p.until("heard.filter(h => h.endsWith('done')).length", "1");
        p.linger();
        let travels = p.updates.iter().any(|u| matches!(u, Update::Travel(_)));
        (travels, p.eval("location.hash + beside.location.hash"))
    })
}

const BOXED: &str = "sandbox='allow-scripts allow-same-origin'";

/// `history` of another window is under the sandbox of the caller, too.
#[test]
fn history_is_moved_under_the_sandbox_of_the_caller() {
    let still = (false, "#here#two".to_owned());
    for how in ["top.history.back()", "top.history.forward()", "top.history.go(-1)", "top.History.prototype.back.call(top.history)", "top.navigation.back()"] {
        assert_eq!(moves(BOXED, how), still, "{how}");
        assert_eq!(moves("", how), (true, still.1.clone()), "{how}");
    }
    for how in ["beside.history.back()", "beside.history.go(-1)"] {
        assert_eq!(moves(BOXED, how), still, "{how}");
        assert_eq!(moves("", how), (false, "#here#one".to_owned()), "{how}");
    }
}

/// And so is a new fragment, which loads nothing.
#[test]
fn fragments_are_under_the_sandbox_of_the_caller() {
    let still = (false, "#here#two".to_owned());
    for set in ["location.hash = 'x'", "location = 'http://a.test/PATH#x'", "location.href = 'http://a.test/PATH#x'", "location.replace('http://a.test/PATH#x')", "navigation.navigate('http://a.test/PATH#x')"] {
        let (top, beside) = (format!("top.{}", set.replace("PATH", "")), format!("beside.{}", set.replace("PATH", "beside")));
        assert_eq!(moves(BOXED, &top), still, "{top}");
        assert_eq!(moves(BOXED, &beside), still, "{beside}");
        assert_eq!(moves("", &top).1, "#x#two", "{top}");
        assert_eq!(moves("", &beside).1, "#here#x", "{beside}");
    }
}

/// With the leave of the user only: not without a click.
#[test]
fn history_and_fragments_need_a_click_too() {
    let by_user = "sandbox='allow-scripts allow-same-origin allow-top-navigation-by-user-activation'";
    for how in ["top.history.back()", "top.location.hash = 'x'"] {
        assert_eq!(moves(by_user, how), (false, "#here#two".to_owned()), "{how}");
    }
}

/// A sandboxed guest has a history of its own. Both events of the new fragments
/// come after the script.
#[test]
fn a_sandboxed_guest_moves_itself() {
    let how = "onhashchange = () => tell(location.hash); location.hash = 'a'; location.hash = 'b'; setTimeout(() => history.back(), 50)";
    let w = framing("", &format!("<iframe {BOXED} src=/in></iframe>"), move |_| html("", &tells(how)));
    open(&w, "http://a.test/", |p| {
        p.until("heard.join('; ')", "http://a.test #b; http://a.test #b; http://a.test #a");
        assert!(!p.updates.iter().any(|u| matches!(u, Update::Travel(_))));
    });
}

#[test]
fn a_stranger_does_not_replace_the_page() {
    for flag in ["", "allow-top-navigation-by-user-activation", "allow-top-navigation"] {
        for how in ["top.location.replace('http://c.test/away')", "top.location = 'http://c.test/away'", "top.location.href = 'http://c.test/away'"] {
            assert!(!leaves_unasked("http://b.test/in", flag, how), "{flag} {how}");
        }
    }
}

#[test]
fn location_href_is_under_the_sandbox_of_the_caller() {
    assert!(!leaves_unasked("http://a.test/in", "", "top.location.href = 'http://c.test/away'"));
}

/// The referrer of `replace()` is that of who calls it.
#[test]
fn location_replace_has_the_referrer_of_the_caller() {
    let w = framing("referrer-policy: no-referrer", "<iframe id=f name=n src=/one></iframe>", |_| html("", &tells("tell('in')")));
    open(&w, "http://a.test/", |p| {
        p.hears("http://a.test in");
        p.eval("n.location.replace('/led'); 0");
        until_asked(p, &w, "http://a.test/led");
        assert_eq!(w.outside.log.lock().unwrap().iter().find(|r| r.url.ends_with("/led")).unwrap().header("referer"), "-");
    });
}

/// A sandboxed guest leads no frame beside it, by whatever means.
fn leads_beside(how: &str) -> usize {
    let flags = "allow-scripts allow-same-origin allow-forms allow-popups";
    let script = tells(&format!("{how}; tell('in')"));
    let w = framing("", &format!("<iframe name=beside src=/beside></iframe><iframe sandbox='{flags}' src=/in></iframe>"), move |r| {
        if path(r) == "in" { html("", &format!("<body>{script}")) } else { html("", "x") }
    });
    open(&w, "http://a.test/", |p| {
        p.until("heard.length", "1");
        p.linger();
    });
    let n = w.outside.log.lock().unwrap().iter().filter(|r| r.url.starts_with("http://c.test/led")).count();
    n
}

#[test]
fn a_sandboxed_guest_leads_no_sibling_by_script() {
    assert_eq!(leads_beside("try { parent.frames[0].location = 'http://c.test/led' } catch {}"), 0);
}

#[test]
fn a_sandboxed_guest_leads_no_sibling_by_link() {
    assert_eq!(leads_beside("const a = document.createElement('a'); a.href = 'http://c.test/led'; a.target = 'beside'; document.body.append(a); a.click()"), 0);
}

#[test]
fn a_sandboxed_guest_leads_no_sibling_by_form() {
    assert_eq!(leads_beside("const a = document.createElement('form'); a.action = 'http://c.test/led'; a.target = 'beside'; document.body.append(a); a.submit()"), 0);
}

const LEAVING: &str = "<style>* { margin: 0 } iframe { display: block; border: 0; width: 300px; height: 100px }</style>
    <iframe sandbox='allow-scripts allow-same-origin allow-popups allow-top-navigation-by-user-activation' src=/in></iframe>";

fn clickable() -> impl Fn(&Seen) -> Reply + Send + Sync + 'static {
    |_| html("", &format!("<body style='height:100px'>{}", tells("var go = to => { top.location = to }; tell('in')")))
}

/// Escape is no sign that the user wants anything.
#[test]
fn escape_is_no_activation() {
    let w = framing("", LEAVING, clickable());
    open(&w, "http://a.test/", |p| {
        p.hears("http://a.test in");
        click(p, 50.0);
        // The click is over by then.
        std::thread::sleep(Duration::from_millis(5200));
        p.settle();
        p.eval("frames[0].setTimeout(\"go('http://c.test/early')\"); 0");
        p.linger();
        assert_eq!(p.leaves().map(|t| t.url), None, "it expires");
        for down in [true, false] {
            p.s.command(Command::Key { key: Key::Escape, mods: Mods::default(), down, paste: None }, Instant::now());
        }
        p.linger();
        p.eval("frames[0].setTimeout(\"go('http://c.test/away')\"); 0");
        p.linger();
        assert_eq!(p.leaves().map(|t| t.url), None);
    });
}

/// A click belongs to the document that was there.
#[test]
fn a_click_ends_with_its_document() {
    let w = framing("", LEAVING, clickable());
    open(&w, "http://a.test/", |p| {
        p.hears("http://a.test in");
        click(p, 50.0);
        p.eval("heard.length = 0; frames[0].location = '/next'; 0");
        p.hears("http://a.test in");
        p.eval("frames[0].setTimeout(\"go('http://c.test/away')\"); 0");
        p.linger();
        assert_eq!(p.leaves().map(|t| t.url), None);
    });
}

// ----- (4) referrers -----

/// What an empty frame of a guest asks for has the referrer of the guest, also
/// at once.
fn referrer_of_an_empty_frame(wait: &str) -> String {
    let script = format!("<body><script>const e = document.createElement('iframe'); document.body.append(e);
        const go = () => e.contentWindow.eval(\"parent.parent.frames[1].location = 'http://b.test/led'\"); {wait}</script>");
    let w = framing("", "<iframe src=/quiet></iframe><iframe src=http://b.test/x></iframe>", move |r| match path(r).as_str() {
        "quiet" => html("referrer-policy: no-referrer", &script),
        _ => html("", "x"),
    });
    open(&w, "http://a.test/", |p| {
        until_asked(p, &w, "http://b.test/led");
        let log = w.outside.log.lock().unwrap();
        log.iter().find(|r| r.url.ends_with("/led")).unwrap().header("referer").to_owned()
    })
}

#[test]
fn an_empty_frame_has_the_referrer_of_its_guest() {
    assert_eq!(referrer_of_an_empty_frame("setTimeout(go, 300)"), "-");
}

#[test]
fn a_new_empty_frame_has_the_referrer_of_its_guest() {
    assert_eq!(referrer_of_an_empty_frame("setTimeout(() => { const e2 = document.createElement('iframe'); document.body.append(e2);
        e2.contentWindow.eval(\"parent.parent.frames[1].location = 'http://b.test/led'\") }, 300)"), "-");
}

// ----- (5) and (6) the last one wins -----

fn after_two(first: &str, second: &str) -> String {
    let w = framing("", "<iframe id=f name=n src=/one></iframe>", |_| html("", &tells("tell(location.pathname)")));
    open(&w, "http://a.test/", |p| {
        p.hears("http://a.test /one");
        p.eval(&format!("{first}; {second}; 0"));
        p.linger();
        p.eval("n.location.pathname")
    })
}

#[test]
fn the_last_wins_src_then_location() {
    assert_eq!(after_two("f.src = '/two'", "n.location = '/three'"), "/three");
}

#[test]
fn the_last_wins_location_then_src() {
    assert_eq!(after_two("n.location = '/two'", "f.src = '/three'"), "/three");
}

#[test]
fn the_last_wins_location_then_srcdoc() {
    assert_eq!(after_two("n.location = '/two'", "f.srcdoc = 'x'"), "srcdoc");
}

/// While the first request runs, there is only an empty document to ask.
fn location_during_a_request(one: &str, first: &str) -> usize {
    let w = framing("", &format!("<iframe id=f name=n src={one}></iframe>"), |r| {
        if r.url.contains("/slow") {
            std::thread::sleep(Duration::from_secs(3));
        }
        html("", &tells("tell(location.pathname)"))
    });
    open(&w, "http://a.test/", |p| {
        p.until("heard.length", "1");
        p.s.command(Command::Eval(format!("n.location = '{first}'; 0")), Instant::now());
        until_asked(p, &w, first);
        p.s.command(Command::Eval("n.location = 'http://a.test/two'; 0".into()), Instant::now());
        let end = Instant::now() + Duration::from_secs(6);
        while times(&w, "http://a.test/two") == 0 && Instant::now() < end {
            p.s.run(Instant::now());
            p.s.refresh();
            std::thread::sleep(Duration::from_millis(2));
        }
    });
    times(&w, "http://a.test/two")
}

#[test]
fn location_while_a_guest_is_replaced() {
    assert_eq!(location_during_a_request("/one", "http://a.test/slow"), 1);
}

#[test]
fn location_while_a_stranger_is_replaced() {
    assert_eq!(location_during_a_request("http://b.test/one", "http://b.test/slow"), 1);
}

/// `contentWindow.location` of a frame that has shown nothing yet.
#[test]
fn location_of_an_empty_frame() {
    let w = framing("", "<iframe id=f name=n></iframe>", |_| html("", &tells("tell(location.pathname)")));
    open(&w, "http://a.test/", |p| {
        p.linger();
        p.eval("n.location = '/two'; 0");
        p.linger();
        assert_eq!(times(&w, "http://a.test/two"), 1);
    });
}

/// What was cancelled neither follows its redirect nor shows itself.
#[test]
fn a_redirect_of_a_cancelled_navigation() {
    let w = framing("", "<iframe id=f name=n></iframe>", |r| match path(r).as_str() {
        "slow" => {
            std::thread::sleep(Duration::from_millis(400));
            (302, "location: http://b.test/after".into(), String::new())
        }
        _ => html("", &tells("tell(location.pathname)")),
    });
    open(&w, "http://a.test/", |p| {
        p.s.command(Command::Eval("f.src = 'http://b.test/slow'; 0".into()), Instant::now());
        until_asked(p, &w, "http://b.test/slow");
        p.eval("f.src = '/two'; 0");
        p.hears("http://a.test /two");
        std::thread::sleep(Duration::from_millis(500));
        p.linger();
        assert_eq!((times(&w, "http://b.test/after"), p.eval("n.location.pathname").as_str()), (0, "/two"));
        // A frame that goes, or moves, while its request runs.
        for how in ["f.remove()", "document.documentElement.append(f)", "f.src = 'about:blank'"] {
            w.outside.take();
            p.s.command(Command::Eval("f.src = 'http://b.test/slow?' + Math.random(); 0".into()), Instant::now());
            for _ in 0..30 {
                p.s.run(Instant::now());
                std::thread::sleep(Duration::from_millis(5));
            }
            p.eval(&format!("var kept = f; {how}; 0"));
            p.linger();
            p.eval("if (!kept.isConnected) document.body.append(kept); kept.src = '/two'; heard.length = 0; 0");
            p.until("heard.at(-1)", "http://a.test /two");
        }
    });
}

// ----- (7) storage -----

const STORE: &str = "tell(location.protocol + ['localStorage', 'sessionStorage'].map(n => { try { window[n].setItem('k', 1); return window[n].length } catch (e) { return e.name } }).join())";

#[test]
fn storage_in_and_around_files() {
    let dir = std::path::Path::new("/Volumes/Predator/Caches/tmp/leanium-review2").join(format!("files-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let in_quotes = tells(STORE).replace('"', "&quot;");
    let page = format!("<!doctype html>{HEAR}<script>var own = localStorage.length + ''; localStorage.setItem('mine', 1); onmessage = e => heard.push(e.data)</script>
        <iframe sandbox=allow-scripts src=in.html></iframe><iframe sandbox=allow-scripts srcdoc=\"{in_quotes}\"></iframe>
        <iframe src=\"data:text/html,{in_quotes}\"></iframe><iframe sandbox=allow-scripts src=deep.html></iframe>");
    std::fs::write(dir.join("page.html"), page).unwrap();
    std::fs::write(dir.join("in.html"), format!("<!doctype html>{}", tells(STORE))).unwrap();
    std::fs::write(dir.join("deep.html"), format!("<!doctype html><iframe srcdoc=\"{in_quotes}\"></iframe>")).unwrap();
    let w = world(|_| html("", ""));
    open(&w, &format!("file://{}/page.html", dir.display()), |p| {
        assert_eq!(p.eval("own + localStorage.length"), "01");
        p.until("heard.length", "4");
        assert_eq!(p.eval("heard.filter(h => !h.endsWith(':SecurityError,SecurityError')).join('; ')"), "");
    });
    std::fs::remove_dir_all(&dir).unwrap();
}

/// A document that is under no sandbox keeps its storage, whatever its URL.
#[test]
fn storage_of_documents_in_the_page() {
    let own = tells(STORE).replace('\'', "&#39;");
    let w = framing("", &format!("<iframe srcdoc='{own}'></iframe><iframe sandbox='allow-scripts allow-same-origin' srcdoc='{own}'></iframe>"), plain());
    open(&w, "http://a.test/", |p| {
        p.until("heard.join('; ')", "http://a.test about:1,1; http://a.test about:1,1");
        assert_eq!(p.eval("{ const e = document.createElement('iframe'); document.body.append(e); String(e.contentWindow.localStorage.length) }"), "1");
    });
}

/// A page that its own header puts into a sandbox.
#[test]
fn storage_of_a_sandboxed_page() {
    let w = world(|_| html("content-security-policy: sandbox allow-scripts", "<script>0</script>"));
    open(&w, "http://a.test/", |p| {
        assert_eq!(p.eval("(() => { try { return localStorage.length } catch (e) { return e.name } })()"), "SecurityError");
    });
}

// ----- what still has to work -----

/// The page changes only the fragment of a guest: it stays, also if that has
/// given itself another URL.
fn fragment_of_a_guest(before: &str) -> String {
    let w = framing("", "<iframe id=f name=n src=/one></iframe>", |_| html("", &tells("var kept = 1; tell('in')")));
    open(&w, "http://a.test/", |p| {
        p.hears("http://a.test in");
        p.eval(&format!("n.kept = 2; {before}; 0"));
        p.linger();
        p.eval("n.location.hash = 'x'; 0");
        p.linger();
        p.eval("n.location.href + ' ' + n.kept")
    })
}

#[test]
fn a_fragment_keeps_the_guest() {
    assert_eq!(fragment_of_a_guest("0"), "http://a.test/one#x 2");
}

#[test]
fn a_fragment_keeps_the_guest_after_push_state() {
    assert_eq!(fragment_of_a_guest("n.history.pushState(1, '', '/other')"), "http://a.test/other#x 2");
}

/// Back and forward through links, `location` and `src`.
#[test]
fn the_history_of_a_frame() {
    let w = framing("", "<iframe id=f name=n src=/1></iframe>", |_| html("", &tells("tell(location.pathname + ' ' + document.referrer)")));
    open(&w, "http://a.test/", |p| {
        let go = |p: &mut Page, how: &str, want: &str| {
            p.eval(&format!("heard.length = 0; {how}; 0"));
            p.hears(want);
        };
        p.hears("http://a.test /1 http://a.test/");
        go(p, "n.setTimeout(\"location = '/2'\")", "http://a.test /2 http://a.test/1");
        go(p, "f.src = '/3'", "http://a.test /3 http://a.test/");
        go(p, "n.history.back()", "http://a.test /2 http://a.test/1");
        go(p, "n.history.back()", "http://a.test /1 http://a.test/");
        go(p, "n.history.go(2)", "http://a.test /3 http://a.test/");
        go(p, "n.setTimeout(\"location.replace('/4')\")", "http://a.test /4 http://a.test/3");
        go(p, "n.history.back()", "http://a.test /2 http://a.test/1");
        go(p, "n.location.reload()", "http://a.test /2 http://a.test/1");
        go(p, "n.history.forward()", "http://a.test /4 http://a.test/3");
    });
}

// ----- popups, names and refreshes -----

/// Where a click in a sandboxed guest opens a tab.
fn popup_of(flags: &str, how: &str) -> (World, Option<Navigation>) {
    let page = LEAVING.replace("allow-same-origin allow-popups allow-top-navigation-by-user-activation", flags);
    let body = format!("<body style='height:100px'>{}", tells(&format!("addEventListener('click', () => {{ {how} }}); tell('in')")));
    let w = framing("", &page, move |r| match path(r).as_str() {
        "in" => html("", &body),
        _ => html("", "<title>-</title><a id=a href=/next>x</a><script>0</script>"),
    });
    let to = open(&w, "http://a.test/", |p| {
        p.hears("null in");
        p.linger();
        // One that must not come is waited for in vain.
        let end = Instant::now() + Duration::from_millis(if flags.contains("allow-popups") { 10_000 } else { 300 });
        let mut next = Instant::now();
        loop {
            // On a busy machine the first click can come before the frame is there.
            if Instant::now() >= next {
                next = Instant::now() + Duration::from_secs(1);
                for kind in [MouseKind::Move, MouseKind::Down(0), MouseKind::Up(0)] {
                    p.s.command(Command::Mouse { kind, point: (20.0, 50.0), mods: Mods::default() }, p.now);
                }
            }
            p.settle();
            let to = p.leaves();
            if to.is_some() || Instant::now() >= end {
                return to;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
    });
    (w, to)
}

const LINK: &str = "const a = document.createElement('a'); a.href = 'http://a.test/new'; a.target = '_blank'; document.body.append(a); a.click()";

/// A tab that a sandboxed guest opens is under the same sandbox, and stays so
/// wherever its pages lead, unless the sandbox lets popups escape. Its requests
/// say that it is nobody.
#[test]
fn popups_inherit_the_sandbox() {
    const ASK: &str = "(async () => { let s; try { s = localStorage.length } catch (e) { s = e.name }
        await fetch('/ask', { method: 'POST' }).catch(() => 0); document.title = s })(); 0";
    let state = |w: &World, p: &mut Page| {
        w.outside.take();
        p.eval(ASK);
        p.until("document.title === '-'", "false");
        let log = w.outside.take();
        (p.eval("document.title"), log.iter().find(|r| r.url.ends_with("/ask")).unwrap().header("origin").to_owned())
    };
    let nobody = ("SecurityError".to_owned(), "null".to_owned());
    for how in ["window.open('http://a.test/new')", LINK] {
        let (w, to) = popup_of("allow-popups", how);
        let to = to.expect("a tab");
        assert_eq!(to.url, "http://a.test/new");
        let next = open_at(&w, &to, |p| {
            assert_eq!(state(&w, p), nobody, "{how}");
            p.eval("a.click(); 0");
            p.leaves().unwrap()
        });
        open_at(&w, &next, |p| assert_eq!(state(&w, p), nobody));

        let (w, to) = popup_of("allow-popups allow-popups-to-escape-sandbox", how);
        open_at(&w, &to.unwrap(), |p| assert_eq!(state(&w, p), ("0".to_owned(), "http://a.test".to_owned())));
        assert!(popup_of("", how).1.is_none(), "{how}");
    }
}

fn open_at<R>(w: &World, to: &Navigation, f: impl FnOnce(&mut Page) -> R) -> R {
    let options = SessionOptions { script_cookies: Some(w.jar.clone()), ..SessionOptions::default() };
    visit_with(&w.client, to, options, f)
}

#[test]
fn a_sandboxed_guest_leads_no_sibling_by_name() {
    assert_eq!(leads_beside("try { window.open('http://c.test/led', 'beside') } catch {}"), 0);
}

/// The name of a frame leads there, not to a new tab.
#[test]
fn window_open_with_the_name_of_a_frame() {
    let w = framing("", "<iframe id=f name=n src=/one></iframe>", |_| html("", &tells("tell(location.pathname)")));
    open(&w, "http://a.test/", |p| {
        p.hears("http://a.test /one");
        p.eval("heard.length = 0; f.sandbox = 'allow-scripts'; window.open('/two', 'n'); 0");
        p.hears("null /two");
        assert!(p.leaves().is_none());
    });
}

/// `<meta http-equiv=refresh>` gets nobody out of a sandbox.
#[test]
fn a_refresh_stays_in_the_frame() {
    let w = framing("", "<iframe sandbox=allow-scripts src=/in></iframe>", |r| match path(r).as_str() {
        "in" => html("", &format!("<meta http-equiv=refresh content='0; url=http://a.test/after'>{}", tells("tell('in')"))),
        _ => html("", &tells(&format!("{REACH} tell(side())"))),
    });
    open(&w, "http://a.test/", |p| {
        p.until("heard[0]", "null in");
        p.linger();
        assert!(p.leaves().is_none());
        assert!(matches!(&*p.eval("heard.slice(1).join()"), "" | "null far"));
    });
}

/// Thousands of leads leave one request for each frame.
#[test]
fn a_flood_of_leads() {
    let w = framing("", "<iframe id=f name=n src=/one></iframe>", |_| html("", &tells("tell(location.pathname)")));
    open(&w, "http://a.test/", |p| {
        p.hears("http://a.test /one");
        w.outside.take();
        p.eval("for (let i = 0; i < 1000; i++) { n.location = '/n' + i; const e = document.createElement('iframe'); document.body.append(e);
            if (e.contentWindow) e.contentWindow.location = '/gone'; e.remove() } 0");
        p.until("heard.at(-1)", "http://a.test /n999");
        assert!(w.outside.take().len() <= 2);
    });
}
