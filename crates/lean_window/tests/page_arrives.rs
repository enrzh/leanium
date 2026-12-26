//! Pages with processes of their own (`--page-processes`) whose documents take their time.
#![cfg(target_os = "macos")]

use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::mpsc::{channel, Receiver};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use lean_window::{Browser, Options};

const COLOR: u32 = 0x12_34_56;
/// How the page begins. Its script is asked for before the document has ended.
const BEGINS: &str = "<!doctype html><title>begun</title><body style='margin:0;background:#123456'><p>text</p><script src='/more.js'></script>";

/// Requests for documents that wait for more.
type Open = Arc<Mutex<Vec<TcpStream>>>;

fn answer(mut stream: TcpStream, open: &Open) {
    let mut lines = BufReader::new(stream.try_clone().unwrap()).lines().map_while(Result::ok);
    let path = lines.next().unwrap_or_default().split(' ').nth(1).unwrap_or_default().to_owned();
    lines.take_while(|l| !l.is_empty()).for_each(drop);
    let head = |more: &str| format!("HTTP/1.1 200 OK\r\nconnection: close\r\ncache-control: no-store\r\n{more}\r\n\r\n");
    let _ = match path.as_str() {
        "/more.js" => write!(stream, "{}document.title += ' script'", head("content-type: text/javascript")),
        "/led" => write!(stream, "HTTP/1.1 302 Found\r\nconnection: close\r\nlocation: /slow\r\ncontent-length: 0\r\n\r\n"),
        // A frame of another site, and one that goes on to the site of the page.
        "/far" | "/back" => {
            let (port, to) = (stream.local_addr().unwrap().port(), if path == "/far" { "/slow" } else { "/leads" });
            write!(stream, "{}<title>far</title><body style='margin:0'><iframe src='http://localhost:{port}{to}' width=400 height=300 style='border:0'></iframe><script>0</script>", head("content-type: text/html"))
        }
        "/leads" => {
            let port = stream.local_addr().unwrap().port();
            write!(stream, "{}<script>location = 'http://127.0.0.1:{port}/slow'</script>", head("content-type: text/html"))
        }
        // It is not one of those that wait for more.
        "/favicon.ico" => write!(stream, "{}", head("content-type: image/png")),
        "/plain" => write!(stream, "{}<title>plain</title>", head("content-type: text/html")),
        _ => {
            // More is promised than comes.
            let length = if path == "/cut" { "\r\ncontent-length: 100000" } else { "" };
            let begun = write!(stream, "{}{BEGINS}", head(&format!("content-type: text/html; charset=utf-8{length}")));
            open.lock().unwrap().push(stream);
            begun
        }
    };
}

struct Bench {
    b: Browser,
    wake: Receiver<()>,
    home: String,
    open: Open,
    pixels: Vec<u32>,
}

impl Bench {
    fn open(path: &str) -> Bench {
        let open = Open::default();
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let home = format!("http://{}", listener.local_addr().unwrap());
        let theirs = open.clone();
        std::thread::spawn(move || {
            for stream in listener.incoming().flatten() {
                let open = theirs.clone();
                std::thread::spawn(move || answer(stream, &open));
            }
        });
        let (tx, wake) = channel();
        let waker = Arc::new(move || {
            let _ = tx.send(());
        });
        let options = Options { page_processes: true, page_program: Some(env!("CARGO_BIN_EXE_leanium-page").into()), ..Options::default() };
        let mut t = Bench { b: Browser::new(options, (400, 300), 1.0, waker), wake, home, open, pixels: vec![0; 400 * 300] };
        t.go(path);
        t
    }

    fn go(&mut self, path: &str) {
        let url = format!("{}{path}", self.home);
        self.b.navigate(&url, Instant::now());
        self.step();
    }

    fn step(&mut self) {
        let _ = self.wake.recv_timeout(Duration::from_millis(5));
        self.b.update(Instant::now());
        if self.b.needs_frame() {
            self.b.draw(&mut self.pixels, Instant::now());
        }
    }

    fn until(&mut self, what: &str, mut done: impl FnMut(&mut Bench) -> bool) {
        let start = Instant::now();
        while !done(self) {
            assert!(start.elapsed() < Duration::from_secs(20), "waiting for: {what}; {:?}", self.b.title());
            self.step();
        }
    }

    /// The page is seen, and its script has run, though its document has not ended.
    fn begun(&mut self) {
        self.until("the first part", |t| {
            let seen = t.pixels.iter().filter(|p| **p & 0xff_ff_ff == COLOR).count();
            t.b.title() == "begun script" && seen > 400 * 100
        });
        assert_eq!(self.open.lock().unwrap().len(), 1);
        assert!(!self.b.settled());
    }

    fn goes_on(&self, text: &str) {
        self.open.lock().unwrap().iter_mut().for_each(|s| s.write_all(text.as_bytes()).unwrap());
    }

    fn ends(&self) {
        self.open.lock().unwrap().clear();
    }
}

/// The document of a frame of another site, wherever it is shown, comes as that of a page.
#[test]
fn a_far_frame_is_seen_before_its_last_byte() {
    for path in ["/far", "/back"] {
        let mut t = Bench::open(path);
        let seen = |t: &Bench, color: u32| t.pixels.iter().filter(|p| **p & 0xff_ff_ff == color).count() > 400 * 100;
        t.until("the first part", |t| seen(t, COLOR));
        assert_eq!(t.open.lock().unwrap().len(), 1);
        assert!(!t.b.settled());
        t.goes_on("<script>document.body.style.background = '#654321'</script>");
        t.until("the second part", |t| seen(t, 0x65_43_21));
        assert!(!t.b.settled());
        t.ends();
        t.until("the end", |t| t.b.settled());
    }
}

#[test]
fn a_server_hears_that_a_far_frame_is_gone() {
    let mut t = Bench::open("/far");
    t.until("the first part", |t| t.pixels.iter().any(|p| *p & 0xff_ff_ff == COLOR));
    t.b.eval("document.querySelector('iframe').remove(); 0");
    let mut stream = t.open.lock().unwrap().pop().unwrap();
    stream.set_nonblocking(true).unwrap();
    // Nothing more is asked at this connection, so it can only end.
    t.until("the end of the request", |_| !matches!(stream.read(&mut [0; 64]), Err(e) if e.kind() == std::io::ErrorKind::WouldBlock));
}

#[test]
fn a_page_is_seen_before_its_last_byte() {
    let mut t = Bench::open("/slow");
    t.begun();
    t.goes_on("<script>document.title = 'more'</script>");
    t.until("the second part", |t| t.b.title() == "more");
    t.goes_on("<script>onload = () => document.title += ' loaded'</script>");
    t.ends();
    t.until("the end", |t| t.b.title() == "more loaded" && t.b.settled());
}

/// Where a redirect leads is known before anything goes to the process.
#[test]
fn a_redirect_leads_there() {
    let mut t = Bench::open("/led");
    t.begun();
    assert!(t.b.url().ends_with("/slow"), "{}", t.b.url());
}

#[test]
fn what_has_come_of_a_page_stays() {
    let mut t = Bench::open("/cut");
    t.begun();
    t.ends();
    t.until("rest", |t| t.b.settled());
    assert_eq!(t.b.title(), "begun script");
}

#[test]
fn a_server_hears_that_the_user_has_gone_elsewhere() {
    let mut t = Bench::open("/slow");
    t.begun();
    t.go("/plain");
    t.until("the other page", |t| t.b.title() == "plain" && t.b.settled());
    let mut stream = t.open.lock().unwrap().pop().unwrap();
    stream.set_read_timeout(Some(Duration::from_secs(10))).unwrap();
    // Closed, or cut off.
    match stream.read(&mut [0]) {
        Ok(read) => assert_eq!(read, 0),
        Err(e) => assert!(!matches!(e.kind(), std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut), "{e}"),
    }
}

/// A long document whose page is busy meanwhile arrives as a whole.
#[test]
fn a_busy_page_gets_all_of_it() {
    let mut t = Bench::open("/slow");
    t.begun();
    t.goes_on("<script>{ const end = Date.now() + 300; while (Date.now() < end); }</script>");
    let filler = format!("<!--{}-->", "x".repeat(1 << 20));
    (0..8).for_each(|_| t.goes_on(&filler));
    t.goes_on("<script>document.title = 'end'</script>");
    t.ends();
    t.until("the end", |t| t.b.title() == "end" && t.b.settled());
}
