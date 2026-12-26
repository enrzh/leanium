//! What pages find with functions of the web platform, with and without page processes. The
//! clipboard is that of the test, not of the user.
#![cfg(target_os = "macos")]

use std::io::{BufRead, BufReader, Write};
use std::net::TcpListener;
use std::sync::mpsc::{channel, Receiver};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use lean_window::{Browser, Options};

const SIZE: (u32, u32) = (600, 400);

/// Path, headers and body.
type File = (&'static str, &'static str, Vec<u8>);

/// The heads of the requests.
type Heads = Arc<Mutex<Vec<String>>>;

const HTML: &str = "content-type: text/html\r\n";

/// A server with these files.
fn serve(files: Vec<File>) -> (String, Heads) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let at = format!("http://127.0.0.1:{}", listener.local_addr().unwrap().port());
    let heads = Heads::default();
    let seen = heads.clone();
    std::thread::spawn(move || {
        for mut stream in listener.incoming().flatten() {
            let lines = BufReader::new(stream.try_clone().unwrap()).lines().map_while(Result::ok);
            let head: Vec<String> = lines.take_while(|l| !l.is_empty()).collect();
            let path = head.first().and_then(|l| l.split(' ').nth(1)).unwrap_or_default().to_owned();
            seen.lock().unwrap().push(head.join("\n"));
            let file = files.iter().find(|f| path.split('?').next() == Some(f.0));
            let (status, headers, body) = file.map_or(("404 X", "", &[][..]), |f| ("200 OK", f.1, &f.2));
            let _ = write!(stream, "HTTP/1.1 {status}\r\nconnection: close\r\ncache-control: no-store\r\n{headers}content-length: {}\r\n\r\n", body.len());
            let _ = stream.write_all(body);
        }
    });
    (at, heads)
}

struct Bench {
    b: Browser,
    pixels: Vec<u32>,
    wake: Receiver<()>,
}

impl Bench {
    fn new(page_processes: bool, options: Options) -> Bench {
        let (tx, wake) = channel();
        let waker = Arc::new(move || {
            let _ = tx.send(());
        });
        let page_program = page_processes.then(|| env!("CARGO_BIN_EXE_leanium-page").into());
        let options = Options { page_processes, page_processes_given: true, page_program, system_pressure: false, ..options };
        Bench { b: Browser::new(options, SIZE, 1.0, waker), pixels: vec![0; (SIZE.0 * SIZE.1) as usize], wake }
    }

    fn step(&mut self) {
        let _ = self.wake.recv_timeout(Duration::from_millis(5));
        self.b.update(Instant::now());
        if self.b.needs_frame() {
            self.b.draw(&mut self.pixels, Instant::now());
        }
    }

    fn titled(&mut self, title: &str) {
        let start = Instant::now();
        while self.b.title() != title {
            assert!(start.elapsed() < Duration::from_secs(20), "waiting for {title:?}, there is {:?}", self.b.title());
            self.step();
        }
    }

    fn open(&mut self, url: &str) {
        self.b.navigate(url, Instant::now());
        self.step();
    }
}

#[test]
fn there_is_no_touch_screen() {
    let page = "<!doctype html><script>document.title = ['(pointer: fine)', '(any-pointer: coarse)', '(hover: hover)', '(any-hover: none)'].map((q) => matchMedia(q).matches)
        .concat('ontouchstart' in window, navigator.maxTouchPoints).join()</script>";
    let (at, _) = serve(vec![("/", HTML, page.into())]);
    for page_processes in [false, true] {
        let mut t = Bench::new(page_processes, Options::default());
        t.open(&at);
        t.titled("true,false,true,false,false,0");
    }
}
