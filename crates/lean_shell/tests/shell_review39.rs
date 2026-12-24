//! A second independent review: whether the fixes for moving pictures, snapping and the Tab key keep what is right.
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

fn pictures(body: &str, files: Vec<(&'static str, Vec<u8>)>) -> World {
    let page = body.to_owned();
    // Bodies are text here, so pictures are `data:` in style sheets of the page.
    let vars: String = files.iter().map(|(n, b)| format!("const {n} = 'data:image/gif,{}';", coded(b))).collect();
    world(move |_| html("", &format!("<script>{vars}</script>{page}")))
}

impl Page<'_> {
    /// Runs like a window does, for `ms`. Returns how often a picture has changed.
    fn moves(&mut self, ms: u64) -> usize {
        let end = Instant::now() + Duration::from_millis(ms);
        let (mut frame_at, mut moves) = (Instant::now(), 0);
        while Instant::now() < end {
            let now = Instant::now();
            if now >= frame_at && (self.s.wants_animation() || self.s.is_dirty()) {
                frame_at = now + Duration::from_millis(16);
                self.s.animate();
                self.s.refresh();
            }
            if self.s.wake_at(now).is_some_and(|t| t <= now) {
                self.s.run(now);
            } else {
                std::thread::sleep(Duration::from_millis(1));
            }
            moves += usize::from(!self.s.take_canvas_damage().is_empty());
        }
        moves
    }
}

/// The other side of `pictures_out_of_sight_cost_nothing`: what can be seen moves.
#[test]
fn pictures_in_sight_move() {
    let filler = "<div style='height:3000px'></div>";
    let cases: Vec<(&str, String, &str)> = vec![
        ("plain", "<img id=i>".into(), "0"),
        ("fixed, page scrolled", format!("<img id=i style='position:fixed;top:20px;left:20px'>{filler}"), "scrollTo(0, 2000)"),
        ("sticky, page scrolled", format!("<img id=i style='position:sticky;top:20px;display:block'>{filler}"), "scrollTo(0, 2000)"),
        ("scrolled to", format!("{filler}<img id=i>{filler}"), "scrollTo(0, 2900)"),
        ("scrolled to in a box", "<div id=b style='height:100px;overflow:auto'><div style='height:900px'></div><img id=i><div style='height:900px'></div></div>".into(), "b.scrollTop = 880"),
        ("opacity by script", "<div id=b style='opacity:0'><img id=i></div>".into(), "b.style.opacity = 1"),
        ("opacity by transition", "<div id=b style='opacity:0;transition:opacity .1s'><img id=i></div>".into(), "b.style.opacity = 1"),
        ("visibility", "<div id=b style='visibility:hidden'><img id=i></div>".into(), "b.style.visibility = 'visible'"),
        ("moved in by transform", "<div id=b style='transform:translateX(-2000px)'><img id=i></div>".into(), "b.style.transform = 'none'"),
        ("moved in by a transition", "<div id=b style='transform:translateX(-2000px);transition:transform .1s'><img id=i></div>".into(), "b.style.transform = 'translateX(0px)'"),
        ("turned", "<div style='transform:rotate(180deg) scaleX(-1);width:50px;height:50px;overflow:hidden'><img id=i></div>".into(), "0"),
        ("clip opened", "<div id=b style='width:50px;height:0;overflow:hidden'><img id=i></div>".into(), "b.style.height = '50px'"),
        ("clip-path opened", "<div id=b style='clip-path:inset(100%)'><img id=i></div>".into(), "b.style.clipPath = 'none'"),
        ("blurred", "<div style='filter:blur(2px);opacity:.5;mix-blend-mode:multiply'><img id=i></div>".into(), "0"),
        ("after an unseen group", "<div style='opacity:0'><b style='opacity:.5;filter:blur(1px)'>x</b></div><img id=i>".into(), "0"),
        ("background", "<img id=i hidden><div id=b style='width:80px;height:80px'></div>".into(), "b.style.backgroundImage = `url(\"${one}\")`"),
        ("fixed background", format!("<img id=i hidden><div id=b style='height:3000px;background-attachment:fixed'></div>{filler}"), "b.style.backgroundImage = `url(\"${one}\")`; scrollTo(0, 1500)"),
    ];
    let mut still = Vec::new();
    for (name, page, then) in &cases {
        let page = format!("<style>body{{margin:0}}#i{{width:40px;height:40px}}</style>{page}<script>i.src = one</script>");
        let w = pictures(&page, vec![("one", gif(8, 3000, 3))]);
        at(&w.client, |p| {
            p.live(300);
            p.eval(&format!("{then}; 0"));
            p.live(500);
            let moves = p.moves(600);
            println!("{name}: {moves} changes in 600 ms");
            if moves < 4 {
                still.push(*name);
            }
        });
    }
    assert!(still.is_empty(), "these stand still: {still:?}");
}

/// One picture alone that is larger than all canvases may be together. It is
/// shown at a smaller scale; it does not have to stand still.
#[test]
#[ignore = "review39: `cost` counts it at full size, although `scale_for` would make its canvas fit"]
fn one_very_large_picture_moves() {
    let page = "<style>body{margin:0}</style><img id=i><script>i.src = one</script>";
    for size in [4000, 4200] {
        let w = pictures(page, vec![("one", gif(size, 30, 10))]);
        at(&w.client, |p| {
            p.live(1500);
            let moves = p.moves(2000);
            println!("{size}: {moves}");
            assert!(moves > 1, "{size} x {size} stands still");
        });
    }
}

/// What is outside of the window can be seen by its shadow or its blur.
#[test]
#[ignore = "review39: the box is looked at without the filters around it"]
fn pictures_seen_by_a_filter_only_move() {
    let page = "<style>body{margin:0}#i{width:40px;height:40px}</style><div style='position:absolute;left:-100px;filter:drop-shadow(200px 0 0 red)'><img id=i></div><script>i.src = one</script>";
    let w = pictures(page, vec![("one", gif(8, 3000, 3))]);
    at(&w.client, |p| {
        p.live(300);
        assert!(p.moves(600) > 3);
    });
}

/// Snapping still ends where it should, smooth scrolling ends once, at its goal.
#[test]
fn scrolling_ends_once_and_where_it_should() {
    let w = alone("<style>body{margin:0}#s{width:100px;height:100px;overflow:scroll;scroll-snap-type:y mandatory}#s p{height:100px;margin:0;scroll-snap-align:start}#t{width:100px;height:100px;overflow:auto}</style>
        <div id=s><p>1</p><p>2</p><p>3</p><p>4</p></div><div id=t><p style='height:9000px'>x</p></div><div style='height:5000px'></div>
        <script>var ends = []; for (const e of [s, t, document]) e.addEventListener('scrollend', () => ends.push(e.id ?? 'page'))</script>");
    at(&w.client, |p| {
        p.live(50);
        for (delta, want) in [(70.0, "100"), (130.0, "200"), (-60.0, "100")] {
            p.eval("ends = []; 0");
            p.s.command(Command::Mouse { kind: MouseKind::Move, point: (50.0, 50.0), mods: Mods::default() }, Instant::now());
            p.s.command(Command::Wheel { point: (50.0, 50.0), delta: (0.0, delta), mods: Mods::default(), notched: true }, Instant::now());
            p.live(1500);
            assert_eq!(p.eval("s.scrollTop + ' ' + ends.join()"), format!("{want} s"), "{delta}");
        }
        p.eval("ends = []; t.scrollTo({top: 3000, behavior: 'smooth'}); scrollTo({top: 700, behavior: 'smooth'}); 0");
        p.live(2500);
        assert_eq!(p.eval("[t.scrollTop, scrollY, ends.sort().join(' ')].join()"), "3000,700,page t");
        // One smooth scrolling takes over from another.
        p.eval("ends = []; t.scrollTo({top: 0, behavior: 'smooth'}); setTimeout(() => t.scrollTo({top: 5000, behavior: 'smooth'}), 60); 0");
        p.live(2500);
        assert_eq!(p.eval("[t.scrollTop, ends.join()].join()"), "5000,t");
        // Several things at once, one there and back.
        p.eval("ends = []; t.scrollTop = 10; t.scrollTop = 5000; s.scrollTop = 0; 0");
        p.live(500);
        println!("there and back: {}", p.eval("[t.scrollTop, s.scrollTop, ends.sort().join(' ')].join()"));
    });
}

/// The groups are what they were: by name, form and tree.
#[test]
fn tab_stops_once_in_each_radio_group() {
    let w = alone("<form id=f><input type=radio name=a id=a1><input type=radio name=a id=a2 checked></form><input type=radio name=a id=b1><input type=radio name=a id=b2>
        <input type=radio name=a id=a3 form=f><input type=radio id=n1><input type=radio id=n2><input type=radio name=d disabled checked><input type=radio name=d id=d1>
        <input type=radio name=e id=e1 checked style='display:none'><input type=radio name=e id=e2>
        <div id=h><template shadowrootmode=open><input type=radio name=a id=s1><input type=radio name=a id=s2></template></div><input id=last>
        <script>var seen = []; addEventListener('focusin', e => seen.push(e.composedPath()[0].id || e.target.id))</script>");
    at(&w.client, |p| {
        for _ in 0..9 {
            p.key(Key::Tab, Mods::default());
        }
        assert_eq!(p.eval("seen.join()"), "a2,b1,n1,n2,d1,e2,s1,last,a2");
    });
}

/// What the pointer does over something inert that is nested very deep.
#[test]
fn the_pointer_over_deep_inert_content() {
    let w = alone("<div id=r inert></div><script>let at = r; for (let i = 0; i < 400; i++) at = at.appendChild(document.createElement('div')); at.textContent = 'x'</script>");
    at(&w.client, |p| {
        let t = Instant::now();
        for i in 0..20 {
            p.s.command(Command::Mouse { kind: MouseKind::Move, point: (3.0 + i as f32 / 10.0, 8.0), mods: Mods::default() }, Instant::now());
        }
        println!("20 moves: {:?}", t.elapsed());
        assert!(t.elapsed() < Duration::from_secs(2));
    });
}
