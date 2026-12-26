//! Shared workers of pages that have processes of their own (`--page-processes`): the
//! browser says who shares one, and its script runs in a process like that of a page.
#![cfg(target_os = "macos")]

use std::io::{BufRead, BufReader, Write};
use std::net::TcpListener;
use std::sync::mpsc::{channel, Receiver};
use std::sync::Arc;
use std::time::{Duration, Instant};

use lean_window::{Browser, Options};

const WORKER: &str = "
    let count = 0;
    const news = new BroadcastChannel('news');
    news.onmessage = () => news.postMessage(name);
    onconnect = (e) => {
      count += 1;
      const [port] = e.ports;
      port.onmessage = async (m) => port.postMessage([name, count, m.data === 'fetch' ? await (await fetch('/words')).text() : m.data].join());
    };";

/// Path, type and body.
const PAGES: &[(&str, &str, &str)] = &[
    ("/", "text/html", "<title>first</title><script>0</script>"),
    ("/two", "text/html", "<title>two</title><script>0</script>"),
    ("/w.js", "text/javascript", WORKER),
    ("/bad.js", "text/javascript", "this is no script"),
    ("/words", "text/plain", "words"),
    (
        "/framed",
        "text/html",
        "<title>framed</title><script>onmessage = (e) => document.title = e.data;
         const f = document.createElement('iframe'); f.src = 'http://localhost:' + location.port + '/inner'; document.documentElement.append(f)</script>",
    ),
    ("/inner", "text/html", "<script>const w = new SharedWorker('/w.js', 'n'); w.port.onmessage = (e) => top.postMessage(e.data, '*'); w.port.postMessage('frame')</script>"),
];

fn serve() -> String {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let at = format!("http://127.0.0.1:{}", listener.local_addr().unwrap().port());
    std::thread::spawn(move || {
        for mut stream in listener.incoming().flatten() {
            std::thread::spawn(move || {
                let mut lines = BufReader::new(stream.try_clone().unwrap()).lines().map_while(Result::ok);
                let path = lines.next().unwrap_or_default().split(' ').nth(1).unwrap_or_default().to_owned();
                lines.take_while(|l| !l.is_empty()).for_each(drop);
                let (status, kind, body) = PAGES.iter().find(|p| p.0 == path).map_or(("404 X", "text/plain", "none"), |p| ("200 OK", p.1, p.2));
                let _ = write!(stream, "HTTP/1.1 {status}\r\nconnection: close\r\ncontent-type: {kind}\r\ncontent-length: {}\r\n\r\n{body}", body.len());
            });
        }
    });
    at
}

struct Bench {
    b: Browser,
    wake: Receiver<()>,
    at: String,
}

impl Bench {
    fn open() -> Bench {
        let at = serve();
        let (tx, wake) = channel();
        let waker = Arc::new(move || {
            let _ = tx.send(());
        });
        let options = Options { page_processes: true, page_program: Some(env!("CARGO_BIN_EXE_leanium-page").into()), ..Options::default() };
        let mut t = Bench { b: Browser::new(options, (400, 300), 1.0, waker), wake, at };
        t.b.navigate(&format!("{}/", t.at), Instant::now());
        t.step();
        t.loaded();
        t
    }

    fn loaded(&mut self) {
        self.until("the page", |t| t.b.complete() && t.b.settled());
    }

    fn tab(&mut self, path: &str) {
        let url = format!("{}{path}", self.at);
        self.b.open_tab(&url, false, Instant::now());
        self.step();
        self.loaded();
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
            assert!(start.elapsed() < Duration::from_secs(40), "waiting for: {what}; {:?}", self.b.title());
            self.step();
        }
    }

    /// Has the page run something that comes to a text in the end.
    fn run(&mut self, promise: &str, result: &str) {
        self.b.eval(&format!("document.title = '-'; Promise.resolve({promise}).then((v) => document.title = v, (e) => document.title = e.name); 0"));
        self.until("the script", |t| t.b.take_evaluated().is_some());
        self.until(result, |t| t.b.title() == result);
    }

    /// Makes a worker and says `what` to it.
    fn ask(&mut self, made: &str, what: &str, result: &str) {
        let js = format!(
            "new Promise((ok) => {{ const w = window.w = new SharedWorker({made}); w.onerror = (e) => ok(e.type);
             w.port.onmessage = (e) => ok(e.data); w.port.postMessage('{what}') }})"
        );
        self.run(&js, result);
    }
}

#[test]
fn tabs_share_one_until_the_last_is_gone() {
    let mut t = Bench::open();
    t.ask("'/w.js', 'a'", "x", "a,1,x");
    t.ask("'/w.js', 'a'", "fetch", "a,2,words");
    t.tab("/two");
    t.ask("'/w.js', 'a'", "x", "a,3,x");
    t.ask("'/w.js', 'b'", "x", "b,1,x");
    // The first page is gone, but not the last.
    let gone = "new Promise((ok) => { const c = new BroadcastChannel('news'), all = new Set();
        c.onmessage = (e) => all.add(e.data);
        const look = () => { all.clear(); c.postMessage(''); setTimeout(() => all.has('b') ? look() : ok([...all].join()), 500) }; look() })";
    t.run("new Promise((ok) => { const c = new BroadcastChannel('news'); c.onmessage = (e) => e.data === 'b' && ok('there'); c.postMessage('') })", "there");
    t.b.close_tab(1, Instant::now());
    t.b.select_tab(0, Instant::now());
    t.run(gone, "a");
    t.ask("'/w.js', 'a'", "x", "a,4,x");
    t.ask("'/w.js', 'b'", "x", "b,1,x");
}

#[test]
fn what_does_not_run_is_an_error() {
    let mut t = Bench::open();
    t.ask("'/bad.js'", "x", "error");
    t.ask("'/none.js'", "x", "error");
    t.ask("URL.createObjectURL(new Blob(['onconnect = (e) => e.ports[0].postMessage(name)'])), 'blob'", "x", "blob");
}

/// The same address in a page of its own and in a frame of another site.
#[test]
fn another_partition_has_its_own() {
    let mut t = Bench::open();
    t.at = t.at.replace("127.0.0.1", "localhost");
    t.tab("/two");
    t.ask("'/w.js', 'n'", "x", "n,1,x");
    t.at = t.at.replace("localhost", "127.0.0.1");
    t.tab("/framed");
    t.until("the frame", |t| t.b.title() == "n,1,frame");
}
