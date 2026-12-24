//! Review of f21ac92..f6c8d54: frames of the same origin share the engine of the
//! page. What must hold for sides, origins, reach, messages, storage and the end
//! of frames.
//!
//! All hosts lead to one local server, whatever their names.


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

const REACH: &str = "const side = () => { try { return parent.document ? 'near' : 'far' } catch { return 'far' } };";

fn path(r: &Seen) -> String {
    r.url.splitn(4, '/').nth(3).unwrap_or("").to_owned()
}

fn times(w: &World, url: &str) -> usize {
    w.outside.log.lock().unwrap().iter().filter(|r| r.url == url).count()
}

// ----- 1. sides -----

fn sandbox_after_load(how: &str) -> String {
    let w = framing("", "<iframe id=f name=n src=/one></iframe>", |_| {
        html("", &tells(&format!("{REACH} var go = to => {{ location = to }}; tell(location.pathname + ' ' + side())")))
    });
    open(&w, "http://a.test/", |p| {
        p.hears("http://a.test /one near");
        p.eval("n.location = '/two'; heard.length = 0; 0");
        p.hears("http://a.test /two near");
        p.eval(&format!("f.sandbox = 'allow-scripts'; heard.length = 0; {how}; 0"));
        p.until("heard.length", "1");
        p.eval("heard.join()")
    })
}

#[test]
fn a_sandbox_set_later_counts_for_src() {
    assert_eq!(sandbox_after_load("f.src = '/two'"), "null /two far");
}

#[test]
fn a_sandbox_set_later_counts_for_location() {
    assert_eq!(sandbox_after_load("n.location = '/three'"), "null /three far");
}

#[test]
fn a_sandbox_set_later_counts_for_the_frame_itself() {
    assert_eq!(sandbox_after_load("n.go('/three')"), "null /three far");
}

#[test]
fn a_sandbox_set_later_counts_for_reload() {
    assert_eq!(sandbox_after_load("n.location.reload()"), "null /two far");
}

#[test]
fn a_sandbox_set_later_counts_for_back() {
    assert_eq!(sandbox_after_load("n.history.back()"), "null /one far");
}

/// A policy that the page gets later holds for where its frames go from then on.
#[test]
fn a_later_frame_src_counts_for_location() {
    let w = framing("", "<iframe id=f name=n src=/one></iframe>", |_| html("", &tells("tell(location.href)")));
    open(&w, "http://a.test/", |p| {
        p.hears("http://a.test http://a.test/one");
        p.eval("heard.length = 0; document.head.append(Object.assign(document.createElement('meta'),
            { httpEquiv: 'content-security-policy', content: \"frame-src 'self'\" })); 0");
        p.eval("n.location = 'http://b.test/no'; 0");
        p.linger();
        assert_eq!(times(&w, "http://b.test/no"), 0);
    });
}

/// An empty frame is under the sandbox of its element: with `allow-same-origin`
/// alone, the page may fill it, but no script of that runs.
#[test]
fn an_empty_sandboxed_frame_runs_no_script() {
    let w = framing("", "<iframe id=f sandbox=allow-same-origin></iframe><script>var ran = []</script>", |_| html("", ""));
    open(&w, "http://a.test/", |p| {
        p.eval("const d = f.contentDocument; d.open(); d.write('<script>parent.ran.push(1)</script>'); d.close();
            const s = d.createElement('script'); s.textContent = 'parent.ran.push(2)'; d.documentElement.append(s); 0");
        p.linger();
        assert_eq!(p.eval("ran.join()"), "");
    });
}

#[test]
fn an_empty_sandboxed_frame_has_an_origin_of_its_own() {
    let w = framing("", "<iframe id=f sandbox=allow-scripts></iframe>", |_| html("", ""));
    open(&w, "http://a.test/", |p| assert_eq!(p.eval("String(f.contentDocument)"), "null"));
}

/// ... and under the policy of the page.
#[test]
fn an_empty_frame_has_the_policy_of_the_page() {
    let page = "content-security-policy: script-src 'nonce-1'";
    let w = world(move |_| html(page, "<iframe id=f></iframe><script nonce=1>var ran = []</script>"));
    open(&w, "http://a.test/", |p| {
        p.eval("const d = f.contentDocument, s = d.createElement('script'); s.textContent = 'parent.ran.push(1)'; d.documentElement.append(s); 0");
        p.linger();
        assert_eq!(p.eval("ran.join()"), "", "inline script");
        assert_eq!(p.eval("(() => { try { return f.contentWindow.eval('1') } catch (e) { return e.name } })()"), "EvalError");
    });
}

/// `srcdoc` has the policy of the page, and a sandbox without scripts none.
#[test]
fn documents_in_the_page_have_its_policy() {
    let body = "<iframe id=f srcdoc='<script>parent.ran.push(1)</script><img src=x onerror=parent.ran.push(2)>'></iframe>
        <iframe id=g sandbox=allow-same-origin src=/in></iframe><script nonce=1>var ran = []</script>";
    let w = world(move |r| match path(r).as_str() {
        "in" => html("", "<body onload=parent.ran.push(3)><script>parent.ran.push(4)</script><p id=x onclick=parent.ran.push(5)>x"),
        _ => html("content-security-policy: script-src 'nonce-1'", body),
    });
    open(&w, "http://a.test/", |p| {
        p.until("String(g.contentDocument?.getElementById('x')?.textContent)", "x");
        p.eval("g.contentDocument.getElementById('x').click(); 0");
        p.linger();
        assert_eq!(p.eval("ran.join()"), "");
        assert_eq!(p.eval("(() => { try { return f.contentWindow.eval('1') } catch (e) { return e.name } })()"), "EvalError");
    });
}

#[test]
fn the_last_of_two_navigations_wins() {
    let w = framing("", "<iframe id=f name=n src=/one></iframe>", |_| html("", &tells("tell(location.pathname)")));
    open(&w, "http://a.test/", |p| {
        p.hears("http://a.test /one");
        p.eval("heard.length = 0; n.location = '/two'; n.location = '/three'; 0");
        p.linger();
        assert_eq!(p.eval("heard.at(-1) + ' ' + n.location.pathname"), "http://a.test /three /three");
    });
}

/// A server that does not answer keeps the frame from nothing else.
#[test]
fn a_silent_server_does_not_hold_the_frame() {
    let w = framing("", "<iframe id=f></iframe>", |r| {
        if r.url.ends_with("/slow") {
            std::thread::sleep(Duration::from_secs(4));
        }
        html("", &tells("tell(location.pathname)"))
    });
    open(&w, "http://a.test/", |p| {
        p.eval("f.src = 'http://b.test/slow'; 0");
        let end = Instant::now() + Duration::from_secs(2);
        while times(&w, "http://b.test/slow") == 0 && Instant::now() < end {
            p.s.run(Instant::now());
            std::thread::sleep(Duration::from_millis(2));
        }
        p.s.command(Command::Eval("f.src = '/two'; 0".into()), Instant::now());
        let end = Instant::now() + Duration::from_secs(2);
        while times(&w, "http://a.test/two") == 0 && Instant::now() < end {
            p.s.run(Instant::now());
            p.s.refresh();
            std::thread::sleep(Duration::from_millis(2));
        }
        assert_eq!(times(&w, "http://a.test/two"), 1);
    });
}

/// Back and forward decide anew, and an empty or failed frame is on no side.
#[test]
fn sides_of_history_blobs_and_failures() {
    let w = framing("", "<iframe id=f name=n src=/one></iframe><script>var ran = []</script>", |r| match r.url.as_str() {
        "http://b.test/refuses" => html("x-frame-options: deny", "secret"),
        "http://b.test/back" => html("", &tells(&format!("{REACH} tell('b ' + side()); setTimeout(() => history.back(), 50)"))),
        _ => html("", &tells(&format!("{REACH} tell(location.pathname + ' ' + side())"))),
    });
    open(&w, "http://a.test/", |p| {
        p.hears("http://a.test /one near");
        p.eval("heard.length = 0; n.location = 'http://b.test/back'; 0");
        p.hears("http://a.test /one near; http://b.test b far");
        // Neither blobs nor javascript: URLs run with the origin of someone else.
        for to in ["'javascript:top.postMessage(1)'", "URL.createObjectURL(new Blob(['<script>top.postMessage(2, \"*\")</script>'], { type: 'text/html' }))"] {
            p.eval("heard.length = 0; f.src = 'http://b.test/x'; 0");
            p.hears("http://b.test /x far");
            p.eval(&format!("heard.length = 0; n.location = {to}; 0"));
            p.linger();
            assert_eq!(p.eval("heard.join()"), "");
        }
        p.eval("f.src = 'http://b.test/refuses'; 0");
        p.linger();
        assert!(!p.eval("(() => { try { return f.contentDocument?.documentElement.outerHTML + '' } catch (e) { return e.name } })()").contains("secret"));
        p.eval("heard.length = 0; f.src = '/two'; 0");
        p.hears("http://a.test /two near");
        // `document.open` changes nothing about whose the document is.
        p.eval("const d = f.contentDocument; d.open(); d.write('<p id=w>written</p>'); d.close(); 0");
        assert_eq!(p.eval("[f.contentDocument === d, n.origin, n.parent === window].join()"), "true,http://a.test,true");
        p.eval("f.src = 'about:blank'; 0");
        p.linger();
        assert_eq!(p.eval("f.contentDocument.body?.textContent ?? ''"), "");
    });
}

// ----- 2. origins -----

#[test]
fn which_origins_are_the_same() {
    let w = world(|r| {
        let own = tells(&format!("{REACH} tell(side())"));
        if path(r) == "x" { html("", &own) } else { html("", &format!("{HEAR}<iframe id=f></iframe>")) }
    });
    for (page, frame, near) in [
        ("http://a.test/", "http://a.test:80/x", true),
        ("http://a.test/", "http://A.TEST/x", true),
        ("http://a.test/", "http://u:p@a.test/x", true),
        ("http://a.test/", "http://a.test./x", false),
        ("http://a.test/", "http://a.test:8080/x", false),
        ("http://a.test/", "http://www.a.test/x", false),
        ("http://a.test:8080/", "http://a.test:8080/x", true),
        ("http://93.184.216.34/", "http://0x5db8d822/x", true),
        ("http://93.184.216.34/", "http://93.184.216.35/x", false),
    ] {
        open(&w, page, |p| {
            p.eval(&format!("f.src = '{frame}'; 0"));
            p.until("heard.length", "1");
            let heard = p.eval("heard.join()");
            assert_eq!(heard.ends_with("near"), near, "{page} {frame}: {heard}");
        });
    }
    // Opaque ones are only equal to themselves.
    let boxed = "<iframe id=x srcdoc='<title>x</title>'></iframe><iframe id=y sandbox='allow-scripts allow-same-origin' srcdoc=y></iframe><script>
        onload = () => tell(origin + ' ' + [x, y].map(f => { try { return f.contentDocument.URL ? 1 : 0 } catch { return 0 } }).join())</script>";
    let w = framing("", "<iframe sandbox=allow-scripts src=/box></iframe><iframe sandbox=allow-scripts src=/box></iframe>", move |_| {
        html("", &format!("{}{boxed}", tells("0")))
    });
    open(&w, "http://a.test/", |p| {
        p.until("heard.length", "2");
        assert_eq!(p.eval("heard.join()"), "null null 0,0,null null 0,0", "a sandbox holds for all that is in it, each with an origin of its own");
    });
}

// ----- 3. and 4. reach and messages -----

/// What the page kept of a frame says nothing about the next document in it.
#[test]
fn what_was_kept_of_a_frame() {
    let w = framing("", "<iframe id=f name=n src=/one></iframe>", |r| match r.url.as_str() {
        "http://a.test/one" => html("", "<title>one</title><script>var secret = 'one'; var read = () => document.title + location.href + parent.length</script>"),
        _ => html("", &tells("var secret = 'b'; document.title = 'of b'; tell('b')")),
    });
    open(&w, "http://a.test/", |p| {
        p.until("String(n.read?.())", "onehttp://a.test/one1");
        p.eval("var kept = { win: n, doc: n.document, read: n.read, ev: n.eval, fun: n.Function, loc: n.location, get: Object.getOwnPropertyDescriptor(n, 'secret') }; 0");
        for (leave, wait) in [("f.src = 'http://b.test/two'", "heard.length > 0"), ("f.remove()", "true")] {
            p.eval(&format!("heard.length = 0; {leave}; 0"));
            p.until(wait, "true");
            for what in ["kept.win.secret", "kept.win.document.title", "kept.doc.title + kept.doc.URL", "kept.read()", "kept.ev('secret + document.title')",
                "kept.fun('return document.title + location.href')()", "kept.loc.href", "kept.doc.defaultView.secret", "kept.win[0]"] {
                let got = p.eval(&format!("(() => {{ try {{ return String({what}) }} catch (e) {{ return e.name }} }})()"));
                assert!(!got.contains("of b") && !got.contains("b.test") && got != "b", "{leave}: {what} is {got}");
            }
        }
        assert_eq!(p.eval("[kept.win.closed, length].join()"), "true,0");
    });
}

/// A message is for the document that was there when it was sent.
#[test]
fn messages_in_flight() {
    let listen = "onmessage = e => tell(location.host + ' got ' + e.data + ' from ' + e.origin + ' ' + (e.source === parent)); tell('ready')";
    let w = framing("", "<iframe id=f name=n src=/one></iframe>", move |_| html("", &tells(listen)));
    open(&w, "http://a.test/", |p| {
        p.hears("http://a.test ready");
        for (from, to) in [("http://a.test", "http://b.test"), ("http://b.test", "http://a.test"), ("http://a.test", "http://a.test")] {
            p.eval(&format!("heard.length = 0; n.postMessage('yes', '{from}'); n.postMessage('no', '{}'); 0", if from == "http://a.test" { "http://b.test" } else { "http://a.test" }));
            p.hears(&format!("{from} {} got yes from http://a.test true", &from[7..]));
            // Meant for the old one, sent before and while the other comes.
            p.eval(&format!("heard.length = 0; f.src = '{to}/next'; var go = i => {{ n.postMessage('late ' + i, '{from}'); if (i < 40) setTimeout(go, 2, i + 1) }}; go(0); 0"));
            p.until("heard.some(h => h.endsWith('ready'))", "true");
            p.linger();
            if from != to {
                assert!(!p.eval("heard.join()").contains(&format!("{} got late", &to[7..])), "{from} to {to}: {}", p.eval("heard.join()"));
            }
        }
    });
}

/// Of all documents of an engine, the one that has written is the source.
#[test]
fn who_has_written() {
    let nest = "<iframe id=x srcdoc='<script>top.postMessage(\"inner\", \"*\")</script>'></iframe><script>top.postMessage('outer', '*')</script>";
    let page = "<!doctype html><script>const got = []; onmessage = e => got.push([e.data, e.origin, e.source === frames[0], e.source === frames[0][0]].join())</script><iframe src=http://b.test/></iframe>";
    let w = world(move |r| if r.url.contains("b.test") { html("", nest) } else { html("", page) });
    open(&w, "http://a.test/", |p| {
        p.until("got.sort().join('; ')", "inner,http://b.test,false,true; outer,http://b.test,true,false");
    });
}

// ----- 5. cookies, storage, headers -----

/// Same frames, whose navigations are asked for by script of another document
/// of the engine: the referrer is that of who asks.
fn referrer_of_a_led_frame(page: &'static str, how: &str) -> String {
    let w = framing(page, "<iframe id=f name=n src=/one></iframe><iframe name=other src=http://b.test/in></iframe>", |r| match r.url.as_str() {
        "http://a.test/one" => html("referrer-policy: unsafe-url", "<iframe name=in src=http://b.test/in></iframe>"),
        _ => html("", &tells("tell('here')")),
    });
    open(&w, "http://a.test/", |p| {
        p.until("String(n.document.readyState + n.length)", "complete1");
        p.linger();
        p.eval(&format!("{how}; 0"));
        let end = Instant::now() + Duration::from_secs(5);
        loop {
            p.settle();
            if let Some(r) = w.outside.log.lock().unwrap().iter().find(|r| r.url.ends_with("/led")) {
                return r.header("referer").to_owned();
            }
            assert!(Instant::now() < end, "nobody came");
        }
    })
}

#[test]
fn the_page_leads_a_frame_of_its_origin() {
    assert_eq!(referrer_of_a_led_frame("", "n.location = '/led'"), "http://a.test/");
}

#[test]
fn the_page_leads_a_frame_and_keeps_its_policy() {
    assert_eq!(referrer_of_a_led_frame("referrer-policy: no-referrer", "n.location = 'http://b.test/led'"), "-");
}

#[test]
fn a_guest_leads_a_frame_of_another_origin() {
    assert_eq!(
        referrer_of_a_led_frame("referrer-policy: no-referrer", "n.setTimeout(\"frames[0].location = 'http://b.test/led'\")"),
        "http://a.test/one"
    );
}

#[test]
fn the_page_leads_a_frame_beside_a_guest() {
    assert_eq!(
        referrer_of_a_led_frame("referrer-policy: no-referrer", "setTimeout(() => { other.location = 'http://b.test/led' })"),
        "-"
    );
}

const DATABASE: &str = "const base = (put) => new Promise((done) => {
      const r = indexedDB.open('d', 1); r.onerror = () => done('error');
      r.onupgradeneeded = () => r.result.createObjectStore('s');
      r.onsuccess = () => {
        const t = r.result.transaction('s', 'readwrite'), s = t.objectStore('s');
        const g = s.get('k'); g.onsuccess = () => { if (put) s.put(put, 'k') };
        // Not before, or the page may be gone before it is written.
        t.oncomplete = () => done(g.result);
      };
    });
    const swap = async (put) => { const l = localStorage.getItem('k'); if (put) localStorage.setItem('k', put); return (await base(put)) + '/' + l };";

/// Databases and `localStorage` belong to an origin within the site of the page
/// at the top.
#[test]
fn storage_is_kept_apart_by_origin_and_top_site() {
    let own = tells(&format!("{DATABASE} swap(location.search.slice(1)).then(v => tell(location.pathname + ' ' + v))"));
    let nest = format!("{}<iframe src=http://a.test/within?w></iframe>", tells("0"));
    let w = world(move |r| match path(r).as_str() {
        "" => html("", &format!("{HEAR}<script>{DATABASE}</script><iframe id=f></iframe>")),
        "nest" => html("", &nest),
        _ => html("", &own),
    });
    let frame = |p: &mut Page, src: &str| {
        p.eval(&format!("heard.length = 0; f.src = '{src}'; 0"));
        p.until("heard.length", "1");
        p.eval("heard.join()")
    };
    open(&w, "http://a.test/", |p| {
        p.eval("var got; swap('top').then(v => { got = v }); 0");
        p.until("String(got)", "undefined/null");
        // A frame of the page's origin has what the page has.
        assert_eq!(frame(p, "/guest?guest"), "http://a.test /guest top/top");
        // Another port, a subdomain and another site have not.
        assert_eq!(frame(p, "http://a.test:81/port?p"), "http://a.test:81 /port undefined/null");
        assert_eq!(frame(p, "http://www.a.test/sub?s"), "http://www.a.test /sub undefined/null");
        assert_eq!(frame(p, "http://b.test/third?under-a"), "http://b.test /third undefined/null");
        // Nor has the origin of the page itself, inside of another site.
        assert_eq!(frame(p, "http://b.test/nest"), "http://a.test /within undefined/null");
        p.eval("got = 0; swap().then(v => { got = v }); 0");
        p.until("String(got)", "guest/guest");
    });
    // The site as a page of its own, and in a page of a third one. `localStorage`
    // ends with the page.
    open(&w, "http://b.test/", |p| {
        assert_eq!(frame(p, "/own?own"), "http://b.test /own undefined/null");
    });
    open(&w, "http://c.test/", |p| {
        assert_eq!(frame(p, "http://b.test/third?under-c"), "http://b.test /third undefined/null");
    });
    open(&w, "http://a.test/", |p| {
        let heard = frame(p, "http://b.test/third");
        assert!(heard.starts_with("http://b.test /third under-a/"), "it lasts where it belongs: {heard}");
    });
    // Without an origin there is nothing to keep.
    let w = framing("", "<script>localStorage.setItem('k', 'page')</script><iframe sandbox=allow-scripts src=/box></iframe><iframe sandbox=allow-scripts src=/box></iframe>", |_| {
        html("", &tells("let r; try { r = localStorage.getItem('k'); localStorage.setItem('k', 1) } catch { r = null } try { indexedDB.open('d'); r += ' open' } catch (e) { r += ' ' + e.name } tell(r)"))
    });
    open(&w, "http://a.test/", |p| p.hears("null null SecurityError; null null SecurityError"));
}

/// The cookies of a third party: one jar for each site of the page.
#[test]
fn cookies_are_kept_apart_by_top_site() {
    let say = tells("document.cookie = 'js' + location.search.slice(1) + '=1'; tell(document.cookie)");
    let nest = format!("{}<iframe src=http://b.test/inner?i></iframe><iframe src=http://a.test/within?w></iframe>", tells("0"));
    let w = world(move |r| {
        let query = r.url.split_once('?').map_or("", |q| q.1);
        let set = format!("set-cookie: open{query}=1\nset-cookie: hidden{query}=1; HttpOnly\nset-cookie: strict{query}=1; SameSite=Strict");
        match path(r).as_str() {
            "?top" => html(&set, &format!("{HEAR}<iframe id=f></iframe>")),
            "nest?n" => html(&set, &nest),
            _ => html(&set, &say),
        }
    });
    let sent = |url: &str| w.outside.log.lock().unwrap().iter().rev().find(|r| r.url == url).unwrap().header("cookie").to_owned();
    let has = |cookies: &str, name: &str| cookies.split("; ").any(|c| c == format!("{name}=1"));
    open(&w, "http://b.test/?top", |_| ());
    open(&w, "http://a.test/?top", |p| {
        // The same origin: the cookies of the page, HttpOnly ones only for the server.
        p.eval("f.src = '/guest?g'; 0");
        p.until("heard.length", "1");
        let (heard, got) = (p.eval("heard[0]"), sent("http://a.test/guest?g"));
        assert!(has(&got, "hiddentop") && has(&got, "stricttop"), "{got}");
        assert!(heard.contains("opentop") && heard.contains("jsg") && !heard.contains("hidden"), "{heard}");
        assert!(p.eval("document.cookie").contains("jsg"));
        // A third party: neither what it has as a page, nor what the page has.
        p.eval("heard.length = 0; f.src = 'http://b.test/third?t'; 0");
        p.until("heard.length", "1");
        let (heard, got) = (p.eval("heard[0]"), sent("http://b.test/third?t"));
        assert!(!got.contains("top"), "{got}");
        assert!(!heard.contains("top") && !heard.contains("jsg") && !heard.contains("hidden"), "{heard}");
        // What is in it: its own guest shares the jar, the origin of the page
        // has another one there than at the top.
        p.eval("heard.length = 0; f.src = 'http://b.test/nest?n'; 0");
        p.until("heard.length", "2");
        let (inner, within) = (sent("http://b.test/inner?i"), sent("http://a.test/within?w"));
        assert!(!inner.contains("top"), "{inner}");
        assert!(!within.contains("top") && !within.contains("jsg") && !within.contains("openg"), "{within}");
        assert!(!p.eval("document.cookie").contains("jsw"), "nor does it write them");
    });
    // Another site around it.
    open(&w, "http://c.test/?top", |p| {
        p.eval("f.src = 'http://b.test/third?c'; 0");
        p.until("heard.length", "1");
        assert_eq!(sent("http://b.test/third?c"), "-");
        assert!(!p.eval("heard[0]").contains("jst"));
    });
    let mine = w.jar.cookies_for_script(&"http://b.test/".parse().unwrap()).unwrap_or_default();
    assert_eq!(mine, "opentop=1; stricttop=1", "nothing of a frame is in the profile");
}

/// Each document of an engine has its own policy, also for calls from others.
#[test]
fn policies_of_guests_are_their_own() {
    let w = framing("content-security-policy: connect-src 'self'", "<iframe id=f name=n src=/strict></iframe><iframe name=m src=/free></iframe>", |r| {
        match path(r).as_str() {
            "strict" => html("content-security-policy: connect-src 'none'; script-src 'unsafe-inline'", &tells("tell('strict')")),
            "free" => html("", &tells("tell('free')")),
            _ => open_to_all("text/plain", "x"),
        }
    });
    open(&w, "http://a.test/", |p| {
        p.hears("http://a.test free; http://a.test strict");
        p.eval("var got = []; const say = (n, q) => q.then(() => got.push(n + 1), () => got.push(n + 0));
            say('strict', n.fetch('/s')); say('free', m.fetch('http://b.test/f')); say('page', fetch('http://b.test/p')); say('own', fetch('/o')); 0");
        p.until("got.sort().join()", "free1,own1,page0,strict0");
        assert_eq!((times(&w, "http://a.test/s"), times(&w, "http://b.test/p")), (0, 0));
        assert_eq!(p.eval("[n, m].map(w => { try { return w.eval('1') } catch (e) { return e.name } }).join()"), "EvalError,1");
        let log = w.outside.take();
        assert_eq!(log.iter().find(|r| r.url.ends_with("/f")).unwrap().header("referer"), "http://a.test/");
    });
}

/// A sandbox that asks for a click before the page is led away.
#[test]
fn a_sandboxed_guest_needs_a_click_to_leave() {
    let flags = "allow-scripts allow-same-origin allow-top-navigation-by-user-activation";
    let body = format!("<iframe sandbox='{flags}' src=/in></iframe>");
    let w = framing("", Box::leak(body.into_boxed_str()), |_| html("", &tells("tell('in'); top.location = 'http://c.test/away'")));
    open(&w, "http://a.test/", |p| {
        p.hears("http://a.test in");
        p.linger();
        assert_eq!(p.leaves().map(|to| to.url), None);
    });
}

/// A click in another document of the engine is none in the sandboxed guest; one
/// in the guest itself lets it lead the page away, with its own referrer.
#[test]
fn only_a_click_in_the_guest_counts() {
    let flags = "allow-scripts allow-same-origin allow-top-navigation-by-user-activation";
    let body = format!("<style>* {{ margin: 0 }} iframe {{ display: block; border: 0; width: 300px; height: 100px }}</style>
        <iframe src=/beside></iframe><iframe sandbox='{flags}' src=/in></iframe>");
    let say = tells("var clicks = 0; onmousedown = () => { clicks++ }; var go = to => { top.location = to }; tell(location.pathname)");
    let w = framing("", Box::leak(body.into_boxed_str()), move |_| html("", &format!("<body style='height:100px'>{say}")));
    open(&w, "http://a.test/", |p| {
        p.hears("http://a.test /beside; http://a.test /in");
        let click = |p: &mut Page, y: f32| {
            for kind in [MouseKind::Move, MouseKind::Down(1), MouseKind::Up(1)] {
                p.s.command(Command::Mouse { kind, point: (20.0, y), mods: Mods::default() }, p.now);
            }
            p.linger();
        };
        let go = "frames[1].setTimeout(\"go('http://c.test/away')\"); 0";
        // In the page, and in the guest beside it.
        click(p, 350.0);
        click(p, 50.0);
        assert_eq!(p.eval("frames[0].clicks + ' ' + frames[1].clicks"), "1 0");
        p.eval(go);
        p.linger();
        assert_eq!(p.leaves().map(|to| to.url), None);
        click(p, 150.0);
        assert_eq!(p.eval("frames[1].clicks"), "1");
        p.eval(go);
        p.linger();
        let to = p.leaves().expect("it was clicked");
        assert_eq!((to.url.as_str(), to.initiator.unwrap().url.as_str()), ("http://c.test/away", "http://a.test/in"));
    });
}

/// Without an origin, there is no storage at all; not even an empty one.
#[test]
fn storage_without_an_origin_throws() {
    let ask = "tell(['localStorage', 'sessionStorage'].map(n => { try { return typeof window[n] } catch (e) { return e.name } }).join() + ' ' + typeof Storage)";
    let w = framing("", "<iframe sandbox=allow-scripts src=/box></iframe><iframe src=/free></iframe>", move |_| html("", &tells(ask)));
    open(&w, "http://a.test/", |p| p.hears("http://a.test object,object function; null SecurityError,SecurityError function"));
}

/// A frame that is emptied again is under what its element says by then.
#[test]
fn an_emptied_frame_is_sandboxed_anew() {
    let w = framing("", "<iframe id=f src=/one></iframe><script>var ran = []</script>", |_| html("", &tells("tell('one')")));
    open(&w, "http://a.test/", |p| {
        p.hears("http://a.test one");
        p.eval("f.sandbox = 'allow-same-origin'; f.src = 'about:blank'; 0");
        p.linger();
        p.eval("const d = f.contentDocument, s = d.createElement('script'); s.textContent = 'parent.ran.push(1)'; d.documentElement.append(s); 0");
        assert_eq!(p.eval("ran.join()"), "");
        p.eval("f.sandbox = 'allow-scripts'; f.src = '/one'; heard.length = 0; 0");
        p.hears("null one");
        p.eval("f.removeAttribute('src'); 0");
        p.linger();
        assert_eq!(p.eval("String(f.contentDocument)"), "null");
        // And without one, script runs in it again.
        p.eval("f.removeAttribute('sandbox'); f.src = '/one'; heard.length = 0; 0");
        p.hears("http://a.test one");
        p.eval("f.src = 'about:blank'; 0");
        p.linger();
        p.eval("{ const d = f.contentDocument, s = d.createElement('script'); s.textContent = 'parent.ran.push(2)'; d.documentElement.append(s) } 0");
        assert_eq!(p.eval("ran.join()"), "2");
    });
}

// ----- 6. the end -----

/// Guests end while the document around them is still whole, the innermost
/// first, and the page ends last.
#[test]
fn guests_end_before_the_page() {
    let say = |name: &str| format!("<script>onpagehide = () => {{ top.ends.push('{name} ' + document.URL.split('/')[3] + (parent.document.body ? '' : ' alone')) }}</script>");
    let (outer, inner) = (say("outer") + "<iframe src=/inner></iframe>", say("inner"));
    let page = "<script>var ends = []; onpagehide = () => navigator.sendBeacon('/ends', ends.join())</script><iframe id=f src=/outer></iframe>";
    let w = world(move |r| match path(r).as_str() {
        "outer" => html("", &outer),
        "inner" => html("", &inner),
        _ => html("", page),
    });
    let mut arrived = Arrived::fetch(&w.client, &Navigation::to("http://a.test/"), SessionOptions::default()).unwrap();
    let s = PageSession::open(&mut arrived, None, None, true, &Cancel::default()).unwrap();
    let mut p = Page { s, now: Instant::now(), updates: Vec::new() };
    p.until("String(f.contentDocument?.readyState) + frames[0]?.[0]?.document.readyState + (frames[0]?.[0]?.onpagehide !== null)", "completecompletetrue");
    p.s.close();
    let end = Instant::now() + Duration::from_secs(5);
    loop {
        if let Some(r) = w.outside.log.lock().unwrap().iter().find(|r| r.url.ends_with("/ends")) {
            assert_eq!(r.body, "inner inner,outer outer");
            break;
        }
        assert!(Instant::now() < end, "the page says nothing at its end");
        std::thread::sleep(Duration::from_millis(5));
    }
    // Dropped without a word, with guests in every state, it ends as well.
    for wait in [0, 5, 20, 60] {
        let mut arrived = Arrived::fetch(&w.client, &Navigation::to("http://a.test/"), SessionOptions::default()).unwrap();
        let mut s = PageSession::open(&mut arrived, None, None, true, &Cancel::default()).unwrap();
        let end = Instant::now() + Duration::from_millis(wait);
        while Instant::now() < end {
            s.run(Instant::now());
        }
        drop(s);
    }
}

/// Frames that take themselves or those around them away while they run.
#[test]
fn frames_that_end_themselves() {
    for how in [
        "frameElement.remove()",
        "parent.frameElement.remove()",
        "parent.document.open()",
        "top.document.body.textContent = ''",
        "frameElement.src = 'http://b.test/'",
        "frameElement.srcdoc = 'x'; frameElement.remove(); parent.document.body.append(frameElement ?? '')",
        "const e = frameElement; e.removeAttribute('src'); e.srcdoc = 'new'",
        "const e = frameElement, b = top.document.body; b.append(e)",
        "location.reload(); parent.location.reload(); frameElement.remove()",
        "const e = parent.frameElement; e.src = '/x'; e.remove(); top.document.body.append(e)",
    ] {
        for when in ["RUN", "setTimeout(() => { RUN })", "onload = () => { RUN }", "onpagehide = () => { RUN }; parent.location = '/x'",
            "new ResizeObserver(() => { RUN }).observe(document.documentElement)", "Promise.resolve().then(() => { RUN })", "fetch('/x').then(() => { RUN })"] {
            let script = format!("<body>in<script>if (!top.done) {{ top.done = 1; {} }}</script>", when.replace("RUN", how));
            let w = world(move |r| match path(r).as_str() {
                "" if r.url.contains("a.test") => html("", "<body><script>var after = 0</script><iframe src=/mid></iframe>"),
                "mid" => html("", "<body><iframe src=/in></iframe>"),
                "in" => html("", &script),
                _ => html("", "<body>x"),
            });
            open(&w, "http://a.test/", |p| {
                p.until("String(top.done)", "1");
                p.settle();
                assert_eq!(p.eval("after + 1"), "1", "{how} {when}");
            });
        }
    }
}

/// Observers and handlers of a guest that is gone stay silent, also those that
/// it has put into the page.
#[test]
fn observers_end_with_their_frame() {
    let busy = "<body><script>const say = () => { parent.ticks++ };
        new MutationObserver(say).observe(document, { attributes: true, subtree: true });
        new ResizeObserver(say).observe(document.documentElement);
        const w = new EventTarget(); w.addEventListener('x', say);
        parent.kept = () => { document.documentElement.setAttribute('x', Math.random()); w.dispatchEvent(new Event('x')) };
        parent.late = () => new Promise(done => setTimeout(done, 60)).then(() => { document.body.append('x'); fetch('/late') })</script>";
    let w = framing("", "<script>var ticks = 0, kept, late</script><iframe id=f src=/busy></iframe>", move |_| html("", busy));
    open(&w, "http://a.test/", |p| {
        p.until("typeof kept", "function");
        p.eval("late(); f.remove(); 0");
        p.settle();
        p.eval("ticks = 0; try { kept() } catch {} 0");
        p.linger();
        assert_eq!(times(&w, "http://a.test/late"), 0);
        assert_eq!(p.eval("frames.length"), "0");
    });
}

/// Only the last of many navigations of one task is worth a request.
#[test]
fn many_navigations_are_one() {
    let w = framing("", "<iframe id=f name=n src=http://b.test/one></iframe>", |_| html("", &tells("tell(location.pathname)")));
    open(&w, "http://a.test/", |p| {
        p.hears("http://b.test /one");
        p.eval("for (let i = 0; i < 200; i++) n.location = 'http://b.test/' + i; 0");
        let end = Instant::now() + Duration::from_secs(3);
        while Instant::now() < end && times(&w, "http://b.test/199") == 0 {
            p.s.run(Instant::now());
            std::thread::sleep(Duration::from_millis(1));
        }
        // The server has seen the request; the answer still has to run.
        p.until("heard.at(-1)", "http://b.test /199");
        let hits = w.outside.take().iter().filter(|r| r.url.contains("b.test/")).count();
        assert!(hits < 20, "{hits} requests");
    });
}
