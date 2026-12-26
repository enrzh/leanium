//! An independent review of refreshing pages, `accesskey`, the order of the Tab key, moving pictures and scrolling.
#![allow(dead_code)]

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
    /// Runs the page until nothing is under way and no timer is near. Some of the
    /// pages here never rest, so there is an end to it.
    fn settle(&mut self) {
        let end = Instant::now() + Duration::from_millis(400);
        while Instant::now() < end {
            self.now = self.now.max(Instant::now());
            let near = self.now + Duration::from_millis(30);
            if self.s.wants_animation() {
                self.s.animate();
            }
            match self.s.wake_at(self.now) {
                Some(t) if t <= self.now => self.s.run(self.now),
                Some(t) if t <= near || self.s.is_fetching() => std::thread::sleep(Duration::from_millis(1)),
                _ if self.s.wants_animation() => std::thread::sleep(Duration::from_millis(8)),
                _ => break,
            }
            self.s.refresh();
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



fn at(client: &Arc<Client>, f: impl FnOnce(&mut Page)) {
    visit(client, &Navigation::to("http://a.test/"), f);
}

/// A page at `a.test`; everything else is a small page.
fn alone(body: &str) -> World {
    let page = body.to_owned();
    world(move |r| if r.url == "http://a.test/" { html("", &page) } else { html("", "there") })
}

impl Page<'_> {
    fn key(&mut self, key: Key, mods: Mods) {
        for down in [true, false] {
            self.s.command(Command::Key { key: key.clone(), mods, down, paste: None }, Instant::now());
        }
        self.settle();
    }

    /// Runs like a window does, for `ms`. Returns how often it had to do something.
    fn live(&mut self, ms: u64) -> (usize, usize) {
        let end = Instant::now() + Duration::from_millis(ms);
        let (mut frame_at, mut runs, mut frames) = (Instant::now(), 0, 0);
        while Instant::now() < end {
            let now = Instant::now();
            self.now = now;
            if now >= frame_at && (self.s.wants_animation() || self.s.is_dirty()) {
                frame_at = now + Duration::from_millis(16);
                frames += 1;
                self.s.animate();
                self.s.refresh();
            }
            self.s.take_canvas_damage();
            if self.s.wake_at(now).is_some_and(|t| t <= now) {
                runs += 1;
                self.s.run(now);
            } else {
                std::thread::sleep(Duration::from_millis(1));
            }
            self.updates.extend(self.s.take_updates());
        }
        (runs, frames)
    }
}

/// Does it with each of these, four at a time.
fn at_once<T: Send + Sync + Copy, R: Send>(all: Vec<T>, f: impl Fn(T) -> R + Sync) -> Vec<R> {
    let mut out = Vec::new();
    for some in all.chunks(4) {
        std::thread::scope(|s| {
            let threads: Vec<_> = some.iter().map(|t| s.spawn(|| f(*t))).collect();
            out.extend(threads.into_iter().map(|t| t.join().unwrap()));
        });
    }
    out
}

const BOTH: Mods = Mods { ctrl: true, alt: true, shift: false, meta: false };

/// A GIF of `size` with `frames` pictures of one pixel, `delay` hundredths of a second each.
fn gif(size: u16, frames: usize, delay: u8) -> Vec<u8> {
    let [a, b] = size.to_le_bytes();
    let mut gif = b"GIF89a".to_vec();
    gif.extend([a, b, a, b]);
    gif.extend(b"\x80\x00\x00\xff\x00\x00\x00\x00\xff!\xff\x0bNETSCAPE2.0\x03\x01\x00\x00\x00");
    for i in 0..frames {
        gif.extend([0x21, 0xf9, 4, 0, delay, 0, 0, 0]);
        gif.extend(b",\x00\x00\x00\x00\x01\x00\x01\x00\x00\x02\x02");
        gif.extend([[0x44, 0x4c][i % 2], 1, 0]);
    }
    gif.push(b';');
    gif
}

fn coded(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("%{b:02x}")).collect()
}

// ----- meta refresh -----

#[test]
fn refresh_opens_no_other_schemes() {
    let refused = [
        "java\tscript:alert(1)", " JAVASCRIPT:alert(1)", "blob:http://a.test/1", "about:blank", "ftp://b.test/x", "mailto:x@b.test",
        "view-source:http://a.test/", "DATA:text/html,x", "filesystem:http://a.test/x", "leanium:settings", "file:/etc/hosts", "http://", "",
    ];
    let w = world(move |r| {
        let i: Option<usize> = r.url.rsplit('/').next().and_then(|n| n.parse().ok());
        match i.and_then(|i| refused.get(i)) {
            Some(to) => html("", &format!("<meta http-equiv=refresh content=\"0;url='{to}'\">x")),
            None if r.url.ends_with("/based") => html("", "<base href='javascript:alert(1)//'><meta http-equiv=refresh content='0;url=x'>"),
            None => html("", "there"),
        }
    });
    for i in 0..refused.len() {
        visit(&w.client, &Navigation::to(format!("http://a.test/{i}")), |p| {
            p.live(150);
            assert_eq!(p.leaves().map(|n| n.url.to_string()), None, "{}", refused[i]);
        });
    }
    visit(&w.client, &Navigation::to("http://a.test/based"), |p| {
        p.live(150);
        assert_eq!(p.leaves().map(|n| n.url.to_string()).as_deref(), Some("http://a.test/x"));
    });
}

/// It is a navigation by the page: no `Strict` cookies on another site, the
/// policy of the page for the referrer, and no trace of the user.
#[test]
fn refresh_has_the_page_as_its_initiator() {
    let w = world(|r| match r.url.as_str() {
        "http://b.test/set" => html("set-cookie: s=1; SameSite=Strict\nset-cookie: l=1; SameSite=Lax", "x"),
        "http://a.test/plain" => html("", "<meta http-equiv=refresh content='0;url=http://b.test/got'><script>0</script>x"),
        "http://a.test/quiet" => html("referrer-policy: no-referrer", "<meta http-equiv=refresh content='0;url=http://b.test/got'><script>0</script>x"),
        _ => html("", "x"),
    });
    visit(&w.client, &Navigation::to("http://b.test/set"), |_| ());
    for (path, referer) in [("plain", "http://a.test/"), ("quiet", "-")] {
        let to = visit(&w.client, &Navigation::to(format!("http://a.test/{path}")), |p| {
            p.click("document.body");
            p.live(100);
            p.leaves().expect("it leads on")
        });
        assert!(to.touched.is_none());
        w.outside.take();
        visit(&w.client, &to, |_| ());
        let seen = w.outside.take();
        assert_eq!((seen[0].header("cookie"), seen[0].header("referer")), ("l=1", referer));
        assert_eq!(seen[0].header("sec-fetch-user"), "-");
    }
}

#[test]
fn refresh_with_odd_values() {
    let long = format!("<meta http-equiv=refresh content='{};url=/n'>", "9".repeat(5000));
    let many = "<meta http-equiv=refresh content='x'><meta http-equiv=refresh content='0;url=/first'><meta http-equiv=refresh content='0;url=/second'>";
    let w = world(move |r| match r.url.as_str() {
        "http://a.test/long" => html("", &long),
        "http://a.test/many" => html("", many),
        "http://a.test/late" => html("", "<script>onload=()=>setTimeout(()=>document.head.insertAdjacentHTML('beforeend','<meta http-equiv=refresh content=\"0;url=/late2\">'),20)</script>x"),
        _ => html("", "x"),
    });
    let leads = |path: &str| visit(&w.client, &Navigation::to(format!("http://a.test/{path}")), |p| {
        let (mut runs, _) = p.live(300);
        let mut to = p.leaves();
        // The machine may be busy.
        for _ in 0..if path == "late" { 20 } else { 0 } {
            if to.is_none() {
                runs += p.live(200).0;
                to = p.leaves();
            }
        }
        (to.map(|n| n.url.to_string()), runs)
    });
    let (to, runs) = leads("long");
    assert!(to.is_none() && runs < 20, "{runs}");
    assert_eq!(leads("many").0.as_deref(), Some("http://a.test/first"));
    assert_eq!(leads("late").0.as_deref(), Some("http://a.test/late2"), "one that a script inserts later");
}

/// Frames that lead each other on for ever do not keep the page around them busy.
#[test]
fn frames_that_refresh_without_end() {
    let w = world(|r| match r.url.as_str() {
        "http://a.test/" => html("", "<iframe src=http://b.test/1></iframe><script>var loaded = 0; onload = () => loaded++</script>"),
        "http://b.test/1" => html("", "<meta http-equiv=refresh content='0;url=/2'>x"),
        "http://b.test/2" => html("", "<meta http-equiv=refresh content='0;url=/1'>x"),
        _ => html("", "x"),
    });
    // `at` waits for rest, which does not come.
    let mut options = SessionOptions::default();
    options.load.viewport = Viewport { width: 600.0, height: 400.0, device_pixel_ratio: 1.0 };
    let mut arrived = Arrived::fetch(&w.client, &Navigation::to("http://a.test/"), options).unwrap();
    let s = PageSession::open(&mut arrived, None, None, true, &Cancel::default()).unwrap();
    let mut p = Page { s, now: Instant::now(), updates: Vec::new() };
    let runs = p.live(1500);
    println!("runs, frames: {runs:?}; requests in 1.5 s: {}", w.outside.take().len());
    p.s.command(Command::Eval("loaded + ' ' + history.length".into()), Instant::now());
    p.updates.extend(p.s.take_updates());
    let got = p.updates.iter().rev().find_map(|u| if let Update::Evaluated(r) = u { Some(r.clone()) } else { None });
    println!("loaded, history: {got:?}");
    assert!(!p.updates.iter().any(|u| matches!(u, Update::Navigate { .. } | Update::SameDocument { .. })), "the page itself stays");
    p.s.close();
}

/// A hidden page is frozen, and wakes nobody.
#[test]
fn a_hidden_page_that_refreshes() {
    let w = alone("<meta http-equiv=refresh content='1;url=/n'>x");
    let options = SessionOptions { freeze_after: Duration::from_millis(100), ..SessionOptions::default() };
    visit_with(&w.client, &Navigation::to("http://a.test/"), options, |p| {
        p.s.command(Command::Visible(false), Instant::now());
        let (runs, _) = p.live(1500);
        assert!(p.leaves().is_none() && runs < 100, "{runs}");
        assert!(p.s.wake_at(Instant::now()).is_none());
        p.s.command(Command::Visible(true), Instant::now());
        p.live(100);
        assert!(p.leaves().is_some());
    });
}

// ----- accesskey and Tab -----

/// Keys that a script makes do nothing, and those for one document reach no other.
#[test]
fn access_keys_are_for_the_user_and_one_document() {
    let w = world(|r| match r.url.as_str() {
        "http://a.test/" => html("", &format!("{HEAR}<iframe id=f src=http://b.test/in></iframe><button accesskey=q onclick=\"heard.push('own')\">x</button><input type=file accesskey=u id=u>")),
        "http://b.test/in" => html("", &tells("onclick = e => tell('clicked')").replace("<script>", "<button accesskey=s>x</button><script>")),
        _ => html("", "x"),
    });
    at(&w.client, |p| {
        p.linger();
        p.eval("for (const k of 'qsu') dispatchEvent(new KeyboardEvent('keydown', {key: k, ctrlKey: true, altKey: true, bubbles: true})), document.body.dispatchEvent(new KeyboardEvent('keydown', {key: k, ctrlKey: true, altKey: true, bubbles: true})); 0");
        p.key(Key::Text("s".into()), BOTH);
        p.linger();
        assert_eq!(p.eval("heard.join('; ')"), "");
        assert!(!p.updates.iter().any(|u| matches!(u, Update::Files { .. })));
        p.key(Key::Text("q".into()), BOTH);
        assert_eq!(p.eval("heard.join('; ')"), "own");
    });
}

/// The page around a frame of another origin sees that the frame has the focus, nothing more.
#[test]
fn the_focus_in_a_frame_stays_there() {
    let w = world(|r| match r.url.as_str() {
        "http://a.test/" => html("", &format!("{HEAR}<style>#f:focus-visible{{color:red}}</style><button id=b>x</button><iframe id=f src=http://b.test/in></iframe>
            <script>for (const t of ['focus','blur','focusin','focusout']) addEventListener(t, e => heard.push(t + ':' + (e.target.id ?? 'w')), true)</script>")),
        _ => html("", "<input><input><input><input>"),
    });
    at(&w.client, |p| {
        p.linger();
        p.click("b");
        p.key(Key::Tab, Mods::default());
        p.eval("heard.length = 0");
        let state = |p: &mut Page| p.eval("[document.activeElement.id, f.matches(':focus'), f.matches(':focus-within'), getComputedStyle(f).color, heard.length].join()");
        let first = state(p);
        for _ in 0..3 {
            p.key(Key::Tab, Mods::default());
            p.linger();
            assert_eq!(state(p), first);
        }
    });
}

#[test]
fn tab_goes_on_when_handlers_take_things_away() {
    let w = alone("<div id=h><template shadowrootmode=open><slot id=o><slot><input></slot></slot><slot name=x></slot></template>
        <input id=a><input id=b><input id=c slot=x></div><input id=d><p id=q></p>
        <script>addEventListener('focusin', e => { const t = e.composedPath()[0]; t.remove(); q.append(document.createElement('input')) })</script>");
    at(&w.client, |p| {
        for _ in 0..40 {
            p.key(Key::Tab, Mods::default());
        }
        p.eval("h.remove(); document.body.replaceChildren(); 0");
        p.key(Key::Tab, Mods { shift: true, ..Mods::default() });
    });
}

fn tab_time(body: &str) -> Duration {
    let w = alone(body);
    let mut best = Duration::MAX;
    at(&w.client, |p| {
        p.key(Key::Tab, Mods::default());
        for _ in 0..3 {
            let t = Instant::now();
            p.s.command(Command::Key { key: Key::Tab, mods: Mods::default(), down: true, paste: None }, t);
            best = best.min(t.elapsed());
        }
    });
    best
}

/// Measured only.
#[test]
fn tab_through_very_many() {
    let make = |code: &str| format!("<div id=r></div><script>{code}</script>");
    for (name, code) in [
        ("4000 plain", "r.innerHTML = '<input>'.repeat(4000)"),
        ("2000 slots in one host", "const s = r.attachShadow({mode:'open'}); s.innerHTML = Array.from({length: 2000}, (_, i) => `<slot name=g${i}></slot>`).join(''); r.innerHTML = Array.from({length: 2000}, (_, i) => `<input slot=g${i}>`).join('')"),
        ("300 hosts in each other", "let at = r; for (let i = 0; i < 300; i++) { const s = at.attachShadow({mode:'open'}); s.innerHTML = '<input><div></div>'; at = s.lastChild }"),
    ] {
        println!("{name}: {:?}", tab_time(&make(code)));
    }
}

/// Each radio button with a name of its own has the whole document looked at.
#[test]
fn tab_through_many_radio_groups() {
    let make = |name: &str| format!("<div id=r></div><script>r.innerHTML = Array.from({{length: 2000}}, (_, i) => `<input type=radio {name}>`).join('')</script>");
    let (without, with) = (tab_time(&make("")), tab_time(&make("name=g${i}")));
    assert!(with < without * 10 + Duration::from_millis(20), "{without:?} without names, {with:?} with");
}

// ----- scrolling -----

/// Areas that are seen only from where another one is left: each way to snap leads on.
#[test]
fn places_to_snap_to_that_push_each_other() {
    // All assignments of the four corners to the two axes.
    let one = |n: u32| {
        let mut worst = (0, String::new());
        let align = |i: u32| if n >> i & 1 == 0 { "start none" } else { "none start" };
        let page = format!("<style>body{{margin:0}}#s{{width:100px;height:100px;overflow:scroll;scrollbar-width:none;scroll-snap-type:both mandatory;position:relative}}
            #s i{{position:absolute;width:100px;height:100px}}</style><div id=s><b style='position:absolute;width:1100px;height:1100px'></b>
            <i style='left:0;top:0;scroll-snap-align:{}'></i><i style='left:1000px;top:0;scroll-snap-align:{}'></i>
            <i style='left:0;top:1000px;scroll-snap-align:{}'></i><i style='left:1000px;top:1000px;scroll-snap-align:{}'></i></div>
            <script>var ends = 0, scrolls = 0; s.addEventListener('scrollend', () => ends++); s.addEventListener('scroll', () => scrolls++)</script>", align(0), align(1), align(2), align(3));
        let w = alone(&page);
        at(&w.client, |p| {
            p.live(50);
            p.s.command(Command::Mouse { kind: MouseKind::Move, point: (50.0, 50.0), mods: Mods::default() }, Instant::now());
            p.s.command(Command::Wheel { point: (50.0, 50.0), delta: (3.0, 5.0), mods: Mods::default(), notched: true }, Instant::now());
            p.live(2000);
            p.eval("scrolls = 0");
            let (_, frames) = p.live(1000);
            let at = p.eval("[scrolls, ends, s.scrollLeft, s.scrollTop].join()");
            if frames > worst.0 {
                worst = (frames, format!("{n:04b}: {frames} frames in the third second, {at}"));
            }
        });
        worst
    };
    // They wait most of the time, so some at once.
    let worst = at_once((0..16).collect(), one).into_iter().max().unwrap();
    println!("{worst:?}");
    assert!(worst.0 < 10, "it never comes to rest: {}", worst.1);
}

/// The page goes on scrolling only as long as its own handlers want it.
#[test]
fn handlers_that_scroll() {
    let w = alone("<style>body{margin:0;height:9000px}</style><script>var ends = 0, n = 0, on = true;
        document.addEventListener('scrollend', () => { ends++; if (on) scrollTo(0, ++n % 2 ? 500 : 900) })</script>");
    at(&w.client, |p| {
        p.eval("scrollTo(0, 100)");
        let (_, frames) = p.live(500);
        assert!(frames < 60, "{frames}");
        p.eval("on = false; 0");
        p.live(100);
        p.eval("ends = 0");
        let idle = p.live(300);
        assert_eq!(p.eval("ends"), "0");
        assert!(idle.0 < 5 && idle.1 < 5 && p.s.wake_at(Instant::now()).is_none(), "{idle:?}");
        // Styles that change in the handler.
        p.eval("document.addEventListener('scrollend', () => { document.documentElement.style.scrollSnapType = ends % 2 ? 'y mandatory' : 'none'; document.body.style.height = 5000 + ends + 'px' }); scrollTo(0, 4000)");
        p.live(500);
        assert!(p.eval("ends").parse::<usize>().unwrap() < 5);
    });
}

/// Sizes at the ends of what numbers can say, and scrolling to them.
#[test]
fn scrolling_with_endless_sizes() {
    let sizes = vec!["1e38px", "3e38px", "1e39px", "calc(infinity * 1px)", "calc(-infinity * 1px)", "calc(NaN * 1px)", "-3e38px"];
    at_once(sizes, |big| {
        let w = alone(&format!("<style>body{{margin:0}}#s{{width:100px;height:100px;overflow:auto;scroll-behavior:smooth;scroll-snap-type:both mandatory}}</style>
            <div id=s><div style='height:1000px;width:1000px'></div><p id=t style='scroll-margin:{big};scroll-snap-align:center'>x</p></div>
            <div id=u style='scroll-margin:{big}'>y</div><div id=v style='height:{big};width:{big}'>z</div><p id=z>e</p><script>0</script>"));
        at(&w.client, |p| {
            for how in ["smooth", "instant"] {
                for block in ["start", "center", "end", "nearest"] {
                    p.eval(&format!("for (const e of [t, u, v, z]) e.scrollIntoView({{behavior: '{how}', block: '{block}', inline: '{block}'}}); 0"));
                    p.live(20);
                }
                p.eval(&format!("for (const e of [s, document.scrollingElement]) for (const n of [Infinity, -Infinity, NaN, 1e300, -1e300, 3e38]) e.scrollTo({{left: n, top: n, behavior: '{how}'}}), e.scrollBy({{left: n, top: n, behavior: '{how}'}}); 0"));
                p.live(20);
            }
            p.eval("t.style.scrollMargin = t.style.scrollPadding = '0'; s.scrollTo(0, 5); 0");
            p.live(700);
            let at = p.eval("[s.scrollLeft, s.scrollTop, scrollX, scrollY].join()");
            let idle = p.live(200);
            println!("{big}: at {at}, idle {idle:?}");
            assert!(!at.contains("NaN"), "{big}: {at}");
            assert!(idle.1 < 5, "{big}: {idle:?}");
        });
    });
}

/// What the end of a scrolling costs until the next frame.
#[test]
fn waiting_for_the_end_costs_nothing() {
    let w = alone("<style>body{margin:0}#s{width:100px;height:100px;overflow:auto}</style><div id=s><p style='height:900px'></div><script>0</script>");
    at(&w.client, |p| {
        p.live(50);
        p.s.command(Command::Mouse { kind: MouseKind::Move, point: (50.0, 50.0), mods: Mods::default() }, Instant::now());
        p.s.command(Command::Wheel { point: (50.0, 50.0), delta: (0.0, 50.0), mods: Mods::default(), notched: true }, Instant::now());
        p.s.animate();
        p.s.refresh();
        std::thread::sleep(Duration::from_millis(120));
        // A window that is covered takes no picture for 250 ms: no `animate`.
        let end = Instant::now() + Duration::from_millis(100);
        let mut runs = 0;
        while Instant::now() < end {
            match p.s.wake_at(Instant::now()) {
                Some(t) if t <= Instant::now() => { runs += 1; p.s.run(Instant::now()) }
                _ => std::thread::sleep(Duration::from_millis(1)),
            }
        }
        println!("runs in 100 ms without a frame: {runs}");
        assert!(runs < 100, "{runs}: the thread turns without doing anything");
    });
}

/// A small change of a page costs the same if many elements in it are scrolled.
#[test]
fn a_change_with_many_scrolled_elements() {
    let w = alone("<style>.s{height:20px;width:50px;overflow:hidden}.s p{height:90px;margin:0}</style><div id=r></div><p id=t>0</p>
        <script>r.innerHTML = '<div class=s><p>x</p></div>'.repeat(1000) + '<b>x</b><i>y</i>'.repeat(5000)</script>");
    at(&w.client, |p| {
        let time = |p: &mut Page| {
            let mut best = Duration::MAX;
            for i in 0..4 {
                let t = Instant::now();
                p.s.command(Command::Eval(format!("t.textContent = 'n{i}'; t.offsetHeight")), t);
                p.s.refresh();
                best = best.min(t.elapsed());
            }
            best
        };
        let before = time(p);
        p.eval("for (const e of document.querySelectorAll('.s')) e.scrollTop = 10; 0");
        p.live(200);
        let after = time(p);
        assert!(after < before * 3, "{before:?} before, {after:?} after");
    });
}

// ----- moving pictures -----

fn pictures(body: &str, files: Vec<(&'static str, Vec<u8>)>) -> World {
    let page = body.to_owned();
    // Bodies are text here, so pictures are `data:` in style sheets of the page.
    let vars: String = files.iter().map(|(n, b)| format!("const {n} = 'data:image/gif,{}';", coded(b))).collect();
    world(move |_| html("", &format!("<script>{vars}</script>{page}")))
}

/// Nothing wakes a page with a moving picture out of sight, however it is out of sight.
#[test]
fn pictures_out_of_sight_cost_nothing() {
    for (how, page) in [
        ("below", "<div style='height:3000px'></div><img id=i>"),
        ("display", "<div style='display:none'><img id=i></div>"),
        ("visibility", "<img id=i style='visibility:hidden'>"),
        ("not inserted", "<script>var i = new Image</script>"),
        ("removed", "<img id=i><script>var i = document.images[0]; setTimeout(() => i.remove(), 50)</script>"),
        ("other source", "<img id=i><script>setTimeout(() => i.src = 'data:,', 50)</script>"),
        ("clipped", "<div style='width:50px;height:50px;overflow:hidden'><div style='height:200px'></div><img id=i></div>"),
        ("opacity", "<div style='opacity:0'><img id=i></div>"),
    ] {
        let w = pictures(&format!("{page}<script>i.src = i.getAttribute('src') ?? one</script>"), vec![("one", gif(1, 3000, 0))]);
        at(&w.client, |p| {
            p.live(500);
            let (runs, frames) = p.live(500);
            println!("{how}: {runs} runs, {frames} frames");
            assert!(runs < 3 && frames < 3, "{how}: {runs} {frames}");
            assert!(p.s.wake_at(Instant::now()).is_none(), "{how}");
        });
    }
}

/// Small files of large pictures, shown small, in a page where something is enlarged.
#[test]
fn many_large_pictures_have_a_limit() {
    let w = pictures(
        "<div id=r></div><div id=g style='width:1px;height:1px'>.</div>
        <script>var urls = []; for (let i = 0; i < 12; i++) { const e = new Image(1, 1); e.src = big + '%3b'.repeat(i); r.append(e) }</script>",
        vec![("big", gif(4000, 3, 10))],
    );
    at(&w.client, |p| {
        p.live(500);
        let before = p.s.memory().total() >> 20;
        p.eval("g.style.transform = 'scale(4000)'; 0");
        p.live(1500);
        let after = p.s.memory().total() >> 20;
        assert!(after < before + 300, "{before} MB before, {after} MB after");
    });
}

/// Measured only: one play of many pictures, and pictures that come and go.
#[test]
fn very_many_pictures() {
    let w = pictures("<div id=r></div>", vec![("one", gif(1, 300, 0))]);
    at(&w.client, |p| {
        p.eval("for (let i = 0; i < 300; i++) { const e = new Image(2, 2); e.src = one + '%3b'.repeat(i); r.append(e) } 0");
        p.live(1000);
        let cpu = || { let o = std::process::Command::new("ps").args(["-o", "time=", "-p", &std::process::id().to_string()]).output().unwrap(); String::from_utf8_lossy(&o.stdout).trim().to_owned() };
        let (a, runs) = (cpu(), p.live(2000));
        println!("300 pictures: runs, frames {runs:?} in 2 s, cpu {a} -> {}", cpu());
        p.eval("r.innerHTML = ''; 0");
        p.live(500);
        let runs = p.live(500);
        assert!(runs.0 < 3, "{runs:?}");
        println!("{} MB counted after all are gone", p.s.memory().total() >> 20);
    });
}

/// What is done once for each change must not grow with the page.
#[test]
fn small_changes_of_a_large_page() {
    let w = alone("<style>.s{height:20px;overflow:hidden}.s p{height:90px;margin:0}#o{height:50px;overflow:auto}</style><div id=o><p style='height:900px'></div><p id=t>0</p><div id=r></div>
        <script>function fill(n) { r.innerHTML = '<div class=s><p>x</p></div>'.repeat(n / 100) + '<b>x</b>'.repeat(n); for (const e of document.querySelectorAll('.s')) e.scrollTop = 10 }</script>");
    at(&w.client, |p| {
        let mut time = |n: usize, what: &str| {
            p.eval(&format!("fill({n}); 0"));
            p.live(100);
            let js = format!("(() => {{ const t0 = performance.now(); for (let i = 0; i < 300; i++) {{ {what} }} return performance.now() - t0 }})()");
            (0..3).map(|_| p.eval(&js).parse::<f64>().unwrap()).fold(f64::MAX, f64::min)
        };
        let mut bad = false;
        for (name, what) in [
            ("scrolling an element", "o.scrollTop = i"),
            ("smooth scrolling", "o.scrollTo({top: i, behavior: 'smooth'})"),
            ("scrolling the page", "scrollTo(0, i)"),
            ("inserting", "t.append(document.createElement('i'))"),
        ] {
            let (small, large) = (time(100, what), time(10_000, what));
            println!("{name}: {small} ms with 100 elements, {large} ms with 10000");
            bad |= large > small * 4.0 + 20.0;
        }
        assert!(!bad, "see above");
    });
}
