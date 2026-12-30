//! Workers: where their scripts may come from, how a page waits for them, and
//! what happens with those that do not behave. Names ending in `.test` lead to
//! an "outside" server, which plays the public internet, or, with "inside" in
//! the name, to a private one.

use std::io::{BufRead, BufReader, Write};
use std::net::{SocketAddr, TcpListener};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use lean_js::Activity;
use lean_mem::MemoryPressure;
use lean_net::{AddressSpace, Client, ClientConfig};
use lean_shell::session::{Arrived, Cancel, Command, Navigation, PageSession, SessionOptions, Update};
use lean_shell::{LoadOptions, LoadedPage, PageLoader};

/// Status, header lines, body.
type Reply = (u16, String, String);
type Handler = Arc<dyn Fn(&str) -> Option<Reply> + Send + Sync>;

const JS: &str = "content-type: text/javascript";

fn js(body: &str) -> Option<Reply> {
    Some((200, JS.into(), body.into()))
}

/// A server on 127.0.0.1. The handler gets `host/path`; what it does not know is
/// not found. The log has path, `Referer` and `Cookie`.
fn serve(handler: Handler) -> (SocketAddr, Arc<Mutex<Vec<String>>>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    let log = Arc::<Mutex<Vec<String>>>::default();
    let seen = log.clone();
    std::thread::spawn(move || {
        for mut stream in listener.incoming().flatten() {
            let (handler, seen) = (handler.clone(), seen.clone());
            std::thread::spawn(move || {
                let (mut path, mut host, mut referer) = (String::new(), String::new(), String::new());
                for line in BufReader::new(&stream).lines().map_while(Result::ok).take_while(|l| !l.is_empty()) {
                    match line.split_once(": ") {
                        Some((k, v)) if k.eq_ignore_ascii_case("host") => host = v.into(),
                        Some((k, v)) if k.eq_ignore_ascii_case("referer") => referer = v.into(),
                        None => path = line.split(' ').nth(1).unwrap_or_default().into(),
                        _ => {}
                    }
                }
                let url = host + &path;
                seen.lock().unwrap().push(format!("{url} < {referer}"));
                let (status, headers, body) = handler(&url).unwrap_or((404, String::new(), String::new()));
                let headers: String = headers.lines().map(|l| format!("{}\r\n", l.trim())).collect();
                let _ = write!(
                    stream,
                    "HTTP/1.1 {status} X\r\n{headers}Content-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
            });
        }
    });
    (addr, log)
}

struct World {
    config: Box<dyn Fn() -> ClientConfig>,
    log: Arc<Mutex<Vec<String>>>,
    inside: Arc<Mutex<Vec<String>>>,
}

/// `http://a.test/` is `page`, with `headers`.
fn world(headers: &str, page: &str, more: impl Fn(&str) -> Option<Reply> + Send + Sync + 'static) -> World {
    let (headers, page) = (format!("content-type: text/html\n{headers}"), format!("<!doctype html><title>-</title>{page}"));
    let handler: Handler = Arc::new(move |url| match url {
        "a.test/" => Some((200, headers.clone(), page.clone())),
        _ => more(url),
    });
    let ((out, log), (within, inside)) = (serve(handler.clone()), serve(handler));
    let config = Box::new(move || ClientConfig {
        cache_budget_bytes: 0,
        test_address_spaces: vec![(out, AddressSpace::Public)],
        test_resolver: Some(Arc::new(move |host, _| {
            host.ends_with(".test").then(|| vec![if host.contains("inside") { within } else { out }])
        })),
        ..ClientConfig::default()
    });
    World { config, log, inside }
}

impl World {
    fn load(&self) -> LoadedPage {
        self.load_with(&LoadOptions::default())
    }

    fn load_with(&self, options: &LoadOptions) -> LoadedPage {
        PageLoader::with_config((self.config)()).load("http://a.test/", options).unwrap()
    }

    /// Opens the page to stay.
    fn open<R>(&self, options: SessionOptions, visible: bool, f: impl FnOnce(&mut Page) -> R) -> R {
        let client = Arc::new(Client::new((self.config)()));
        let mut arrived = Arrived::fetch(&client, &Navigation::to("http://a.test/"), options).unwrap();
        let s = PageSession::open(&mut arrived, None, None, visible, &Cancel::default()).unwrap();
        let mut page = Page { s, console: Vec::new() };
        f(&mut page)
    }

    fn requests(&self) -> Vec<String> {
        let mut all = std::mem::take(&mut *self.log.lock().unwrap());
        all.retain(|r| !r.starts_with("a.test/ "));
        all.sort();
        all
    }
}

fn title(page: &LoadedPage) -> String {
    page.title().unwrap_or_default()
}

/// What a page does with a worker whose messages go to the title.
fn shows(url: &str, options: &str) -> String {
    format!(
        "<script>const w = new Worker({url}, {options}); w.onmessage = e => document.title = e.data;
         w.onerror = e => {{ e.preventDefault(); document.title = 'error' }}</script>"
    )
}

struct Page<'a> {
    s: PageSession<'a>,
    console: Vec<String>,
}

impl Page<'_> {
    fn turn(&mut self) {
        let now = Instant::now();
        if self.s.wake_at(now).is_some_and(|t| t <= now) {
            self.s.run(now);
        }
        self.s.refresh();
        for u in self.s.take_updates() {
            if let Update::Console(text) = u {
                self.console.push(text);
            }
        }
        std::thread::sleep(Duration::from_millis(1));
    }

    fn until(&mut self, what: &str, f: impl Fn(&mut Page) -> bool) {
        let end = Instant::now() + Duration::from_secs(10);
        while !f(self) {
            assert!(Instant::now() < end, "{what}: title {}, console {:?}", self.s.title(), self.console);
            self.turn();
        }
    }

    fn titled(&mut self, title: &str) {
        self.until(title, |p| p.s.title() == title);
    }

    fn spend(&mut self, time: Duration) {
        let end = Instant::now() + time;
        while Instant::now() < end {
            self.turn();
        }
    }
}

fn settled_frame(worker: &'static str, before: &str, after: &str, expected: &str) {
    let html = format!("<script>
        new Worker('/clock.js').onmessage = e => {{
            if (e.data === 'ready') {{
                document.title = 'start';
                setTimeout(() => {{
                    {before}
                    setTimeout(() => document.title = 'early', 100);
                }}, 400);
            }} else {{
                {after}
            }}
        }};
    </script>");
    let w = world("", &html, |url| match url {
        "a.test/clock.js" => js(worker),
        _ => None,
    });
    let mut options = LoadOptions::default();
    options.scripts.budget = Duration::from_secs(1);
    let page = w.load_with(&options);
    let r = page.scripts.as_ref().unwrap();
    assert_eq!(title(&page), expected, "{r:?}");
    assert!(!r.timed_out && r.workers_stopped == 0, "{r:?}");
}

const SILENT: &str = "setTimeout(() => {}, 250); postMessage('ready')";
const PING: &str = "setTimeout(() => postMessage('ping'), 180); postMessage('ready')";
const OLD_FRAME: &str = "requestAnimationFrame(() => document.title += '+old')";

fn settled_response(worker: &'static str, request: &str, expected: &str) {
    let html = format!("<script>
        new Worker('/clock.js').onmessage = () => {{
            document.title = 'start';
            {request}
            setTimeout(() => {{
                setTimeout(() => document.title = 'early', 60);
            }}, 400);
        }};
    </script>");
    let w = world("", &html, |url| match url {
        "a.test/clock.js" => js(worker),
        "a.test/kept" => {
            std::thread::sleep(Duration::from_millis(140));
            js("")
        }
        _ => None,
    });
    let mut options = LoadOptions::default();
    options.scripts.budget = Duration::from_secs(1);
    let page = w.load_with(&options);
    let r = page.scripts.as_ref().unwrap();
    assert_eq!(title(&page), expected, "{r:?}");
    assert!(!r.timed_out && r.workers_stopped == 0, "{r:?}");
}

const KEPT: &str = "fetch('/kept', {keepalive:true})";

#[test]
fn settled_response_without_worker_timer() {
    settled_response("postMessage('ready')", KEPT, "start");
}

#[test]
fn settled_response_without_fetch() {
    settled_response(SILENT, "", "start");
}

#[test]
fn settled_response_does_not_wake_an_old_timer() {
    settled_response(SILENT, KEPT, "start");
}

#[test]
fn settled_response_can_schedule_a_new_timer() {
    settled_response(SILENT, "fetch('/kept', {keepalive:true}).then(() => setTimeout(() => document.title += '+new', 90))", "start+new");
}

#[test]
fn settled_frame_without_a_worker_timer() {
    settled_frame("postMessage('ready')", OLD_FRAME, "", "start");
}

#[test]
fn settled_frame_silent_worker_without_frame() {
    settled_frame(SILENT, "", "", "start");
}

#[test]
fn settled_frame_does_not_wake_an_old_timer() {
    settled_frame(SILENT, "requestAnimationFrame(() => {})", "", "start");
}

#[test]
fn settled_frame_ignores_a_worker_ping() {
    settled_frame(PING, OLD_FRAME, "", "start");
}

#[test]
fn settled_frame_allows_a_new_timer() {
    settled_frame(PING, OLD_FRAME, "setTimeout(() => document.title += '+timer', 150)", "start+timer");
}

#[test]
fn settled_frame_allows_a_new_frame_and_timer() {
    settled_frame(PING, OLD_FRAME, "
        requestAnimationFrame(() => document.title += '+new');
        setTimeout(() => document.title += '+timer', 150);
    ", "start+new+timer");
}

#[test]
fn settled_frame_keeps_only_the_new_animation() {
    settled_frame(PING, "
        requestAnimationFrame(function old() {
            document.title += '+old';
            requestAnimationFrame(old);
        });
    ", "
        requestAnimationFrame(() => requestAnimationFrame(() => document.title += '+new'));
    ", "start+new");
}

fn settled_interval(start: &str, worker: &'static str) {
    let html = format!("<script>
        function start() {{
            document.title = 'start';
            let i = 0;
            setTimeout(() => setInterval(() => document.title = String(++i), 100), 400);
        }}
        {start}
    </script>");
    let w = world("", &html, move |url| match url {
        "a.test/clock.js" => js(worker),
        _ => None,
    });
    let mut options = LoadOptions::default();
    options.scripts.budget = Duration::from_secs(1);
    let page = w.load_with(&options);
    let r = page.scripts.as_ref().unwrap();
    assert_eq!(title(&page), "start", "{r:?}");
    assert!(r.skipped > Duration::from_millis(300) && r.skipped < Duration::from_millis(450), "{r:?}");
    assert!(!r.timed_out && r.workers_stopped == 0, "{r:?}");
}

#[test]
fn settled_interval_without_a_worker() {
    settled_interval("start()", "");
}

#[test]
fn settled_interval_with_a_silent_worker() {
    settled_interval("new Worker('/clock.js').onmessage = start", "setTimeout(() => {}, 220); postMessage('ready')");
}

#[test]
fn settled_interval_with_a_recurring_worker() {
    settled_interval("new Worker('/clock.js').onmessage = start", "setInterval(() => {}, 80); postMessage('ready')");
}

#[test]
fn settled_interval_ignores_a_worker_ping() {
    settled_interval(
        "new Worker('/clock.js').onmessage = e => { if (e.data === 'ready') start() }",
        "setTimeout(() => postMessage('ping'), 180); postMessage('ready')",
    );
}

#[test]
fn settled_interval_ignores_recurring_worker_pings() {
    settled_interval(
        "new Worker('/clock.js').onmessage = e => { if (e.data === 'ready') start() }",
        "setInterval(() => postMessage('ping'), 180); postMessage('ready')",
    );
}

fn after_settled_interval(on_ping: &str) {
    let html = format!("<script>
        new Worker('/clock.js').onmessage = e => {{
            if (e.data === 'ready') {{
                document.title = 'start';
                setTimeout(() => setInterval(() => document.title = 'early', 200), 400);
            }} else {{
                {on_ping}
            }}
        }};
    </script>");
    let w = world("", &html, |url| match url {
        "a.test/clock.js" => js("setTimeout(() => postMessage('ping'), 180); postMessage('ready')"),
        _ => None,
    });
    let mut options = LoadOptions::default();
    options.scripts.budget = Duration::from_secs(1);
    let page = w.load_with(&options);
    let r = page.scripts.as_ref().unwrap();
    assert_eq!(title(&page), "start+awake", "{r:?}");
    assert!(!r.timed_out && r.workers_stopped == 0, "{r:?}");
}

#[test]
fn settled_interval_does_not_replace_a_new_timer() {
    after_settled_interval("setTimeout(() => document.title += '+awake', 250)");
}

#[test]
fn settled_interval_does_not_replace_a_new_frame() {
    after_settled_interval("requestAnimationFrame(() => document.title += '+awake')");
}

#[test]
fn settled_interval_wakes_for_a_worker_message() {
    let w = world("", "<script>
        let timer;
        const w = new Worker('/clock.js');
        w.onmessage = e => {
            if (e.data === 'ready') {
                document.title = 'start';
                setTimeout(() => {
                    timer = setInterval(() => document.title = 'early', 100);
                }, 400);
            } else {
                clearInterval(timer);
                const title = document.title;
                setTimeout(() => document.title = title + '+awake', 450);
            }
        };
    </script>", |url| match url {
        "a.test/clock.js" => js("setTimeout(() => postMessage('wake'), 180); postMessage('ready')"),
        _ => None,
    });
    let page = w.load();
    assert_eq!(title(&page), "start+awake");
    assert!(!page.scripts.unwrap().timed_out);
}

fn page_timer_with_worker(worker: &'static str, expected: &str) {
    let w = world("", "<script>
        const w = new Worker('/clock.js');
        let frame = '';
        w.onmessage = e => {
            if (e.data === 'ready') {
                document.title = 'start';
                setTimeout(() => document.title = 'finished' + frame, 450);
            } else {
                frame = e.data;
                document.title += frame;
            }
        };
    </script>", move |url| match url {
        "a.test/clock.js" => js(worker),
        _ => None,
    });
    let mut options = LoadOptions::default();
    options.scripts.budget = Duration::from_secs(2);
    let page = w.load_with(&options);
    assert_eq!(title(&page), expected);
    let r = page.scripts.unwrap();
    assert!(!r.timed_out && r.workers_stopped == 0, "{r:?}");
    assert!(r.skipped > Duration::from_millis(300), "{r:?}");
}

#[test]
fn page_timer_survives_an_idle_worker_interval() {
    page_timer_with_worker("setInterval(() => {}, 80); postMessage('ready')", "finished");
}

#[test]
fn page_timer_survives_a_silent_worker_timeout() {
    page_timer_with_worker("setTimeout(() => {}, 275); postMessage('ready')", "finished");
}

#[test]
fn page_timer_after_a_quiet_callback_still_runs() {
    let w = world("", "<script>
        const w = new Worker('/clock.js');
        w.onmessage = () => {
            document.title = 'start';
            setTimeout(() => setTimeout(() => document.title = 'finished', 450), 180);
        };
    </script>", |url| match url {
        "a.test/clock.js" => js("setInterval(() => {}, 80); postMessage('ready')"),
        _ => None,
    });
    let page = w.load();
    assert_eq!(title(&page), "finished");
    assert!(!page.scripts.unwrap().timed_out);
}

#[test]
fn page_timer_and_a_worker_frame_both_run() {
    page_timer_with_worker(
        "postMessage('ready'); setTimeout(() => requestAnimationFrame(() => postMessage('+frame')), 180)",
        "finished+frame",
    );
}

#[test]
fn capture_waits_for_a_worker_frame_after_a_timer() {
    let w = world("", &shows("'/draw.js'", "{}"), |url| match url {
        "a.test/draw.js" => js("postMessage('scheduled');
            setTimeout(() => requestAnimationFrame(() => postMessage('drawn')), 150)"),
        _ => None,
    });
    let page = w.load();
    assert_eq!(title(&page), "drawn");
    assert!(!page.scripts.unwrap().timed_out);
}

#[test]
fn capture_finishes_with_a_recurring_worker_timer() {
    let w = world("", &shows("'/repeat.js'", "{}"), |url| match url {
        "a.test/repeat.js" => js("setInterval(() => {}, 16); postMessage('started')"),
        _ => None,
    });
    let page = w.load();
    assert_eq!(title(&page), "started");
    let r = page.scripts.unwrap();
    assert!(!r.timed_out && r.workers_stopped == 0, "{r:?}");
}

#[test]
fn capture_finishes_with_periodic_worker_updates() {
    let w = world("", &shows("'/repeat.js'", "{}"), |url| match url {
        "a.test/repeat.js" => js("let i = 0; postMessage(i); setInterval(() => postMessage(++i), 150)"),
        _ => None,
    });
    let page = w.load();
    let ticks = title(&page).parse::<u32>().unwrap();
    assert!(ticks > 0, "no interval message arrived");
    let r = page.scripts.unwrap();
    assert!(!r.timed_out && r.workers_stopped == 0, "{ticks} ticks: {r:?}");
}

#[test]
fn worker_grace_ends_during_frequent_title_changes() {
    let w = world("", &shows("'/repeat.js'", "{}"), |url| match url {
        "a.test/repeat.js" => js("postMessage(0);
            setTimeout(() => { let i = 0; setInterval(() => postMessage(++i), 10) }, 150)"),
        _ => None,
    });
    let mut options = LoadOptions::default();
    options.scripts.budget = Duration::from_secs(2);
    let page = w.load_with(&options);
    let ticks = title(&page).parse::<u32>().unwrap();
    // Only 150 ms of the quiet period remain when the interval starts.
    assert!((1..30).contains(&ticks), "{ticks} ticks");
    let r = page.scripts.unwrap();
    assert!(!r.timed_out && r.workers_stopped == 0, "{r:?}");
}

#[test]
fn worker_grace_ends_during_two_ms_updates() {
    let w = world("", &shows("'/repeat.js'", "{}"), |url| match url {
        "a.test/repeat.js" => js("postMessage(0);
            setTimeout(() => { let i = 0; setInterval(() => postMessage(++i), 2) }, 150)"),
        _ => None,
    });
    let mut options = LoadOptions::default();
    options.scripts.budget = Duration::from_secs(2);
    let page = w.load_with(&options);
    let ticks = title(&page).parse::<u32>().unwrap();
    eprintln!("{ticks} ticks");
    // Only 150 ms of the quiet period remain when the interval starts.
    assert!((1..150).contains(&ticks), "{ticks} ticks");
    let r = page.scripts.unwrap();
    assert!(!r.timed_out && r.workers_stopped == 0, "{r:?}");
}

#[test]
fn worker_grace_preserves_a_page_timer_started_by_a_tick() {
    let w = world("", "<script>
        const w = new Worker('/repeat.js');
        w.onmessage = e => {
            if (e.data === 1) setTimeout(() => document.title = 'done', 450);
            if (document.title !== 'done') document.title = e.data;
        };
    </script>", |url| match url {
        "a.test/repeat.js" => js("postMessage(0);
            setTimeout(() => { let i = 0; setInterval(() => postMessage(++i), 10) }, 150)"),
        _ => None,
    });
    let mut options = LoadOptions::default();
    options.scripts.budget = Duration::from_secs(2);
    let page = w.load_with(&options);
    assert_eq!(title(&page), "done");
    assert!(!page.scripts.unwrap().timed_out);
}

#[test]
fn worker_grace_is_timer_time() {
    let w = world("", &shows("'/silent.js'", "{}"), |url| match url {
        "a.test/silent.js" => js("setTimeout(() => {}, 220); postMessage('ready')"),
        _ => None,
    });
    let page = w.load();
    assert_eq!(title(&page), "ready");
    let r = page.scripts.unwrap();
    eprintln!("timer {:?}, fetch {:?}", r.timer_wait, r.fetch_wait);
    assert!(r.timer_wait >= Duration::from_millis(100), "{r:?}");
    assert!(r.fetch_wait < r.timer_wait, "{r:?}");
}

#[test]
fn capture_finishes_with_a_short_budget_and_an_idle_worker_interval() {
    let w = world("", &shows("'/repeat.js'", "{}"), |url| match url {
        "a.test/repeat.js" => js("setInterval(() => {}, 16); postMessage('started')"),
        _ => None,
    });
    let mut options = LoadOptions::default();
    options.scripts.budget = Duration::from_millis(200);
    let page = w.load_with(&options);
    assert_eq!(title(&page), "started");
    let r = page.scripts.unwrap();
    assert!(!r.timed_out && r.workers_stopped == 0, "{r:?}");
}

#[test]
fn a_page_waits_for_the_answer() {
    // 150 ms of work, with a request, an import and a nested timer.
    let w = world("", &(shows("'/w.js?x'", "{}") + "<script>w.postMessage(20)</script>"), |url| match url {
        "a.test/w.js?x" => js("importScripts('http://b.test/lib.js'); onmessage = async e => {
            const text = await (await fetch('/data')).text(), end = Date.now() + 150;
            while (Date.now() < end);
            postMessage(twice(e.data) + text) }"),
        "b.test/lib.js" => js("const twice = x => x * 2"),
        "a.test/data" => Some((200, String::new(), " data".into())),
        _ => None,
    });
    let page = w.load();
    assert_eq!(title(&page), "40 data");
    let r = page.scripts.unwrap();
    assert!(!r.timed_out && (r.workers, r.workers_stopped) == (1, 0), "{r:?}");
    assert!(r.settle_time > Duration::from_millis(100) || r.fetch_wait > Duration::from_millis(100), "{r:?}");
    let sent = ["a.test/data < http://a.test/w.js?x", "a.test/w.js?x < http://a.test/", "b.test/lib.js < http://a.test/"];
    assert_eq!(w.requests(), sent, "with the referrer policy of the web");

    w.open(SessionOptions::default(), true, |p| {
        let rung = Arc::new(AtomicUsize::new(0));
        let theirs = rung.clone();
        p.s.set_waker(Arc::new(move || {
            theirs.fetch_add(1, Ordering::Relaxed);
        }));
        p.titled("40 data");
        // Nothing more to do: the page can sleep, and a message wakes it.
        p.until("rest", |p| p.s.wake_at(Instant::now()).is_none_or(|t| t > Instant::now() + Duration::from_millis(500)));
        let before = rung.load(Ordering::Relaxed);
        p.s.command(Command::Eval("w.postMessage(1)".into()), Instant::now());
        let end = Instant::now() + Duration::from_secs(5);
        while rung.load(Ordering::Relaxed) == before && Instant::now() < end {
            p.s.run(Instant::now());
            std::thread::sleep(Duration::from_millis(1));
        }
        assert!(rung.load(Ordering::Relaxed) > before);
        p.titled("2 data");
    });
}

#[test]
fn modules_and_blobs() {
    let w = world("", &shows("'/m.js'", "{type: 'module'}"), |url| match url {
        "a.test/m.js" => js("import {x} from './x.js'; import {y} from 'http://b.test/y.js'; postMessage(x + y)"),
        "a.test/x.js" => js("export const x = 'x'"),
        "b.test/y.js" => Some((200, format!("{JS}\naccess-control-allow-origin: *"), "export const y = 'y'".into())),
        _ => None,
    });
    assert_eq!(title(&w.load()), "xy");
    // Another origin has to agree to what a module imports.
    let w = world("", &shows("'/m.js'", "{type: 'module'}"), |url| match url {
        "a.test/m.js" => js("import {y} from 'http://b.test/y.js'; postMessage(y)"),
        "b.test/y.js" => js("export const y = 'y'"),
        _ => None,
    });
    assert_eq!(title(&w.load()), "error");
    for url in ["URL.createObjectURL(new Blob(['postMessage(1 + 1)']))", "'data:text/javascript,postMessage(1 + 1)'"] {
        assert_eq!(title(&world("", &shows(url, "{}"), |_| None).load()), "2", "{url}");
    }
}

#[test]
fn where_scripts_may_come_from() {
    const BLOB: &str = "URL.createObjectURL(new Blob(['postMessage(\"ran\")']))";
    const DATA: &str = "'data:text/javascript,postMessage(\"ran\")'";
    // Header of the page, worker, what the title is, whether it is asked for.
    let cases = [
        ("", "'/w.js'", "ran", true),
        ("", "'/there'", "ran", true),
        ("", "'/away'", "error", true),
        ("", "'/in'", "error", true),
        ("", "'/text'", "error", true),
        ("", "'/sniff'", "error", true),
        ("", "'/missing'", "error", true),
        ("worker-src 'none'", "'/w.js'", "error", false),
        ("worker-src 'self'; script-src 'none' 'unsafe-inline'", "'/w.js'", "ran", true),
        ("child-src 'none'; script-src * 'unsafe-inline'", "'/w.js'", "error", false),
        ("script-src http://b.test 'unsafe-inline'", "'/w.js'", "error", false),
        ("script-src 'nonce-a' 'strict-dynamic'", "'/w.js'", "ran", true),
        ("default-src 'unsafe-inline'", "'/w.js'", "error", false),
        ("worker-src http://a.test/w.js", "'/w.js'", "ran", true),
        ("worker-src http://a.test/w.js", "'/text'", "error", false),
        ("worker-src 'self'", BLOB, "error", false),
        ("worker-src *", BLOB, "error", false),
        ("worker-src blob:", BLOB, "ran", false),
        ("worker-src 'self'", DATA, "error", false),
        ("worker-src data:", DATA, "ran", false),
        // Its origin is like no other, so this is a script of somebody else.
        ("sandbox allow-scripts", "'/w.js'", "SecurityError", false),
    ];
    for (policy, worker, wanted, asked) in cases {
        let headers = if policy.is_empty() { String::new() } else { format!("content-security-policy: {policy}") };
        let page = shows(worker, "{}").replace("<script>", "<script nonce=a>onerror = (m, u, l, c, e) => document.title = e.name;");
        let w = world(&headers, &page, |url| match url {
            "a.test/w.js" => js("postMessage('ran')"),
            "a.test/there" => Some((302, "location: /w.js".into(), String::new())),
            "a.test/away" => Some((302, "location: http://b.test/w.js".into(), String::new())),
            "b.test/w.js" => Some((200, format!("{JS}\naccess-control-allow-origin: *"), "postMessage('ran')".into())),
            "a.test/in" => Some((302, "location: http://inside.test/w.js".into(), String::new())),
            "a.test/text" => Some((200, "content-type: text/plain".into(), "postMessage('ran')".into())),
            "a.test/sniff" => Some((200, "x-content-type-options: nosniff".into(), "postMessage('ran')".into())),
            _ => None,
        });
        assert_eq!(title(&w.load()), wanted, "{policy}: {worker}");
        assert_eq!(!w.requests().is_empty(), asked, "{policy}: {worker}");
        w.open(SessionOptions::default(), true, |p| p.titled(wanted));
        assert!(w.inside.lock().unwrap().is_empty());
    }
}

/// A worker cannot be without scripts or an origin, so it does not start if a
/// sandbox that came with its script takes either away. What came with a script
/// that it imports says nothing about it.
#[test]
fn a_worker_in_a_sandbox_does_not_start() {
    let cases = [
        ("content-security-policy: sandbox", "error"),
        ("content-security-policy: sandbox allow-scripts", "error"),
        ("content-security-policy: sandbox allow-same-origin", "error"),
        ("content-security-policy: sandbox allow-scripts allow-same-origin", "ran"),
        ("content-security-policy: sandbox allow-scripts allow-same-origin\ncontent-security-policy: sandbox allow-scripts", "error"),
        ("content-security-policy-report-only: sandbox", "ran"),
    ];
    let kinds = [("{}", "importScripts('/lib.js'); postMessage(lib)"), ("{ type: 'module' }", "import { lib } from '/module.js'; postMessage(lib)")];
    for (policy, wanted) in cases {
        for (options, code) in kinds {
            let w = world("", &shows("'/w.js'", options), move |url| match url {
                "a.test/w.js" => Some((200, format!("{JS}\n{policy}"), code.into())),
                "a.test/lib.js" => Some((200, format!("{JS}\ncontent-security-policy: sandbox"), "var lib = 'ran'".into())),
                "a.test/module.js" => Some((200, format!("{JS}\ncontent-security-policy: sandbox"), "export const lib = 'ran'".into())),
                _ => None,
            });
            assert_eq!(title(&w.load()), wanted, "{policy} {options}");
            // Nothing of it has run.
            assert_eq!(w.requests().len(), if wanted == "ran" { 2 } else { 1 }, "{policy} {options}");
            w.open(SessionOptions::default(), true, |p| p.titled(wanted));
        }
    }
}

/// JSON that a module of a worker imports is data: the worker needs what it
/// would for `fetch`. One from a `data:` URL has not got the origin of the page.
#[test]
fn json_for_a_worker() {
    let code = |file: &str| format!("import d from 'http://a.test/{file}' with {{ type: 'json' }}; postMessage(d.k)");
    let data = |file: &str| format!("'data:text/javascript,' + encodeURIComponent({:?})", code(file));
    for (worker, policy, wanted) in [
        ("'/w.js'".to_owned(), "", "ran"),
        ("'/w.js'".to_owned(), "content-security-policy: connect-src 'none'", "error"),
        ("'/w.js'".to_owned(), "content-security-policy: script-src 'none'", "ran"),
        (data("own.json"), "", "error"),
        (data("open.json"), "", "ran"),
    ] {
        let own = code("own.json");
        let w = world("", &shows(&worker, "{ type: 'module' }"), move |url| match url {
            "a.test/w.js" => Some((200, format!("{JS}\n{policy}"), own.clone())),
            "a.test/own.json" => Some((200, "content-type: application/json".into(), "{ \"k\": \"ran\" }".into())),
            "a.test/open.json" => Some((200, "content-type: application/json\naccess-control-allow-origin: *".into(), "{ \"k\": \"ran\" }".into())),
            _ => None,
        });
        assert_eq!(title(&w.load()), wanted, "{worker} {policy}");
    }
}

/// The same for JSON in a blob, which nobody requests. A worker without an origin
/// has only what it has made itself.
#[test]
fn json_in_a_blob_for_a_worker() {
    const MAKE: &str = "URL.createObjectURL(new Blob(['{\"k\":\"read\"}'], { type: 'application/json' }))";
    const NONE: &str = "content-security-policy: connect-src 'none'";
    let code = format!("onmessage = (e) => import(e.data || {MAKE}, {{ with: {{ type: 'json' }} }}).then((m) => postMessage(m.default.k), () => postMessage('error'))");
    let data = format!("'data:text/javascript,' + encodeURIComponent({code:?})");
    let blob = format!("URL.createObjectURL(new Blob([{code:?}], {{ type: 'text/javascript' }}))");
    // Policy of the page, worker, its policy, whose blob, what comes of it.
    for (page, worker, policy, sent, wanted) in [
        ("", &*data, "", MAKE, "error"),
        ("", &*data, "", "''", "read"),
        ("", "'/w.js'", "", MAKE, "read"),
        ("", "'/w.js'", NONE, MAKE, "error"),
        ("", &*blob, "", MAKE, "read"),
        (NONE, &*blob, "", MAKE, "error"),
        (NONE, "'/w.js'", "content-security-policy: img-src 'none'", MAKE, "read"),
    ] {
        let html = format!("{}<script>w.postMessage({sent})</script>", shows(worker, "{ type: 'module' }"));
        let code = code.clone();
        let w = world(page, &html, move |url| (url == "a.test/w.js").then(|| (200, format!("{JS}\n{policy}"), code.clone())));
        assert_eq!(title(&w.load()), wanted, "{page} {worker} {policy} {sent}");
    }
}

#[test]
fn what_a_worker_may_do() {
    // Its own policy decides about `eval`, and with that of the page about
    // imports.
    let run = |page: &'static str, worker: &'static str, code: &'static str| {
        let w = world(page, &shows("'/w.js'", "{}"), move |url| match url {
            "a.test/w.js" => Some((200, format!("{JS}\n{worker}"), code.into())),
            "b.test/lib.js" => js("var lib = 'lib'"),
            "b.test/lib.txt" => Some((200, "content-type: text/plain".into(), "var lib = 'lib'".into())),
            "inside.test/lib.js" => js("var lib = 'lib'"),
            "a.test/data" => Some((200, String::new(), "data".into())),
            _ => None,
        });
        let title = title(&w.load());
        assert!(w.inside.lock().unwrap().is_empty());
        title
    };
    const EVAL: &str = "let r; try { r = eval('1+1') } catch (e) { r = e.name } postMessage(r)";
    const IMPORT: &str = "let r; try { importScripts('http://b.test/lib.js'); r = lib } catch (e) { r = e.name } postMessage(r)";
    const SELF: &str = "content-security-policy: script-src 'self' 'unsafe-inline'";
    assert_eq!(run("", "", EVAL), "2");
    assert_eq!(run("", SELF, EVAL), "EvalError");
    assert_eq!(run(SELF, "", EVAL), "2", "the page's policy does not reach it");
    assert_eq!(run("", "", IMPORT), "lib");
    assert_eq!(run("", SELF, IMPORT), "NetworkError");
    assert_eq!(run(SELF, "", IMPORT), "NetworkError");
    let text = "let r; try { importScripts('http://b.test/lib.txt'); r = lib } catch (e) { r = e.name } postMessage(r)";
    assert_eq!(run("", "", text), "NetworkError");
    let inside = "let r; try { importScripts('http://inside.test/lib.js'); r = lib } catch (e) { r = e.name } postMessage(r)";
    assert_eq!(run("", "", inside), "NetworkError", "not into the private network");
    let fetches = "fetch('/data').then(r => r.text()).then(postMessage, e => postMessage(e.name))";
    assert_eq!(run("", "", fetches), "data");
    assert_eq!(run("content-security-policy: connect-src 'none'", "", fetches), "TypeError");
}

/// Pages with workers that want to do harm, and whether the page comes to rest.
fn hostile() -> Vec<(&'static str, String)> {
    let blob = |code: &str| format!("new Worker(URL.createObjectURL(new Blob([`{code}`])))");
    let mark = "setTimeout(() => document.title = 'alive', 50);";
    vec![
        ("loop", format!("<script>const w = {}; w.onerror = e => {{ e.preventDefault(); document.title = 'ended' }}; {mark}</script>", blob("for (;;);"))),
        ("flood", format!("<script>const w = {}; let n = 0; w.onmessage = () => n++; {mark}</script>", blob("for (;;) postMessage('x'.repeat(1000))"))),
        ("log", format!("<script>const w = {}; {mark}</script>", blob("for (;;) console.log('x'.repeat(1000))"))),
        ("heap", format!("<script>const w = {}; w.onerror = e => e.preventDefault(); {mark}</script>", blob("const a = []; for (;;) a.push(new Array(1000).fill(a.length))"))),
        ("buffers", format!("<script>const w = {}; w.onerror = e => e.preventDefault(); {mark}</script>", blob("const a = []; for (;;) a.push(new Uint8Array(1 << 24).fill(1))"))),
        ("bomb", format!("<script>for (let i = 0; i < 2000; i++) {{ const w = {}; w.onerror = e => e.preventDefault() }} {mark}</script>", blob("for (;;);"))),
        ("replaced", format!("<script>let n = 0; const next = () => {{ if (n++ < 300) {{ const w = {}; w.onmessage = () => {{ w.terminate(); next() }} }} }}; next(); {mark}</script>", blob("postMessage(1); for (;;);"))),
        ("echo", format!("<script>const w = {}; w.onmessage = e => w.postMessage(e.data); w.postMessage(1); {mark}</script>", blob("onmessage = e => postMessage(e.data)"))),
    ]
}

#[test]
fn hostile_workers_end_with_the_budget() {
    for (name, page) in hostile() {
        let mut options = LoadOptions::default();
        options.scripts.budget = Duration::from_millis(1500);
        options.scripts.max_heap = 128 << 20;
        let started = Instant::now();
        let page = world("", &page, |_| None).load_with(&options);
        let (took, r) = (started.elapsed(), page.scripts.as_ref().unwrap());
        assert!(took < Duration::from_secs(8), "{name}: {took:?}");
        let wanted = if name == "loop" { "ended" } else { "alive" };
        assert_eq!(title(&page), wanted, "{name}: {r:?}");
        assert!(name != "loop" || r.workers_stopped == 1, "{r:?}");
        let footprint = lean_sys::memory().footprint_bytes.unwrap_or(0);
        assert!(footprint < 1500 << 20, "{name}: {footprint}");
    }
}

#[test]
fn hostile_workers_leave_a_live_page_alone() {
    for (name, page) in hostile() {
        let mut options = SessionOptions::default();
        options.load.scripts.max_heap = 128 << 20;
        let started = world("", &page, |_| None).open(options, true, |p| {
            p.titled("alive");
            p.spend(Duration::from_millis(400));
            // It still answers.
            let t = Instant::now();
            p.s.command(Command::Eval("document.title = 'asked'".into()), t);
            p.titled("asked");
            assert!(t.elapsed() < Duration::from_millis(500), "{name}: {:?}", t.elapsed());
            Instant::now()
        });
        assert!(started.elapsed() < Duration::from_secs(3), "{name}: closing took {:?}", started.elapsed());
    }
}

#[test]
fn together_they_have_a_limit() {
    // Each holds about 40 MB of the 128 that the page may use.
    let hold = "const a = []; for (let i = 0; i < 40; i++) a.push(new Array(131072).fill(i)); postMessage(1); onmessage = () => postMessage(a.length)";
    let page = format!(
        "<script>let up = 0, down = 0; for (let i = 0; i < 6; i++) {{
           const w = new Worker(URL.createObjectURL(new Blob(['{hold}'])));
           w.onmessage = () => {{ up++; document.title = up + ' ' + down }};
           w.onerror = e => {{ e.preventDefault(); down++; document.title = up + ' ' + down }} }}</script>"
    );
    let mut options = SessionOptions::default();
    options.load.scripts.max_heap = 128 << 20;
    world("", &page, |_| None).open(options, true, |p| {
        p.until("some are ended", |p| p.s.title().split_once(' ').is_some_and(|t| t.1 != "0"));
        p.spend(Duration::from_millis(500));
        assert!(p.s.memory().script < 160 << 20, "{}", p.s.memory().script);
        assert!(p.console.iter().any(|c| c.contains("too much memory")), "{:?}", p.console);
    });
}

#[test]
fn a_hidden_page_can_be_frozen() {
    let page = shows("URL.createObjectURL(new Blob(['onmessage = e => { for (;e.data;); }; let n = 0; setInterval(() => postMessage(++n), 10)']))", "{}");
    world("", &page, |_| None).open(SessionOptions::default(), true, |p| {
        p.until("it counts", |p| p.s.title().parse().is_ok_and(|n: u32| n > 3));
        p.s.command(Command::Visible(false), Instant::now());
        p.spend(Duration::from_millis(200));
        let before: u32 = p.s.title().parse().unwrap();
        p.spend(Duration::from_millis(500));
        let now: u32 = p.s.title().parse().unwrap();
        assert!(now - before <= 2, "timers of workers are slowed down: {before} {now}");
        p.until("nothing to do", |p| p.s.can_freeze());
        p.s.command(Command::Eval("w.postMessage(1)".into()), Instant::now());
        p.spend(Duration::from_millis(50));
        assert!(!p.s.can_freeze() && p.s.pending(Duration::ZERO).workers == 1);
        p.s.command(Command::Freeze, Instant::now());
        assert!(p.s.is_frozen() && p.s.wake_at(Instant::now()).is_none());
        p.s.command(Command::Visible(true), Instant::now());
        p.titled("error");
        assert!(p.console.iter().any(|c| c.contains("the page was frozen")), "{:?}", p.console);
    });
}

#[test]
fn memory_pressure_ends_the_work_of_hidden_pages() {
    let page = shows("URL.createObjectURL(new Blob(['for (;;);']))", "{}");
    world("", &page, |_| None).open(SessionOptions::default(), true, |p| {
        p.spend(Duration::from_millis(1200));
        p.s.low_memory(MemoryPressure::Critical);
        p.spend(Duration::from_millis(100));
        assert_eq!(p.s.title(), "-", "not while it is shown");
        p.s.set_activity(Activity::Background { min_interval: 1000.0 });
        lean_shell::relieve(MemoryPressure::Critical, None, Some(&mut p.s));
        p.titled("error");
    });
}

#[test]
fn channels_reach_the_pages_of_a_profile() {
    let page = "<script>const c = new BroadcastChannel('x'); c.onmessage = e => document.title = e.data</script>";
    let send = |p: &mut Page, text: &str| p.s.command(Command::Eval(format!("c.postMessage('{text}')")), Instant::now());
    let options = SessionOptions::default();
    let (w, boxed) = (world("", page, |_| None), world("content-security-policy: sandbox allow-scripts", page, |_| None));
    let deaf = Arc::new(|| ()) as lean_js::Waker;
    w.open(options.clone(), true, |a| {
        w.open(options.clone(), true, |b| {
            b.s.set_waker(deaf.clone());
            send(a, "hello");
            b.titled("hello");
            // One of another profile, and one without the right to its origin.
            for (w, options) in [(&w, SessionOptions::default()), (&boxed, options.clone())] {
                w.open(options, true, |c| {
                    send(c, "stranger");
                    send(b, "secret");
                    c.spend(Duration::from_millis(100));
                    assert_eq!(c.s.title(), "-");
                });
            }
            a.titled("secret");
            b.spend(Duration::from_millis(20));
            assert_eq!(b.s.title(), "hello");
        });
    });
}

#[test]
fn synchronous_xhr_obeys_cors_and_connect_src() {
    let html = r#"<script>
        const get = url => {
            const x = new XMLHttpRequest(), log = [];
            x.onreadystatechange = () => log.push(x.readyState);
            x.onload = () => log.push('load');
            x.onloadend = () => log.push('end');
            x.open('GET', url, false);
            try { x.send() } catch (e) { return e.name }
            return log.join() + '/' + x.status + '/' + x.responseText + '/' + x.getResponseHeader('x-hidden');
        };
        document.title = [get('/ok'), get('http://b.test/ok'), get('http://b.test/no')].join('|');
    </script>"#;
    let replies = |url: &str| match url {
        "a.test/ok" => Some((200, "x-hidden: here".into(), "local".into())),
        "b.test/ok" => Some((200, "access-control-allow-origin: *\nx-hidden: there".into(), "other".into())),
        _ => Some((200, String::new(), "secret".into())),
    };
    assert_eq!(title(&world("", html, replies).load()), "1,4,load,end/200/local/here|1,4,load,end/200/other/null|NetworkError");
    let denied = world("content-security-policy: connect-src 'none'", html, replies);
    assert_eq!(title(&denied.load()), "NetworkError|NetworkError|NetworkError");
    assert!(!denied.requests().iter().any(|r| r.contains("/ok")));
}

#[test]
fn synchronous_xhr_in_a_worker() {
    let w = world("", &shows("'/w.js'", "{}"), |url| match url {
        "a.test/w.js" => js(r#"
            const x = new XMLHttpRequest();
            x.open('GET', '/data', false);
            x.responseType = 'json';
            x.send();
            const value = x.response.answer;
            x.open('GET', '/slow', false);
            x.timeout = 10;
            try { x.send() } catch (e) { postMessage(value + '/' + e.name) }
        "#),
        "a.test/data" => Some((200, String::new(), r#"{"answer":42}"#.into())),
        "a.test/slow" => {
            std::thread::sleep(Duration::from_millis(150));
            js("")
        }
        _ => None,
    });
    assert_eq!(title(&w.load()), "42/TimeoutError");
}
