//! An independent review of empty frames that script fills, of files in forms, and of layout for scripts.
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

fn filled(headers: &'static str, body: &str) -> World {
    framing(headers, body, |r| match r.url.rsplit('/').next().unwrap_or("") {
        "next" => html("", "<body>next<script>parent.said.push('next')</script>"),
        _ => html("", "x"),
    })
}

/// MB that this process has in use, compressed or not.
fn footprint() -> usize {
    let out = std::process::Command::new("top").args(["-l", "1", "-stats", "mem", "-pid", &std::process::id().to_string()]).output().unwrap();
    let text = String::from_utf8_lossy(&out.stdout).into_owned();
    let last = text.trim().lines().last().unwrap().trim_end_matches(['+', '-']).to_owned();
    let number: usize = last.trim_end_matches(char::is_alphabetic).parse().unwrap();
    if last.ends_with('G') { number << 10 } else { number }
}

/// `load` comes while the element is inserted, so its handler can insert
/// another one. That ends like any other endless recursion.
#[test]
fn frames_that_insert_frames_come_to_an_end() {
    let w = filled("", "<p id=p>");
    at(&w.client, |p| {
        let got = p.eval("var n = 0; { const add = () => { n++; const f = document.createElement('iframe'); f.onload = add; document.body.append(f) }; try { add() } catch (e) { heard.push(e.name) } } n > 10");
        assert_eq!(got, "true");
        assert_eq!(p.eval("p.isConnected"), "true");
    });
}

/// The handler of `load` may do anything with the frame.
#[test]
fn a_frame_may_go_while_it_is_inserted() {
    let w = filled("", "<div id=d></div><script>var said = []</script>");
    at(&w.client, |p| {
        w.outside.take();
        p.eval("var add = (onload) => { const f = document.createElement('iframe'); f.onload = () => { f.onload = null; onload(f) }; d.append(f); return f };
            add(f => f.remove());
            add(f => { f.contentDocument.body.innerHTML = '<img src=/removed>'; f.remove() });
            add(f => { f.contentDocument.body.innerHTML = '<p>x'; f.src = '/next' });
            add(f => { f.contentDocument.body.innerHTML = '<p>x'; f.contentWindow.location = '/next?2' });
            add(f => { f.remove(); d.append(f); f.contentDocument.body.innerHTML = '<img src=/again>' });
            add(f => { f.contentDocument.write('<img src=/written>'); f.contentDocument.close(); }); 0");
        p.until("said.filter(h => h === 'next').length", "1");
        p.linger();
        let urls = w.outside.urls();
        assert!(urls.contains(&"GET http://a.test/again".into()) && urls.contains(&"GET http://a.test/written".into()), "{urls:?}");
        assert!(urls.contains(&"GET http://a.test/next?2".into()) && !urls.contains(&"GET http://a.test/removed".into()), "{urls:?}");
        assert_eq!(p.eval("frames.length"), "4");
    });
}

/// A frame that has a session can be emptied and filled again.
#[test]
fn a_filled_frame_can_be_filled_again() {
    for (how, again) in [
        ("navigated", "f.src = '/next'"),
        ("emptied", "f.src = 'about:blank'"),
    ] {
        let w = filled("", "<iframe id=f></iframe><div id=d></div>");
        at(&w.client, |p| {
            p.eval("window.f = document.getElementById('f'); f.contentDocument.body.innerHTML = '<img src=/one>'; 0");
            p.linger();
            assert!(w.outside.urls().contains(&"GET http://a.test/one".into()), "{how}");
            p.eval(&format!("{again}; 0"));
            p.linger();
            if how == "navigated" {
                p.eval("f.removeAttribute('src'); f.src = ''; 0");
                p.linger();
            }
            assert_eq!(p.eval("f.contentDocument.querySelectorAll('img').length"), "0", "{how}");
            p.eval("f.contentDocument.body.innerHTML = '<img src=/two>'; 0");
            p.linger();
            let urls = w.outside.urls();
            assert_eq!(urls.iter().filter(|u| u.ends_with("/two")).count(), 1, "{how}: {urls:?}");
        });
    }
}

/// Origin, storage and cookies of a filled frame are those of the page, as in
/// one whose text is in `srcdoc`.
#[test]
fn a_filled_frame_has_the_storage_of_its_page() {
    let w = filled("set-cookie: h=1; HttpOnly\nset-cookie: c=2", "<iframe id=f></iframe><iframe id=g srcdoc='<p>x'></iframe>");
    let options = SessionOptions { script_cookies: Some(w.jar.clone()), ..SessionOptions::default() };
    visit_with(&w.client, &Navigation::to("http://a.test/"), options, |p| {
        p.eval("localStorage.k = 'v'; f.contentDocument.body.innerHTML = '<p>x'; 0");
        p.linger();
        let ask = |f: &str| format!("[{f}.contentWindow.origin, {f}.contentWindow.localStorage.k, {f}.contentDocument.cookie, {f}.contentDocument.baseURI, {f}.contentDocument.referrer].join()");
        println!("page {} frame {} srcdoc {}", p.eval("document.cookie"), p.eval(&ask("f")), p.eval(&ask("g")));
        assert_eq!(p.eval(&ask("f")), p.eval(&ask("g")));
        assert!(!p.eval("f.contentDocument.cookie").contains("h="));
        w.outside.take();
        p.eval("var got; f.contentWindow.fetch('/x', { method: 'POST' }).then(r => got = r.status); 0");
        p.until("got", "200");
        let all = w.outside.take();
        let last = all.last().unwrap();
        assert_eq!((last.header("origin"), last.header("referer")), ("http://a.test", "http://a.test/"));
        assert!(last.header("cookie").contains("h=1"), "{last:?}");
    });
}

/// What is around the page binds what script writes into its frames: the
/// sandbox of the document, also in frames in frames.
#[test]
fn a_filled_frame_has_the_sandbox_around_it() {
    let w = framing("", "<iframe src=/boxed sandbox='allow-scripts allow-same-origin'></iframe><script>var said = []</script>", |r| match r.url.as_str() {
        "http://a.test/boxed" => html("", "<iframe id=f></iframe><script>
            onerror = (m) => parent.said.push(m); const fill = (w) => { const d = w.document; d.body.innerHTML = '<iframe></iframe><form action=/form></form><form target=_blank action=/tab></form><a href=/top target=_top>a</a>'; return d };
            const d = fill(f.contentWindow); let e;
            const act = (d) => { for (const f of d.forms) f.submit(); d.querySelector('a').click(); d.defaultView.open('/open') };
            act(d); setTimeout(() => { e = fill(d.querySelector('iframe').contentWindow); act(d); act(e) }, 100); setTimeout(() => { act(d); act(e); parent.said.push('done') }, 300)</script>"),
        _ => html("", "x"),
    });
    at(&w.client, |p| {
        p.until("said.join()", "done");
        p.linger();
        let urls = w.outside.urls();
        assert_eq!(urls, ["GET http://a.test/", "GET http://a.test/boxed"]);
        assert!(p.leaves().is_none());
    });
}

/// A policy written into the frame counts at once, also if its element is gone
/// before the frame has a session.
#[test]
fn a_policy_that_was_taken_out_again_still_counts() {
    let w = filled("", "<iframe id=f></iframe>");
    at(&w.client, |p| {
        w.outside.take();
        let meta = "const m = f.contentDocument.createElement('meta'); m.httpEquiv = 'content-security-policy'; m.content = \"img-src 'none'\"; f.contentDocument.head.append(m); m.remove();";
        p.eval(&format!("{{ f.contentDocument.body.innerHTML = '<p>x'; {meta} f.contentDocument.body.innerHTML = '<img src=/one>' }} 0"));
        p.linger();
        p.eval("f.contentDocument.body.append(Object.assign(f.contentDocument.createElement('img'), { src: '/two' })); 0");
        p.linger();
        assert_eq!(w.outside.urls(), Vec::<String>::new());
    });
}

/// The same if it comes between the task that fills the frame and its session,
/// from the page or from another frame.
#[test]
fn a_policy_that_comes_before_the_session_counts() {
    let meta = "{ const m = f.contentDocument.createElement('meta'); m.httpEquiv = 'content-security-policy'; m.content = \"img-src 'none'\"; f.contentDocument.head.append(m); m.remove() } 0";
    let mut late = Vec::new();
    for how in ["", "r", "rr", "u", "ur", "ru", "e", "er", "re", "guest", "control"] {
        let w = filled("", "<iframe id=g></iframe><iframe id=f></iframe>");
        at(&w.client, |p| {
            w.outside.take();
            let now = p.now;
            if how == "guest" {
                // The script in the first frame runs when that gets its session.
                p.eval(&format!("window.act = () => {{ {} }}; f.contentDocument.body.innerHTML = '<p>x'; g.contentDocument.body.innerHTML = '<p>x';
                    g.contentDocument.body.innerHTML = '<input autofocus onfocus=parent.act()>';
                    g.contentWindow.setTimeout('parent.act()', 0); for (const end = Date.now() + 30; Date.now() < end;); 0", meta.trim_end_matches(" 0")));
            } else {
                p.s.command(Command::Eval("f.contentDocument.body.innerHTML = '<p>x'; 0".into()), now);
                for step in how.chars().take(2) {
                    match step {
                        'r' => drop(p.s.refresh()),
                        'u' => p.s.run(now),
                        _ => p.s.command(Command::Eval("0".into()), now),
                    }
                }
                p.s.command(Command::Eval(if how == "control" { "0" } else { meta }.into()), now);
                p.settle();
            }
            p.linger();
            p.eval("f.contentDocument.body.append(Object.assign(f.contentDocument.createElement('img'), { src: '/two' })); 0");
            p.linger();
            if !w.outside.urls().is_empty() {
                late.push(how);
            }
        });
    }
    assert_eq!(late, ["control"], "the policy is lost");
}

/// Files made by script in an empty frame have the limit that others have.
#[test]
fn files_in_an_empty_frame_have_a_limit() {
    let w = filled("", "<iframe id=f></iframe>");
    at(&w.client, |p| {
        let mut more = |window: &str| {
            let before = footprint();
            p.eval(&format!("{{ const W = {window}, D = W.document, one = new W.File([new Uint8Array(32 << 20).fill(7)], 'n'), t = new W.DataTransfer(); t.items.add(one); W.keep = [];
                for (let i = 0; i < 40; i++) {{ const u = D.createElement('input'); u.type = 'file'; u.files = t.files; W.keep.push(u) }} }} 0"));
            footprint().saturating_sub(before)
        };
        let (page, frame) = (more("window"), more("f.contentWindow"));
        assert!(frame < page + 200, "{frame} MB, and {page} MB in the page");
    });
}

/// What the form sends is what the control holds, also if the element of
/// another one is gone.
#[test]
fn a_new_control_has_no_files_of_an_old_one() {
    let w = filled("", "<iframe id=f></iframe>");
    at(&w.client, |p| {
        w.outside.take();
        p.eval("var W = f.contentWindow, D = f.contentDocument; for (let i = 0; i < 200; i++) { const t = new W.DataTransfer(); t.items.add(new W.File(['stale'], 'stale.txt'));
            const u = D.createElement('input'); u.type = 'file'; u.files = t.files } 0");
        p.eval("{ const hog = []; for (let i = 0; i < 300; i++) hog.push(new Array(1e5).fill(i)); } 0");
        p.eval("D.body.innerHTML = '<form method=post enctype=multipart/form-data action=/post>' + '<input type=file name=u>'.repeat(300) + '</form>'; var n = [...D.querySelectorAll('input')].filter(u => u.files.length).length; D.forms[0].submit(); n");
        p.linger();
        let sent = w.outside.take();
        let post = sent.iter().find(|r| r.method == "POST").expect("sent");
        assert!(!post.body.contains("stale"), "a file of another control was sent");
    });
}

/// A file of script with bytes of a chosen one is sent under its own name.
#[test]
fn files_of_files_are_sent_as_script_sees_them() {
    let w = framing("", "<form id=f method=post enctype=multipart/form-data action=/post target=t><input type=file id=u name=u style='display:block;width:90px;height:30px'></form><iframe name=t></iframe>", |_| html("", "x"));
    let dir = std::env::temp_dir().join(format!("leanium-review27/{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let file = dir.join("first.txt");
    std::fs::write(&file, "0123456789").unwrap();
    at(&w.client, |p| {
        p.click("u");
        let ask = p.updates.iter().find_map(|u| match u { Update::Files { ask, .. } => Some(*ask), _ => None }).expect("asked");
        p.s.command(Command::Files { ask, paths: vec![file.clone()] }, p.now);
        p.settle();
        w.outside.take();
        p.eval("{ const c = u.files[0], t = new DataTransfer(); t.items.add(new File([c], 'other.bin', { type: 'x/y' })); t.items.add(new File([c.slice(2, 4)], 'part')); u.multiple = true; u.files = t.files; f.submit() } 0");
        p.linger();
        let sent = w.outside.take();
        let post = &sent.iter().find(|r| r.method == "POST").expect("sent").body;
        assert!(post.contains("filename=\"other.bin\"\r\nContent-Type: x/y\r\n\r\n0123456789\r\n"), "{post}");
        assert!(post.contains("filename=\"part\"") && post.contains("\r\n\r\n23\r\n") && !post.contains("first.txt"), "{post}");
    });
    let _ = std::fs::remove_dir_all(&dir);
}

/// Pipes, folders and devices have no bytes, and a link that leads elsewhere by
/// now is another file. Script never sees where they are.
#[test]
fn what_is_no_file_is_not_read() {
    let w = framing("", "<form id=f method=post enctype=multipart/form-data action=/post target=t><input type=file multiple id=u name=u style='display:block;width:90px;height:30px'></form><iframe name=t></iframe>", |_| html("", "x"));
    let dir = std::env::temp_dir().join(format!("leanium-review27/{}-odd", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(dir.join("folder")).unwrap();
    let pipe = dir.join("pipe");
    assert!(std::process::Command::new("mkfifo").arg(&pipe).status().unwrap().success());
    std::fs::write(dir.join("real.txt"), "real").unwrap();
    std::fs::write(dir.join("other.txt"), "secret").unwrap();
    std::os::unix::fs::symlink(dir.join("real.txt"), dir.join("link.txt")).unwrap();
    at(&w.client, |p| {
        p.click("u");
        let ask = p.updates.iter().find_map(|u| match u { Update::Files { ask, .. } => Some(*ask), _ => None }).expect("asked");
        let paths = vec![pipe.clone(), dir.join("folder"), "/dev/zero".into(), dir.join("link.txt")];
        p.s.command(Command::Files { ask, paths }, p.now);
        p.settle();
        let read = "var out = []; Promise.all([...u.files].map(f => f.text().then(t => f.name + ':' + f.size + t, e => f.name + ' ' + e.name))).then(all => out = all); 0";
        p.eval(read);
        p.until("out.length", "4");
        let first = p.eval("out.join('|')");
        assert!(first.ends_with("link.txt:4real"), "{first}");
        std::fs::remove_file(dir.join("link.txt")).unwrap();
        std::os::unix::fs::symlink(dir.join("other.txt"), dir.join("link.txt")).unwrap();
        p.eval(read);
        p.until("out.length", "4");
        let then = p.eval("out.join('|')");
        assert!(!then.contains("secret") && then.contains("link.txt NotReadableError"), "{then}");
        w.outside.take();
        p.eval("f.submit(); 0");
        p.linger();
        assert!(w.outside.take().iter().all(|r| !r.body.contains("secret")));
        assert!(!p.eval("document.documentElement.outerHTML + (t => { try { return t.document.documentElement.outerHTML } catch (e) { return e } })(window[0])").contains("leanium-review27"));
    });
    let _ = std::fs::remove_dir_all(&dir);
}

/// Thousands of empty frames do not make each task slow.
#[test]
fn many_empty_frames_cost_little() {
    let time = |count: usize| {
        let w = filled("", "<div id=d></div>");
        let mut took = Duration::ZERO;
        at(&w.client, |p| {
            p.eval(&format!("for (let i = 0; i < {count}; i++) {{ const f = document.createElement('iframe'); f.style.display = 'none'; d.append(f); f.contentDocument.body.innerHTML = '<p>x' }} 0"));
            let t = Instant::now();
            for _ in 0..20 {
                p.eval("1");
            }
            took = t.elapsed();
        });
        took
    };
    let (few, many) = (time(40), time(400));
    println!("{few:?} {many:?}");
    assert!(many < Duration::from_secs(4), "{few:?} {many:?}");
}

/// Script of a captured page that asks for one layout after the other, each
/// with a picture that takes its time, does not hold the capture for long.
#[test]
fn layouts_that_wait_for_pictures_come_to_an_end() {
    let page = "<img id=i src=/first><p id=p>-</p><script>onload = () => { let n = 0; const end = Date.now() + 60000;
        while (Date.now() < end) { i.src = '/slow?' + n++; i.offsetWidth; p.textContent = n } }</script>";
    let server = Server::start(
        Arc::new(move |r: &Seen| {
            if r.url.contains("/slow") {
                std::thread::sleep(Duration::from_secs(2));
            }
            if r.url.ends_with('/') { html("", page) } else { (404, String::new(), String::new()) }
        }),
        None,
    );
    let options = lean_shell::LoadOptions::default();
    let t = Instant::now();
    let _ = lean_shell::PageLoader::new().load(&format!("http://{}/", server.addr), &options);
    let took = t.elapsed();
    println!("{took:?}, budget {:?}, deadline {:?}, {} pictures", options.scripts.budget, options.overall_deadline, server.take().len());
    assert!(took < options.scripts.budget + options.overall_deadline + Duration::from_secs(5), "{took:?}");
}

/// A frame that cannot get a session stays an empty document that script can
/// use, and `load` does not come again and again.
#[test]
fn more_frames_than_there_are_sessions_come_to_rest() {
    let w = filled("", "<div id=d></div><script>var loads = 0</script>");
    at(&w.client, |p| {
        p.eval("for (let i = 0; i < 60; i++) { const f = document.createElement('iframe'); f.onload = () => { loads++; f.contentDocument.body.innerHTML = '<p>' + i }; d.append(f) } 0");
        p.linger();
        let loads = p.eval("loads");
        p.linger();
        assert_eq!((loads.as_str(), p.eval("loads").as_str()), ("60", "60"));
        assert_eq!(p.eval("[...d.children].every((f, i) => f.contentDocument.body.textContent == i)"), "true");
    });
}

/// An empty frame in a sandboxed page has another origin than that, or the
/// same; whichever it is, the page comes to rest.
#[test]
fn a_page_without_an_origin_fills_frames() {
    let w = filled("content-security-policy: sandbox allow-scripts", "<iframe id=f></iframe><script>var loads = 0; f.onload = () => loads++</script>");
    at(&w.client, |p| {
        p.eval("try { f.contentDocument.body.innerHTML = '<img src=/one>' } catch {} 0");
        p.linger();
        let loads = p.eval("loads");
        p.linger();
        assert_eq!(p.eval("loads"), loads);
    });
}

/// Script finds in a filled frame what it finds in one with `srcdoc`.
#[test]
fn a_filled_frame_can_do_what_others_can() {
    let w = filled("", "<iframe id=f></iframe><iframe id=g srcdoc='<p>x'></iframe>");
    at(&w.client, |p| {
        p.eval("f.contentDocument.body.innerHTML = '<p>x'; 0");
        p.linger();
        let ask = |f: &str| format!("(() => {{ const W = {f}.contentWindow, D = W.document, c = D.createElement('canvas'), i = D.createElement('input'); D.body.append(c, i); i.focus();
            const seen = {{ canvas: !!c.getContext('2d'), measure: c.getContext('2d')?.measureText('abc').width > 0, focus: D.activeElement === i, wide: W.innerWidth, high: W.innerHeight, now: W.performance.now() > 0,
                idb: typeof W.indexedDB?.open, entries: typeof W.PerformanceObserver, media: W.matchMedia('(min-width: 1px)').matches, ratio: W.devicePixelRatio, offscreen: typeof W.OffscreenCanvas, visible: D.visibilityState }};
            return JSON.stringify(seen) }})()");
        assert_eq!(p.eval(&ask("f")), p.eval(&ask("g")));
    });
}

/// An empty document is complete, and stays that when it is filled.
#[test]
#[ignore = "review27: readyState of a frame filled without write stays loading"]
fn a_filled_frame_is_complete() {
    let w = filled("", "<iframe id=f></iframe>");
    at(&w.client, |p| {
        p.eval("f.contentDocument.body.innerHTML = '<p>x'; 0");
        p.linger();
        assert_eq!(p.eval("f.contentDocument.readyState"), "complete");
    });
}

/// All documents of an engine have one limit, and what is gone gives its share
/// back.
#[test]
fn files_of_script_have_one_limit() {
    let w = framing("", "<iframe id=f></iframe><iframe id=g srcdoc='<p>x'></iframe>
        <form id=s method=post enctype=multipart/form-data action=/post target=t><input type=file id=u name=u></form><iframe name=t></iframe>", |_| html("", "x"));
    at(&w.client, |p| {
        // Different ones, as equal ones are there once.
        p.eval("var last = 0;
            var put = (W, u) => { const t = new W.DataTransfer(); t.items.add(new W.File([W.part ??= new W.File([new W.Uint8Array(40 << 20).fill(7)], 'n')], 'n' + ++last)); u.files = t.files; return u };
            var fill = (W, n) => { W.keep ??= []; for (let i = 0; i < n; i++) { const u = W.document.createElement('input'); u.type = 'file'; W.keep.push(put(W, u)) } }; 0");
        let fits = |p: &mut Page| {
            w.outside.take();
            p.eval("put(window, u); s.submit(); 0");
            p.linger();
            p.eval("u.files = new DataTransfer().files; 0");
            w.outside.take().iter().any(|r| r.method == "POST" && r.body.len() > 40 << 20)
        };
        p.eval("fill(window, 2); fill(f.contentWindow, 2); 0");
        assert!(fits(p), "a fifth");
        p.eval("fill(g.contentWindow, 1); fill(window, 1); 0");
        assert!(!fits(p), "a seventh");
        // A frame that is gone.
        p.eval("f.remove(); f = null; 0");
        p.s.low_memory(lean_mem::MemoryPressure::Critical);
        p.linger();
        assert!(fits(p), "after the empty frame");
        p.eval("fill(window, 2); 0");
        assert!(!fits(p));
        p.eval("keep = null; 0");
        p.s.low_memory(lean_mem::MemoryPressure::Critical);
        p.linger();
        assert!(fits(p), "after the controls");
        p.eval("fill(g.contentWindow, 5); 0");
        assert!(!fits(p));
        p.eval("g.srcdoc = '<p>y'; 0");
        p.linger();
        assert!(fits(p), "after the document");
    });
}

/// What was drawn before the frame has a session is there afterwards, and the
/// drawing goes on as it was.
#[test]
fn canvases_of_an_empty_frame_stay() {
    let w = filled("", "<iframe id=f></iframe>");
    at(&w.client, |p| {
        // Nodes that are gone, so that the canvas has the name of one.
        p.eval("var W = f.contentWindow, D = W.document; for (let i = 0; i < 50; i++) D.body.innerHTML = '<p>x<b>y</b>z'; D.body.innerHTML = '';
            var c = D.createElement('canvas'), g = c.getContext('2d'); c.width = 40; c.height = 30; D.body.append(c); g.fillStyle = 'rgb(1,2,3)'; g.translate(10, 0); g.fillRect(0, 0, 5, 5);
            var px = (x, y) => [...g.getImageData(x, y, 1, 1).data].join(); 0");
        assert_eq!(p.eval("px(12, 2) + ' ' + px(2, 2)"), "1,2,3,255 0,0,0,0");
        p.linger();
        assert_eq!(p.eval("px(12, 2) + ' ' + px(2, 2)"), "1,2,3,255 0,0,0,0");
        p.eval("g.fillRect(0, 10, 5, 5); 0");
        assert_eq!(p.eval("px(12, 12) + ' ' + px(2, 12)"), "1,2,3,255 0,0,0,0", "the state is there too");
        assert_eq!(p.eval("c.getBoundingClientRect().width"), "40");
        assert_eq!(p.eval("c.toDataURL().length > 100"), "true");
    });
}
