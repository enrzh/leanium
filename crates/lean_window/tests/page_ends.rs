//! How pages end that have processes of their own (`--page-processes`): their scripts hear
//! of it, and what they have written or send at last gets to the browser. The page is at
//! `127.0.0.1`, frames of another site at `localhost`.
#![cfg(target_os = "macos")]

use std::io::{BufRead, BufReader, Write};
use std::net::TcpListener;
use std::sync::mpsc::{channel, Receiver};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use lean_window::{Browser, Options};

/// Paths that were asked for.
type Asked = Arc<Mutex<Vec<String>>>;

/// `FAR` is the server by its other name.
const PAGES: &[(&str, &str)] = &[
    ("/", "<title>first</title><script>0</script>"),
    ("/two", "<title>two</title><script>0</script>"),
    ("/writes", "<title>writes</title><script>
        const last = (what) => { localStorage.last = (localStorage.last ?? '') + what; };
        onpagehide = (e) => last('hide ' + e.persisted + ' ');
        document.onvisibilitychange = () => last(document.visibilityState + ' ');
        onunload = () => { last('unload'); document.cookie = 'bye=1'; sessionStorage.big = 'x'.repeat(1e6); }</script>"),
    ("/tells", "<title>tells</title><script>
        onpagehide = () => { navigator.sendBeacon('/beacon', 'b'); fetch('/kept', { method: 'POST', body: 'k', keepalive: true }); fetch('/lost'); alert('stay'); };
        </script>"),
    ("/busy", "<title>busy</title><script>onpagehide = () => { navigator.sendBeacon('/before'); for (;;); }</script>"),
    ("/framed", "<title>-</title><script>onmessage = (e) => document.title = e.data</script><iframe src='FAR/in'></iframe>"),
    ("/in", "<script>
        onpagehide = () => { localStorage.times = +(localStorage.times ?? 0) + 1; navigator.sendBeacon('/from-frame'); };
        top.postMessage('frame ' + localStorage.times, '*')</script>"),
];

fn serve(asked: Asked) -> String {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    std::thread::spawn(move || {
        for mut stream in listener.incoming().flatten() {
            let asked = asked.clone();
            std::thread::spawn(move || {
                let mut lines = BufReader::new(stream.try_clone().unwrap()).lines().map_while(Result::ok);
                let path = lines.next().unwrap_or_default().split(' ').nth(1).unwrap_or_default().to_owned();
                lines.take_while(|l| !l.is_empty()).for_each(drop);
                let body = PAGES.iter().find(|p| p.0 == path).map_or("", |p| p.1).replace("FAR", &format!("http://localhost:{port}"));
                asked.lock().unwrap().push(path);
                let head = "HTTP/1.1 200 OK\r\nconnection: close\r\ncontent-type: text/html; charset=utf-8";
                let _ = write!(stream, "{head}\r\ncontent-length: {}\r\n\r\n<!doctype html>{body}", body.len() + 15);
            });
        }
    });
    format!("http://127.0.0.1:{port}")
}

struct Bench {
    b: Browser,
    wake: Receiver<()>,
    at: String,
    asked: Asked,
}

impl Bench {
    fn open(path: &str) -> Bench {
        let asked = Asked::default();
        let at = serve(asked.clone());
        let (tx, wake) = channel();
        let waker = Arc::new(move || {
            let _ = tx.send(());
        });
        let options = Options { page_processes: true, page_program: Some(env!("CARGO_BIN_EXE_leanium-page").into()), ..Options::default() };
        let mut t = Bench { b: Browser::new(options, (400, 300), 1.0, waker), wake, at, asked };
        t.go(path);
        t
    }

    fn go(&mut self, path: &str) {
        self.b.navigate(&format!("{}{path}", self.at), Instant::now());
        self.settle(path);
    }

    fn settle(&mut self, what: &str) {
        self.step();
        self.until(what, |t| t.b.complete() && t.b.settled());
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

    fn eval(&mut self, js: &str) -> String {
        self.b.eval(js);
        let start = Instant::now();
        loop {
            if let Some(r) = self.b.take_evaluated() {
                return r.unwrap_or_else(|e| panic!("{js}: {e}"));
            }
            assert!(start.elapsed() < Duration::from_secs(20), "waiting for: {js}");
            self.step();
        }
    }

    /// Until script of the page that is shown sees this. The one before may still be at its
    /// last words.
    fn sees(&mut self, js: &str, value: &str) {
        self.until(js, |t| t.eval(js) == value);
    }

    fn was_asked(&self, path: &str) -> bool {
        self.asked.lock().unwrap().iter().any(|p| p == path)
    }
}

const LAST: &str = "hide false hidden unload";

#[test]
fn what_a_page_writes_at_last_is_kept() {
    // The browser leaves, the user goes back, and the page is loaded again.
    let ways: [fn(&mut Bench); 3] = [
        |t| t.go("/two"),
        |t| {
            t.b.traverse(-1, Instant::now());
            t.settle("back");
        },
        |t| {
            t.b.reload(false, Instant::now());
            t.settle("again");
        },
    ];
    for go in ways {
        let mut t = Bench::open("/two");
        t.go("/writes");
        go(&mut t);
        t.sees("String(localStorage.last)", LAST);
        t.sees("[document.cookie, sessionStorage.big?.length].join()", "bye=1,1000000");
    }
}

#[test]
fn a_tab_that_is_closed_has_last_words() {
    let mut t = Bench::open("/two");
    let url = format!("{}/writes", t.at);
    t.b.open_tab(&url, false, Instant::now());
    t.settle("the tab");
    t.b.close_tab(1, Instant::now());
    t.sees("String(localStorage.last)", LAST);
    // The session of the tab is gone with it.
    assert_eq!(t.eval("String(sessionStorage.big)"), "undefined");
}

/// No more than a moment, even in the middle of a script, and not that of the window.
#[test]
fn a_write_right_before_the_end_is_kept() {
    let mut t = Bench::open("/");
    t.b.eval("for (let i = 0; i < 300; i++) localStorage[i] = 'v'.repeat(3000); document.cookie = 'all=1'; for (;;);");
    std::thread::sleep(Duration::from_millis(300));
    let start = Instant::now();
    t.b.navigate(&format!("{}/two", t.at), Instant::now());
    assert!(start.elapsed() < Duration::from_millis(100), "{:?}", start.elapsed());
    t.until("two", |t| t.b.title() == "two" && t.b.complete());
    t.sees("[localStorage.length, document.cookie].join()", "300,all=1");
}

#[test]
fn beacons_go_out_when_a_page_ends() {
    let mut t = Bench::open("/tells");
    t.go("/two");
    t.until("both", |t| t.was_asked("/beacon") && t.was_asked("/kept"));
    // Nobody is asked anything, and what does not outlive the page is not sent.
    assert!(t.b.title() == "two" && !t.was_asked("/lost"));
    // The browser waits for them when it ends, but not for long.
    for (path, sent) in [("/tells", "/kept"), ("/busy", "/before")] {
        let mut t = Bench::open(path);
        let start = Instant::now();
        t.b.close();
        assert!(start.elapsed() < Duration::from_millis(1000), "{:?}", start.elapsed());
        assert!(t.was_asked(sent), "{path}");
    }
}

#[test]
fn far_frames_have_last_words_too() {
    let mut t = Bench::open("/framed");
    t.until("the frame", |t| t.b.title() == "frame undefined");
    // The page goes on, but nothing is left for the process of the frame.
    t.eval("document.querySelector('iframe').remove(); 0");
    t.until("its beacon", |t| t.was_asked("/from-frame"));
    t.asked.lock().unwrap().clear();
    t.until("what it wrote", |t| {
        t.go("/framed");
        t.b.title().starts_with("frame ") && t.b.title() != "frame undefined"
    });
    // And with the whole page.
    t.go("/two");
    t.until("its beacon", |t| t.was_asked("/from-frame"));
}
