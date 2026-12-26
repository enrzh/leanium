//! What stays open between a page and its servers: WebSockets, answers that
//! arrive bit by bit, and `EventSource`; and what a page leaves behind. Names
//! ending in `.test` lead to an "outside" server, which plays the public
//! internet, or, with "inside" in the name, to a private one.

use std::io::{BufRead, BufReader, Read, Write};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use lean_net::{AddressSpace, Client, ClientConfig, MemoryCookieJar};
use lean_shell::session::{Arrived, Cancel, Command, Hold, Navigation, PageSession, SessionOptions};
use lean_shell::{LoadOptions, PageLoader};

/// A request as the server saw it.
struct Seen {
    method: String,
    /// `host/path`.
    url: String,
    headers: Vec<(String, String)>,
    body: Vec<u8>,
}

impl Seen {
    fn header(&self, name: &str) -> &str {
        self.headers.iter().find(|(k, _)| k == name).map_or("-", |(_, v)| v)
    }
}

type Handler = Arc<dyn Fn(&Seen, &mut TcpStream) + Send + Sync>;

struct World {
    config: Box<dyn Fn() -> ClientConfig>,
    /// URL, `Origin` and `Cookie` of what was asked outside.
    log: Arc<Mutex<Vec<String>>>,
    inside: Arc<Mutex<Vec<String>>>,
}

fn serve(handler: Handler) -> (SocketAddr, Arc<Mutex<Vec<String>>>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    let log = Arc::<Mutex<Vec<String>>>::default();
    let seen = log.clone();
    std::thread::spawn(move || {
        for mut stream in listener.incoming().flatten() {
            let (handler, seen) = (handler.clone(), seen.clone());
            std::thread::spawn(move || {
                let mut reader = BufReader::new(stream.try_clone().unwrap());
                let mut lines = Vec::new();
                loop {
                    let mut line = String::new();
                    if reader.read_line(&mut line).unwrap_or(0) == 0 {
                        return;
                    }
                    if line.trim().is_empty() {
                        break;
                    }
                    lines.push(line.trim().to_owned());
                }
                let mut first = lines[0].split(' ').map(str::to_owned);
                let (method, path) = (first.next().unwrap(), first.next().unwrap());
                let headers = lines[1..].iter().filter_map(|l| l.split_once(':'));
                let headers = headers.map(|(k, v)| (k.to_ascii_lowercase(), v.trim().to_owned())).collect();
                let mut r = Seen { method, url: String::new(), headers, body: Vec::new() };
                r.url = format!("{}{path}", r.header("host").split(':').next().unwrap());
                r.body = vec![0; r.header("content-length").parse().unwrap_or(0)];
                if reader.read_exact(&mut r.body).is_err() {
                    return;
                }
                seen.lock().unwrap().push(format!("{} {} {}", r.url, r.header("origin"), r.header("cookie")));
                handler(&r, &mut stream);
            });
        }
    });
    (addr, log)
}

fn reply(stream: &mut TcpStream, headers: &str, body: &str) {
    let headers: String = headers.lines().map(|l| format!("{}\r\n", l.trim())).collect();
    let _ = write!(stream, "HTTP/1.1 200 X\r\n{headers}Content-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len());
}

/// Begins an answer without an end.
fn begin(stream: &mut TcpStream, headers: &str) {
    let headers: String = headers.lines().map(|l| format!("{}\r\n", l.trim())).collect();
    let _ = write!(stream, "HTTP/1.1 200 X\r\n{headers}Connection: close\r\n\r\n");
}

/// `http://a.test/` is `page`, with `headers`.
fn world(headers: &str, page: &str, more: impl Fn(&Seen, &mut TcpStream) + Send + Sync + 'static) -> World {
    let (headers, page) = (format!("content-type: text/html\n{headers}"), format!("<!doctype html><title>-</title>{page}"));
    let handler: Handler = Arc::new(move |seen, stream| match seen.url.as_str() {
        "a.test/" => reply(stream, &headers, &page),
        _ => more(seen, stream),
    });
    let ((out, log), (within, inside)) = (serve(handler.clone()), serve(handler));
    let config = Box::new(move || ClientConfig {
        cache_budget_bytes: 0,
        cookie_jar: Some(Arc::new(MemoryCookieJar::new())),
        test_address_spaces: vec![(out, AddressSpace::Public)],
        test_resolver: Some(Arc::new(move |host, _| {
            host.ends_with(".test").then(|| vec![if host.contains("inside") { within } else { out }])
        })),
        ..ClientConfig::default()
    });
    World { config, log, inside }
}

struct Page<'a> {
    s: PageSession<'a>,
    rung: Arc<(Mutex<bool>, std::sync::Condvar)>,
    /// How often the page was run.
    turns: usize,
}

impl Page<'_> {
    /// Runs the page as a window does, until the title is this. Sleeps until
    /// the page asks for a turn or its bell rings.
    fn titled(&mut self, wanted: &str) {
        let end = Instant::now() + Duration::from_secs(8);
        while self.s.title() != wanted {
            assert!(Instant::now() < end, "the title is '{}' and not '{wanted}'", self.s.title());
            self.turn(end);
        }
    }

    fn turn(&mut self, end: Instant) {
        let now = Instant::now();
        let at = self.s.wake_at(now).unwrap_or(end).min(end);
        if at > now {
            let rung = self.rung.0.lock().unwrap();
            let mut rung = self.rung.1.wait_timeout_while(rung, at - now, |r| !*r).unwrap().0;
            *rung = false;
        }
        self.turns += 1;
        self.s.run(Instant::now());
        self.s.refresh();
    }

    fn rest(&mut self, time: Duration) -> usize {
        let (end, before) = (Instant::now() + time, self.turns);
        while Instant::now() < end {
            self.turn(end);
        }
        self.turns - before
    }
}

impl World {
    fn load(&self) -> String {
        let page = PageLoader::with_config((self.config)()).load("http://a.test/", &LoadOptions::default()).unwrap();
        page.title().unwrap_or_default()
    }

    /// Opens the page to stay, and closes it.
    fn open<R>(&self, f: impl FnOnce(&mut Page) -> R) -> R {
        let client = Arc::new(Client::new((self.config)()));
        let mut arrived = Arrived::fetch(&client, &Navigation::to("http://a.test/"), SessionOptions::default()).unwrap();
        let mut s = PageSession::open(&mut arrived, None, None, true, &Cancel::default()).unwrap();
        let rung = Arc::new((Mutex::new(false), std::sync::Condvar::new()));
        let theirs = rung.clone();
        s.set_waker(Arc::new(move || {
            *theirs.0.lock().unwrap() = true;
            theirs.1.notify_all();
        }));
        let mut page = Page { s, rung, turns: 0 };
        let result = f(&mut page);
        page.s.close();
        result
    }

    /// Loads it once and opens it.
    fn both(&self, wanted: &str) {
        assert_eq!(self.load(), wanted);
        self.open(|p| p.titled(wanted));
    }

    fn asked(&self) -> Vec<String> {
        let mut all = std::mem::take(&mut *self.log.lock().unwrap());
        all.retain(|r| !r.starts_with("a.test/ "));
        all
    }
}

// ----- a WebSocket server, after RFC 6455 -----

fn sha1(data: &[u8]) -> [u8; 20] {
    let mut h = [0x6745_2301u32, 0xEFCD_AB89, 0x98BA_DCFE, 0x1032_5476, 0xC3D2_E1F0];
    let mut text = data.to_vec();
    text.push(0x80);
    text.resize(text.len().next_multiple_of(64), 0);
    if data.len() % 64 > 55 {
        text.resize(text.len() + 64, 0);
    }
    let at = text.len() - 8;
    text[at..].copy_from_slice(&(data.len() as u64 * 8).to_be_bytes());
    for block in text.chunks(64) {
        let mut w: Vec<u32> = block.chunks(4).map(|b| u32::from_be_bytes(b.try_into().unwrap())).collect();
        for i in 16..80 {
            w.push((w[i - 3] ^ w[i - 8] ^ w[i - 14] ^ w[i - 16]).rotate_left(1));
        }
        let [mut a, mut b, mut c, mut d, mut e] = h;
        for (i, w) in w.iter().enumerate() {
            let (f, k) = match i / 20 {
                0 => ((b & c) | (!b & d), 0x5A82_7999u32),
                1 => (b ^ c ^ d, 0x6ED9_EBA1),
                2 => ((b & c) | (b & d) | (c & d), 0x8F1B_BCDC),
                _ => (b ^ c ^ d, 0xCA62_C1D6),
            };
            let t = a.rotate_left(5).wrapping_add(f).wrapping_add(e).wrapping_add(k).wrapping_add(*w);
            (e, d, c, b, a) = (d, c, b.rotate_left(30), a, t);
        }
        for (h, x) in h.iter_mut().zip([a, b, c, d, e]) {
            *h = h.wrapping_add(x);
        }
    }
    let mut out = [0; 20];
    out.chunks_mut(4).zip(h).for_each(|(o, h)| o.copy_from_slice(&h.to_be_bytes()));
    out
}

fn base64(data: &[u8]) -> String {
    const LETTERS: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::new();
    for c in data.chunks(3) {
        let n = c.iter().fold(0u32, |n, b| n << 8 | u32::from(*b)) << (8 * (3 - c.len()));
        for i in 0..4 {
            out.push(if i <= c.len() { LETTERS[(n >> (18 - 6 * i) & 63) as usize] as char } else { '=' });
        }
    }
    out
}

/// Accepts a connection.
fn shake(seen: &Seen, stream: &mut TcpStream, headers: &str) {
    let key = format!("{}258EAFA5-E914-47DA-95CA-C5AB0DC85B11", seen.header("sec-websocket-key"));
    let accept = base64(&sha1(key.as_bytes()));
    let _ = write!(stream, "HTTP/1.1 101 X\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Accept: {accept}\r\n{headers}\r\n");
}

fn frame(op: u8, data: &[u8]) -> Vec<u8> {
    let mut out = vec![0x80 | op];
    match data.len() {
        n if n < 126 => out.push(n as u8),
        n if n < 65536 => {
            out.push(126);
            out.extend((n as u16).to_be_bytes());
        }
        n => {
            out.push(127);
            out.extend((n as u64).to_be_bytes());
        }
    }
    out.extend(data);
    out
}

/// The next message of the client. Compressed ones are not expected.
fn read(stream: &mut TcpStream) -> Option<(u8, Vec<u8>)> {
    let (first, mut all) = read_frame(stream)?;
    let mut last = first;
    while last & 0x80 == 0 {
        let (next, more) = read_frame(stream)?;
        all.extend(more);
        last = next;
    }
    Some((first & 15, all))
}

fn read_frame(stream: &mut TcpStream) -> Option<(u8, Vec<u8>)> {
    let mut head = [0; 2];
    stream.read_exact(&mut head).ok()?;
    let mut n = usize::from(head[1] & 127);
    if n >= 126 {
        let mut long = vec![0; if n == 126 { 2 } else { 8 }];
        stream.read_exact(&mut long).ok()?;
        n = long.iter().fold(0, |n, b| n << 8 | usize::from(*b));
    }
    let mut mask = [0; 4];
    stream.read_exact(&mut mask).ok()?;
    let mut data = vec![0; n];
    stream.read_exact(&mut data).ok()?;
    data.iter_mut().enumerate().for_each(|(i, b)| *b ^= mask[i % 4]);
    Some((head[0], data))
}

/// Sends back what it gets, and closes as it is told to.
fn echo(stream: &mut TcpStream) {
    while let Some((op, data)) = read(stream) {
        if stream.write_all(&frame(op, &data)).is_err() || op == 8 {
            return;
        }
    }
}

fn sockets(seen: &Seen, stream: &mut TcpStream) {
    match seen.url.split('/').nth(1).unwrap_or("") {
        "echo" => {
            let protocol = if seen.header("sec-websocket-protocol").contains("two") { "Sec-WebSocket-Protocol: two\r\n" } else { "" };
            shake(seen, stream, protocol);
            echo(stream);
        }
        "push" => {
            shake(seen, stream, "");
            for i in 0..3 {
                let _ = stream.write_all(&frame(1, format!("n{i}").as_bytes()));
                std::thread::sleep(Duration::from_millis(30));
            }
            let _ = stream.write_all(&frame(8, &[&4001u16.to_be_bytes()[..], b"enough"].concat()));
            let _ = read(stream);
        }
        "silent" => {
            shake(seen, stream, "");
            while read(stream).is_some() {}
        }
        "no-code" => {
            shake(seen, stream, "");
            let _ = stream.write_all(&frame(8, b""));
            let _ = read(stream);
        }
        "gone" => shake(seen, stream, ""),
        "liar" => {
            let _ = write!(stream, "HTTP/1.1 101 X\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Accept: AAAA\r\n\r\n");
        }
        "moved" => {
            let _ = write!(stream, "HTTP/1.1 302 X\r\nLocation: /echo\r\nContent-Length: 0\r\n\r\n");
        }
        "masked" => {
            shake(seen, stream, "");
            let _ = stream.write_all(&[0x81, 0x81, 1, 2, 3, 4, 5]);
            let _ = read(stream);
        }
        "not-text" => {
            shake(seen, stream, "");
            let _ = stream.write_all(&frame(1, &[0xff, 0xfe]));
            let _ = read(stream);
        }
        "endless" => {
            shake(seen, stream, "");
            // Claims eight exabytes.
            let _ = stream.write_all(&[0x82, 127, 0x7f, 255, 255, 255, 255, 255, 255, 255, 0]);
            let _ = read(stream);
        }
        _ => {}
    }
}

/// A page that notes what happens on a socket in its title.
fn noting(url: &str, more: &str) -> String {
    format!(
        "<script>const s = new WebSocket({url}); const log = []; const say = (t) => {{ log.push(t); document.title = log.join(' ') }};
        s.onopen = () => say('open'); s.onmessage = (e) => say(e.data); s.onerror = () => say('error');
        s.onclose = (e) => say(`close:${{e.code}}:${{e.reason}}:${{e.wasClean}}`); {more}</script>"
    )
}

#[test]
fn sockets_talk() {
    let cases = [
        ("'ws://a.test/echo'", "s.onopen = () => { s.send('hi'); s.send('ä€') }; s.onmessage = (e) => { say(e.data); if (log.length === 2) s.close(3001, 'bye') }", "hi ä€ close:3001:bye:true"),
        ("'/echo', ['one', 'two']", "s.onopen = () => { say(s.protocol + s.url); s.close() }", "twows://a.test/echo close:1005::true"),
        ("'ws://a.test/push'", "", "open n0 n1 n2 close:4001:enough:true"),
        ("'ws://a.test/no-code'", "", "open close:1005::true"),
        (
            "'ws://a.test/echo'",
            "s.binaryType = 'arraybuffer'; s.onopen = () => s.send(new Uint8Array(200000).fill(7));
             s.onmessage = (e) => { const b = new Uint8Array(e.data); say(b.length + ':' + b[199999] + ':' + s.bufferedAmount); s.close(1000) }",
            "200000:7:0 close:1000::true",
        ),
        // What goes wrong looks the same.
        ("'ws://a.test/gone'", "", "open error close:1006::false"),
        ("'ws://a.test/liar'", "", "error close:1006::false"),
        ("'ws://a.test/moved'", "", "error close:1006::false"),
        ("'ws://a.test/none'", "", "error close:1006::false"),
        ("'ws://a.test/masked'", "", "open error close:1006::false"),
        ("'ws://a.test/not-text'", "", "open error close:1006::false"),
        ("'ws://a.test/endless'", "", "open error close:1006::false"),
        ("'ws://inside.test/echo'", "", "error close:1006::false"),
    ];
    for (url, more, wanted) in cases {
        let w = world("", &noting(url, more), sockets);
        w.both(wanted);
        assert!(w.inside.lock().unwrap().is_empty());
    }
}

#[test]
fn who_a_socket_is_from() {
    // Policy of the page, URL; what the server saw.
    let cases = [
        ("", "ws://a.test/echo", Some("a.test/echo http://a.test s=1; l=1")),
        ("", "ws://b.test/echo", Some("b.test/echo http://a.test -")),
        ("connect-src 'self'", "ws://a.test/echo", Some("a.test/echo http://a.test s=1; l=1")),
        ("connect-src 'self'", "ws://b.test/echo", None),
        ("connect-src 'none'", "ws://a.test/echo", None),
        ("sandbox allow-scripts", "ws://a.test/echo", Some("a.test/echo null -")),
    ];
    for (policy, url, wanted) in cases {
        let headers = format!("content-security-policy: {policy}\nset-cookie: s=1; SameSite=Strict\nset-cookie: l=1");
        let w = world(&headers, &noting(&format!("'{url}'"), ""), sockets);
        let title = w.load();
        assert_eq!(title, if wanted.is_some() { "open" } else { "error close:1006::false" }, "{policy} {url}");
        assert_eq!(w.asked(), wanted.into_iter().collect::<Vec<_>>(), "{policy} {url}");
    }
}

#[test]
fn workers_have_sockets_and_rules_of_their_own() {
    let code = "const s = new WebSocket('ws://a.test/echo'); s.onopen = () => s.send('hi'); s.onmessage = (e) => { postMessage(e.data); s.close() }; s.onerror = () => postMessage('error')";
    let fetches = "fetch('http://a.test/data', { credentials: 'include' }).then((r) => r.text()).then(postMessage, (e) => postMessage(e.name))";
    let run = |worker: String, page: &str, own: &'static str, code: &'static str| {
        let headers = format!("set-cookie: c=1\n{page}");
        let html = format!("<script>const w = new Worker({worker}); w.onmessage = (e) => document.title = e.data</script>");
        let w = world(&headers, &html, move |seen, stream| match seen.url.as_str() {
            "a.test/w.js" => reply(stream, &format!("content-type: text/javascript\n{own}"), code),
            "a.test/data" if seen.header("origin") == "null" => {
                reply(stream, "access-control-allow-origin: null\naccess-control-allow-credentials: true", "for null")
            }
            "a.test/data" => reply(stream, "", "data"),
            _ => sockets(seen, stream),
        });
        let title = w.load();
        let mut asked = w.asked();
        asked.retain(|a| !a.starts_with("a.test/w.js"));
        (title, asked.join(","))
    };
    let own = || "'/w.js'".to_owned();
    let data = |code: &str| format!("'data:text/javascript,' + encodeURIComponent(`{code}`)");
    let is = |got: (String, String), title: &str, asked: &str| assert_eq!((got.0.as_str(), got.1.as_str()), (title, asked));
    const NONE: &str = "content-security-policy: connect-src 'none'";
    const SELF: &str = "content-security-policy: connect-src 'self'";
    is(run(own(), "", "", code), "hi", "a.test/echo http://a.test c=1");
    is(run(own(), "", NONE, code), "error", "");
    is(run(own(), NONE, SELF, code), "hi", "a.test/echo http://a.test c=1");
    is(run(own(), NONE, "", code), "error", "");
    is(run(data(code), "", "", code), "hi", "a.test/echo null -");
    is(run(data(code), NONE, "", code), "error", "");
    is(run(own(), NONE, SELF, fetches), "data", "a.test/data - c=1");
    is(run(own(), "", NONE, fetches), "TypeError", "");
    is(run(data(fetches), "", "", fetches), "for null", "a.test/data null -");
}

#[test]
fn a_page_with_a_socket_sleeps_but_is_not_frozen() {
    let w = world("", &noting("'ws://a.test/late'", ""), |seen, stream| {
        shake(seen, stream, "");
        std::thread::sleep(Duration::from_millis(1500));
        let _ = stream.write_all(&frame(1, b"late"));
        echo(stream);
    });
    w.open(|p| {
        p.titled("open");
        p.rest(Duration::from_millis(300));
        let turns = p.rest(Duration::from_millis(500));
        assert!(turns <= 3, "{turns} turns in half a second without news");
        assert!(!p.s.is_fetching());
        assert_eq!(p.s.hold(), Some(Hold::Fetching));
        p.s.command(Command::Visible(false), Instant::now());
        p.s.command(Command::Freeze, Instant::now());
        assert!(!p.s.is_frozen() && !p.s.can_freeze());
        p.titled("open late");
        // It can once the page has closed it.
        p.s.command(Command::Eval("s.close()".into()), Instant::now());
        p.titled("open late close:1005::true");
        p.s.command(Command::Freeze, Instant::now());
        assert!(p.s.is_frozen());
    });
}

/// A server that sends all it can is slowed down by a page that is busy.
#[test]
fn a_flood_is_dammed() {
    let sent = Arc::new(AtomicUsize::new(0));
    let count = sent.clone();
    let page = noting("'ws://a.test/flood'", "let n = 0; s.onopen = null; s.onmessage = (e) => { n += e.data.length; if (n === 40 * 65536 * 16) say('all') };
        const until = performance.now() + 600; while (performance.now() < until);");
    let w = world("", &page, move |seen, stream| {
        shake(seen, stream, "");
        for _ in 0..40 * 16 {
            if stream.write_all(&frame(1, &[b'x'; 65536])).is_err() {
                return;
            }
            count.fetch_add(65536, Ordering::SeqCst);
        }
        let _ = read(stream);
    });
    w.open(|p| {
        // The page has let nothing in so far but what fits into the queues.
        p.s.command(Command::Eval("{ const until = performance.now() + 300; while (performance.now() < until); }".into()), Instant::now());
        let early = sent.load(Ordering::SeqCst);
        assert!(early < 20 << 20, "{early} bytes were taken");
        p.titled("all");
    });
}

#[test]
fn sockets_end_with_the_page() {
    let ends = Arc::new(AtomicUsize::new(0));
    let count = ends.clone();
    let w = world("", &noting("'ws://a.test/wait'", ""), move |seen, stream| {
        shake(seen, stream, "");
        while read(stream).is_some() {}
        count.fetch_add(1, Ordering::SeqCst);
    });
    let started = Instant::now();
    w.both("open");
    assert!(started.elapsed() < Duration::from_secs(4), "an idle socket does not keep a page from being finished");
    let end = Instant::now() + Duration::from_secs(3);
    while ends.load(Ordering::SeqCst) < 2 {
        assert!(Instant::now() < end, "the connections are still there");
        std::thread::sleep(Duration::from_millis(5));
    }
}

#[test]
fn answers_come_bit_by_bit() {
    // The second half is only sent once the page has reported the first.
    let page = "<script>(async () => {
        const r = await fetch('/slow'); const reader = r.body.getReader(); const d = new TextDecoder(); let all = r.status + ':';
        for (;;) { const { done, value } = await reader.read(); if (done) break; all += d.decode(value) + '|'; if (all.endsWith('one|')) fetch('/got') }
        document.title = all })().catch((e) => document.title = e.name)</script>";
    let got = Arc::new((Mutex::new(false), std::sync::Condvar::new()));
    let w = world("", page, move |seen, stream| match seen.url.as_str() {
        "a.test/slow" => {
            begin(stream, "content-type: text/plain");
            let _ = stream.write_all(b"one");
            let mut there = got.1.wait_timeout_while(got.0.lock().unwrap(), Duration::from_secs(3), |g| !*g).unwrap().0;
            let _ = stream.write_all(if *there { b"two" } else { b"never" });
            *there = false;
        }
        _ => {
            reply(stream, "", "");
            *got.0.lock().unwrap() = true;
            got.1.notify_all();
        }
    });
    w.both("200:one|two|");
}

#[test]
fn half_an_answer_is_not_enough() {
    // Rules hold before the first byte is handed over, and at the end.
    let read = |url: &str, options: &str| {
        format!("<script>fetch('{url}', {options}).then((r) => r.text()).then((t) => document.title = 'got ' + t, (e) => document.title = e.name)</script>")
    };
    let serve = |seen: &Seen, stream: &mut TcpStream| match seen.url.split_once('/').unwrap().1 {
        "broken" => {
            let _ = write!(stream, "HTTP/1.1 200 X\r\nContent-Length: 100\r\n\r\nhalf");
        }
        _ => {
            begin(stream, "content-type: text/plain");
            let _ = stream.write_all(b"text");
        }
    };
    const GOOD: &str = "sha256-mC2ePrmW9VnmM/TRZDLxqGhL2qdhWHUs5kL1yucWqQo=";
    let cases = [
        ("/broken", "{}".to_owned(), "TypeError"),
        ("/text", "{}".to_owned(), "got text"),
        ("http://b.test/text", "{}".to_owned(), "TypeError"),
        ("http://b.test/text", "{ mode: 'no-cors' }".to_owned(), "got"),
        ("http://inside.test/text", "{ mode: 'no-cors' }".to_owned(), "TypeError"),
        ("/text", format!("{{ integrity: '{GOOD}' }}"), "TypeError"),
    ];
    for (url, options, wanted) in cases {
        let w = world("", &read(url, &options), serve);
        w.both(wanted);
        assert!(w.inside.lock().unwrap().is_empty());
    }
}

#[test]
fn an_answer_nobody_reads_is_not_loaded() {
    let sent = Arc::new(AtomicUsize::new(0));
    let count = sent.clone();
    let page = "<script>const stop = new AbortController(); let r;
        fetch('/big', { signal: stop.signal }).then((x) => { r = x; document.title = 'here' })</script>";
    let w = world("", page, move |_, stream| {
        begin(stream, "content-type: text/plain");
        while stream.write_all(&[b'x'; 65536]).is_ok() {
            count.fetch_add(65536, Ordering::SeqCst);
        }
        count.store(usize::MAX, Ordering::SeqCst);
    });
    w.open(|p| {
        p.titled("here");
        p.rest(Duration::from_millis(400));
        let before = sent.load(Ordering::SeqCst);
        p.rest(Duration::from_millis(200));
        assert_eq!(sent.load(Ordering::SeqCst), before, "it goes on");
        assert!(before < 12 << 20, "{before} bytes were taken");
        p.s.command(Command::Eval("stop.abort()".into()), Instant::now());
        p.rest(Duration::from_millis(300));
        assert_eq!(sent.load(Ordering::SeqCst), usize::MAX, "the connection is still there");
        assert!(p.s.can_freeze());
    });
}

/// More answers that never end than there are threads. They are of several
/// hosts, as there are only so many connections to one.
#[test]
fn slow_answers_do_not_hold_up_others() {
    let page = "<script>for (let i = 0; i < 12; i++) fetch(`http://h${i}.test/hang`, { mode: 'no-cors' }).catch(() => {});
        fetch('/quick').then((r) => r.text()).then((t) => document.title = t)</script>";
    let w = world("", page, |seen, stream| {
        if seen.url.contains("hang") {
            std::thread::sleep(Duration::from_secs(9));
        }
        reply(stream, "", "quick");
    });
    w.open(|p| p.titled("quick"));
}

#[test]
fn events_arrive_and_the_page_connects_again() {
    let page = "<script>const log = []; const es = new EventSource('/events'); es.onmessage = (e) => {
        log.push(e.data + (e.lastEventId ? '#' + e.lastEventId : '')); document.title = log.join(' ') };</script>";
    let visits = Arc::new(AtomicUsize::new(0));
    let w = world("", page, move |seen, stream| {
        begin(stream, "content-type: text/event-stream");
        if seen.header("last-event-id") == "7" {
            let _ = stream.write_all(b"data: again\n\n");
            let _ = stream.read(&mut [0]);
            return;
        }
        visits.fetch_add(1, Ordering::SeqCst);
        let _ = stream.write_all(b"retry: 50\ndata: a\n\n");
        std::thread::sleep(Duration::from_millis(80));
        let _ = stream.write_all(b"id: 7\ndata: b\ndata: c\n\n");
    });
    w.open(|p| {
        p.titled("a b\nc#7 again#7".split_whitespace().collect::<Vec<_>>().join(" ").as_str());
        assert_eq!(p.s.hold(), Some(Hold::Fetching), "more may come");
        assert!(!p.s.is_fetching(), "but the page is loaded");
        p.rest(Duration::from_millis(200));
        let turns = p.rest(Duration::from_millis(400));
        assert!(turns <= 3, "{turns} turns without news");
        p.s.command(Command::Eval("es.close()".into()), Instant::now());
        p.rest(Duration::from_millis(100));
        assert!(p.s.can_freeze());
    });
}

#[test]
fn an_open_stream_does_not_hold_up_a_capture() {
    let page = "<script>new EventSource('/events').onmessage = (e) => document.title = e.data</script>";
    let w = world("", page, |_, stream| {
        begin(stream, "content-type: text/event-stream");
        let _ = stream.write_all(b"data: news\n\n");
        let _ = stream.read(&mut [0]);
    });
    let started = Instant::now();
    assert_eq!(w.load(), "news");
    assert!(started.elapsed() < Duration::from_millis(1300), "{:?}", started.elapsed());
}

#[test]
fn last_words() {
    let bodies = Arc::new(Mutex::new(Vec::new()));
    let seen_bodies = bodies.clone();
    let page = "<script>document.title = 'here';
        addEventListener('pagehide', () => { navigator.sendBeacon('/beacon', 'bye'); fetch('/kept', { method: 'POST', body: 'k', keepalive: true }); fetch('/not-kept') });
        document.addEventListener('visibilitychange', () => navigator.sendBeacon('/hidden', document.visibilityState));</script>";
    let w = world("", page, move |seen, stream| {
        // The page is long gone when the answer comes.
        std::thread::sleep(Duration::from_millis(50));
        if seen.url.ends_with("/not-kept") {
            // Whether it gets here before the page is gone is open.
            return;
        }
        seen_bodies.lock().unwrap().push(format!("{} {} {}", seen.method, seen.url, String::from_utf8_lossy(&seen.body)));
        reply(stream, "", "");
    });
    w.open(|p| p.titled("here"));
    let end = Instant::now() + Duration::from_secs(3);
    while bodies.lock().unwrap().len() < 3 && Instant::now() < end {
        std::thread::sleep(Duration::from_millis(5));
    }
    let mut all = bodies.lock().unwrap().clone();
    all.sort();
    assert_eq!(all, ["POST a.test/beacon bye", "POST a.test/hidden hidden", "POST a.test/kept k"]);
}

#[test]
fn a_page_leaves_little_behind() {
    // Together no more than 64 KiB at a time; and nobody waits for them.
    let page = "<script>const x = 'x'.repeat(30000); const send = () => fetch('/kept', { method: 'POST', body: x, keepalive: true }).then(() => 'sent', (e) => e.name);
        const all = [send(), send(), send()]; navigator.sendBeacon('/beacon', x.repeat(3)); all[2].then((t) => document.title = t);
        addEventListener('pagehide', () => { for (;;); });</script>";
    let w = world("", page, |_, stream| {
        std::thread::sleep(Duration::from_millis(1500));
        reply(stream, "", "");
    });
    let started = Instant::now();
    assert_eq!(w.load(), "TypeError");
    assert!(started.elapsed() < Duration::from_millis(1200), "{:?}", started.elapsed());
    // They may still be on their way.
    let (mut asked, end) = (w.asked(), Instant::now() + Duration::from_secs(3));
    while asked.len() < 2 && Instant::now() < end {
        std::thread::sleep(Duration::from_millis(5));
        asked.extend(w.asked());
    }
    std::thread::sleep(Duration::from_millis(100));
    asked.extend(w.asked());
    assert_eq!(asked.len(), 2, "{asked:?}");
    let left = w.open(|p| {
        p.titled("TypeError");
        Instant::now()
    });
    assert!(left.elapsed() < Duration::from_millis(1000), "a page cannot refuse to go");
}

/// Answers that are never read, of a page that goes, of a request that is aborted,
/// and of a frame that goes: the browser ends the connection long before its time.
#[test]
fn nobody_waits_for_answers_that_nobody_reads() {
    let pages = [
        ("fetch('/big', { keepalive: true }).then((r) => { window.r = r; document.title = 'here' })", false),
        ("const c = new AbortController(); fetch('/big', { keepalive: true, signal: c.signal }).then((r) => { window.r = r; setTimeout(() => { c.abort(); document.title = 'here' }, 200) })", true),
        ("onmessage = () => setTimeout(() => { f.remove(); document.title = 'here' }, 200); const f = document.createElement('iframe'); f.src = '/frame'; document.body.append(f)", true),
    ];
    for (script, stays) in pages {
        let ended = Arc::new(AtomicUsize::new(0));
        let theirs = ended.clone();
        let w = world("", &format!("<body><script>{script}</script>"), move |seen, stream| match seen.url.as_str() {
            "a.test/big" => {
                begin(stream, "content-type: text/plain");
                // More than all buffers on the way hold.
                while stream.write_all(&[b'x'; 1 << 16]).is_ok() {}
                theirs.fetch_add(1, Ordering::SeqCst);
            }
            "a.test/frame" => reply(stream, "content-type: text/html", "<script>fetch('/big', { keepalive: true }).then((r) => { window.r = r; parent.postMessage(1, '*') })</script>"),
            _ => reply(stream, "", ""),
        });
        let has_ended = || {
            let end = Instant::now() + Duration::from_secs(5);
            while ended.load(Ordering::SeqCst) == 0 && Instant::now() < end {
                std::thread::sleep(Duration::from_millis(5));
            }
            ended.load(Ordering::SeqCst) > 0
        };
        w.open(|p| {
            p.titled("here");
            // An abort is passed on by the next turn.
            p.rest(Duration::from_millis(100));
            assert!(!stays || has_ended(), "{script}");
        });
        assert!(has_ended(), "{script}");
    }
}

#[test]
fn the_state_of_the_document_changes_in_order() {
    let page = "<script>const log = []; const say = (t) => log.push(t + ':' + document.readyState);
        document.onreadystatechange = () => say('state'); document.addEventListener('DOMContentLoaded', () => say('content'));
        onload = () => { say('load'); setTimeout(() => document.title = log.join(' ')) }; say('first')</script>
        <script defer src=/defer.js></script><script type=module>say('module')</script><img src=/i.png><script>say('last')</script>";
    let w = world("", page, |seen, stream| match seen.url.as_str() {
        "a.test/defer.js" => reply(stream, "content-type: text/javascript", "say('defer')"),
        _ => reply(stream, "", ""),
    });
    w.both("first:loading last:loading state:interactive defer:interactive module:interactive content:interactive state:complete load:complete");
    // The engine starts after the end of the document.
    let w = world("", "<p>text<body onload=\"document.title = document.readyState\">", |_, stream| reply(stream, "", ""));
    w.both("complete");
}

/// The three ways to load a page again.
#[test]
fn reloads_go_by_the_cache_or_past_it() {
    let n = Arc::new(AtomicUsize::new(0));
    let handler: Handler = Arc::new(move |seen, stream| {
        let count = n.fetch_add(1, Ordering::SeqCst);
        let kind = seen.url.split('/').next_back().unwrap();
        match kind {
            "s.js" => reply(stream, "content-type: text/javascript\ncache-control: max-age=1000", &format!("var n = {count}")),
            _ => reply(stream, "content-type: text/html\ncache-control: max-age=0\netag: \"x\"", "<title>-</title><script src=s.js></script><script>document.title = n</script>"),
        }
    });
    let (addr, log) = serve(handler);
    let loader = PageLoader::with_config(ClientConfig::default());
    let load = |cache_mode| {
        log.lock().unwrap().clear();
        let options = LoadOptions { cache_mode, ..LoadOptions::default() };
        let page = loader.load(&format!("http://{addr}/"), &options).map(|_| ()).is_ok();
        (page, log.lock().unwrap().len())
    };
    use lean_net::CacheMode::*;
    assert_eq!(load(OnlyIfCached), (false, 0), "nothing is there");
    assert_eq!(load(Default), (true, 2));
    assert_eq!(load(Default), (true, 1), "the document is stale");
    assert_eq!(load(ForceCache), (true, 0), "back and forward");
    assert_eq!(load(OnlyIfCached), (true, 0));
    assert_eq!(load(NoCache), (true, 1), "a reload");
    assert_eq!(load(Reload), (true, 2), "a hard one");
}
