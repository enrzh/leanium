//! Answers that script reads while they arrive, in pages with processes of their own
//! (`--page-processes`). The page is at `127.0.0.1`, a frame of another site at
//! `localhost`.
#![cfg(target_os = "macos")]

use std::io::{BufRead, BufReader, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::mpsc::{channel, Receiver};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use lean_window::{Browser, Options};

/// What the server does and sees.
#[derive(Default)]
struct Served {
    /// Those that wait for more, by path.
    open: Mutex<Vec<(String, TcpStream)>>,
    /// Bytes that `/much` got rid of, and whether its reader has gone.
    much: AtomicUsize,
    gone: AtomicBool,
}

const PAGE: &str = "<title>-</title><script>
    const say = (text) => top.postMessage(text, '*');
    onmessage = (e) => document.title += e.data;
    async function read(path, count) {
        const answer = await fetch(path);
        const from = answer.body.getReader();
        say(`<${answer.status}>`);
        for (;;) {
            const { done, value } = await from.read();
            if (done) return say('.');
            say(count ? 'x' : new TextDecoder().decode(value));
        }
    }
    function listen() {
        const from = new EventSource('/events');
        from.onmessage = (e) => say(e.data);
        return from;
    }
</script>";

fn answer(mut stream: TcpStream, port: u16, served: &Served) {
    let mut lines = BufReader::new(stream.try_clone().unwrap()).lines().map_while(Result::ok);
    let path = lines.next().unwrap_or_default().split(' ').nth(1).unwrap_or_default().to_owned();
    lines.take_while(|l| !l.is_empty()).for_each(drop);
    let head = |kind: &str| format!("HTTP/1.1 200 OK\r\nconnection: close\r\ncache-control: no-store\r\ncontent-type: {kind}\r\n\r\n");
    match path.as_str() {
        "/events" | "/bits" => {
            let (kind, first) = if path == "/events" { ("text/event-stream", "data: one\n\n") } else { ("text/plain", "one") };
            stream.write_all((head(kind) + first).as_bytes()).unwrap();
            served.open.lock().unwrap().push((path, stream));
        }
        "/much" => {
            stream.write_all(head("text/plain").as_bytes()).unwrap();
            let bytes = vec![b'm'; 64 << 10];
            while stream.write_all(&bytes).is_ok() {
                served.much.fetch_add(bytes.len(), Ordering::Relaxed);
            }
            served.gone.store(true, Ordering::Release);
        }
        "/framed" => {
            let _ = write!(stream, "{}<!doctype html>{PAGE}<iframe src='http://localhost:{port}/in'></iframe>", head("text/html"));
        }
        "/in" => {
            let _ = write!(stream, "{}<!doctype html>{PAGE}<script>listen(); read('/bits')</script>", head("text/html"));
        }
        _ => {
            let _ = write!(stream, "{}<!doctype html>{PAGE}", head("text/html"));
        }
    }
}

struct Bench {
    b: Browser,
    wake: Receiver<()>,
    served: Arc<Served>,
}

impl Bench {
    fn open(path: &str) -> Bench {
        let served = Arc::new(Served::default());
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let theirs = served.clone();
        std::thread::spawn(move || {
            for stream in listener.incoming().flatten() {
                let served = theirs.clone();
                std::thread::spawn(move || answer(stream, port, &served));
            }
        });
        let (tx, wake) = channel();
        let waker = Arc::new(move || {
            let _ = tx.send(());
        });
        let options = Options { page_processes: true, page_program: Some(env!("CARGO_BIN_EXE_leanium-page").into()), ..Options::default() };
        let mut t = Bench { b: Browser::new(options, (400, 300), 1.0, waker), wake, served };
        t.b.navigate(&format!("http://127.0.0.1:{port}{path}"), Instant::now());
        t.step();
        t.until("the page", |t| t.b.complete() && t.b.title().starts_with('-'));
        t
    }

    fn step(&mut self) {
        let _ = self.wake.recv_timeout(Duration::from_millis(5));
        self.b.update(Instant::now());
        if self.b.needs_frame() {
            self.b.draw(&mut vec![0; 400 * 300], Instant::now());
        }
    }

    fn until(&mut self, what: &str, mut done: impl FnMut(&mut Bench) -> bool) {
        let start = Instant::now();
        while !done(self) {
            assert!(start.elapsed() < Duration::from_secs(20), "waiting for: {what}; {:?}", self.b.title());
            self.step();
        }
    }

    /// Waits until the page has heard this at last.
    fn heard(&mut self, text: &str) {
        self.until(text, |t| t.b.title().ends_with(text));
    }

    fn eval(&mut self, js: &str) {
        self.b.eval(js);
        self.until(js, |t| t.b.take_evaluated().is_some());
    }

    /// Sends more to all that wait for something at a path.
    fn goes_on(&self, path: &str, text: &str) {
        for (_, stream) in self.served.open.lock().unwrap().iter_mut().filter(|o| o.0 == path) {
            stream.write_all(text.as_bytes()).unwrap();
        }
    }

    fn ends(&self) {
        self.served.open.lock().unwrap().clear();
    }
}

#[test]
fn events_come_one_by_one() {
    let mut t = Bench::open("/");
    t.eval("self.source = listen(); 0");
    t.heard("one");
    t.goes_on("/events", "data: two\n\n");
    t.heard("onetwo");
    // One that is open holds nothing up.
    t.eval("read('/bits'); 0");
    t.heard("<200>one");
    t.goes_on("/events", "data: three\n\n");
    t.heard("three");
}

#[test]
fn a_body_is_read_while_it_arrives() {
    let mut t = Bench::open("/");
    t.eval("read('/bits'); 0");
    t.heard("<200>one");
    t.goes_on("/bits", "two");
    t.heard("onetwo");
    t.ends();
    t.heard("two.");
}

/// Two streams at once, in the process of a frame of another site.
#[test]
fn a_far_frame_has_streams() {
    let mut t = Bench::open("/framed");
    t.until("both", |t| t.b.title().matches("one").count() == 2);
    t.goes_on("/events", "data: two\n\n");
    t.heard("two");
}

#[test]
fn a_server_waits_for_script_and_hears_that_it_stops() {
    let mut t = Bench::open("/");
    t.eval("self.stop = new AbortController(); fetch('/much', { signal: stop.signal }).then((a) => { self.from = a.body.getReader(); say('begun') }); 0");
    t.heard("begun");
    // Nothing is read. What is on its way stays below 16 MB, those of the system counted.
    let mut last = usize::MAX;
    t.until("a standstill", |t| {
        let end = Instant::now() + Duration::from_millis(500);
        while Instant::now() < end {
            t.step();
        }
        let now = t.served.much.load(Ordering::Relaxed);
        std::mem::replace(&mut last, now) == now
    });
    assert!(last < 16 << 20, "{last}");
    // Reading lets more through.
    t.eval("(async () => { for (let n = 0; n < 8e6;) n += (await from.read()).value.length; say('read') })(); 0");
    t.heard("read");
    t.eval("stop.abort(); 0");
    t.until("the end", |t| t.served.gone.load(Ordering::Acquire));
}

/// More than sixteen megabytes, which was the most that came as a whole.
#[test]
fn a_long_answer_has_no_end_before_its_time() {
    let mut t = Bench::open("/");
    t.eval("(async () => { const from = (await fetch('/much')).body.getReader(); let n = 0; while (n < 2e7) n += (await from.read()).value.length; from.cancel(); say('all') })(); 0");
    t.heard("all");
    t.until("the end", |t| t.served.gone.load(Ordering::Acquire));
}
