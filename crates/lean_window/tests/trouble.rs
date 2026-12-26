//! Pages that do not come, and what the user can do then. On this machine only.

use std::io::{Read, Write};
use std::net::{SocketAddr, TcpListener};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::mpsc::{channel, Receiver};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use lean_window::input::{parse_key, Key, Mods};
use lean_window::page::Waker;
use lean_window::{Browser, Network, Options};

/// An address where nobody listens.
fn nowhere() -> SocketAddr {
    TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap()
}

/// Answers any request with a page, and whoever wants encryption with silence.
fn serve(at: SocketAddr) {
    let listener = TcpListener::bind(at).unwrap();
    std::thread::spawn(move || {
        for mut stream in listener.incoming().flatten() {
            let (mut head, mut chunk) = (Vec::new(), [0; 2048]);
            while !head.windows(4).any(|w| w == b"\r\n\r\n") && head.first() != Some(&0x16) {
                match stream.read(&mut chunk) {
                    Ok(n) if n > 0 => head.extend_from_slice(&chunk[..n]),
                    _ => break,
                }
            }
            if head.first() == Some(&b'G') {
                let _ = write!(stream, "HTTP/1.1 200 OK\r\nContent-Type: text/html\r\nContent-Length: 19\r\nConnection: close\r\n\r\n<title>here</title>");
            }
        }
    });
}

struct Bench {
    b: Browser,
    wake: Receiver<()>,
    pixels: Vec<u32>,
}

impl Bench {
    fn new(options: Options) -> Bench {
        let (tx, wake) = channel();
        let waker = Arc::new(move || {
            let _ = tx.send(());
        });
        Bench { b: Browser::new(options, (600, 400), 1.0, waker), wake, pixels: vec![0; 600 * 400] }
    }

    fn step(&mut self) {
        let _ = self.wake.recv_timeout(Duration::from_millis(5));
        self.b.update(Instant::now());
        if self.b.needs_frame() {
            self.b.draw(&mut self.pixels, Instant::now());
        }
    }

    fn until(&mut self, what: &str, done: impl Fn(&Browser) -> bool) {
        let start = Instant::now();
        while !done(&self.b) {
            assert!(start.elapsed() < Duration::from_secs(20), "waiting for: {what}; {} in {}", self.b.title(), self.b.tabs_line());
            self.step();
        }
    }

    fn settle(&mut self) {
        self.step();
        self.until("settled", Browser::settled);
    }

    fn open(&mut self, url: &str) {
        self.b.navigate(url, Instant::now());
        self.settle();
    }

    fn key(&mut self, name: &str) {
        let name = if cfg!(target_os = "macos") { name.to_owned() } else { name.replace("cmd", "ctrl") };
        let (key, mods) = parse_key(&name).unwrap();
        self.b.key(&key, mods, Instant::now());
    }

    /// What somebody hears who has the window read to him: the page runs no scripts.
    fn text(&mut self) -> String {
        self.b.read_aloud(true);
        self.until("the page", |b| b.reading().is_some_and(|r| r.find("Button", "Try again").is_some()));
        let all: Vec<String> = self.b.reading().into_iter().flat_map(|r| r.all()).map(|(_, n)| n.name.clone()).collect();
        self.b.read_aloud(false);
        self.settle();
        all.join(" ")
    }

    /// Goes to a button of the page by keyboard, and presses it.
    fn press(&mut self, button: usize) {
        for _ in 0..button {
            self.key("tab");
            self.settle();
        }
        self.key("enter");
        self.settle();
    }
}

/// A network that the test switches, and how many listen to it.
#[derive(Clone, Default)]
struct Switch {
    on: Arc<AtomicBool>,
    changed: Arc<Mutex<Option<Waker>>>,
    listen: Arc<AtomicUsize>,
}

struct Listens(Arc<AtomicUsize>);

impl Drop for Listens {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::SeqCst);
    }
}

impl Switch {
    fn network(&self) -> Network {
        let (on, me) = (self.on.clone(), self.clone());
        Network {
            is_there: Arc::new(move || on.load(Ordering::SeqCst)),
            watch: Arc::new(move |changed: Waker| -> Option<Box<dyn Send>> {
                *me.changed.lock().unwrap() = Some(changed);
                me.listen.fetch_add(1, Ordering::SeqCst);
                Some(Box::new(Listens(me.listen.clone())))
            }),
        }
    }

    fn turn(&self, on: bool) {
        self.on.store(on, Ordering::SeqCst);
        let changed = self.changed.lock().unwrap().clone();
        if let Some(changed) = changed {
            changed();
        }
    }
}

#[test]
fn a_page_that_did_not_come_can_be_tried_again() {
    let at = nowhere();
    let mut t = Bench::new(Options::default());
    t.open(&format!("http://{at}/x"));
    assert!(t.b.failed());
    let text = t.text();
    assert!(text.contains("cannot be reached") && text.contains("Try again") && !text.contains("without encryption"), "{text}");
    t.press(1);
    assert!(t.b.failed(), "nobody is there yet");
    serve(at);
    t.press(1);
    assert_eq!((t.b.failed(), t.b.title()), (false, "here"));
    assert_eq!(t.b.url(), format!("http://{at}/x"));
}

#[test]
fn a_page_comes_by_itself_once_the_network_is_back() {
    let (at, switch) = (nowhere(), Switch::default());
    let mut t = Bench::new(Options { network: Some(switch.network()), ..Options::default() });
    t.open("about:newtab");
    assert_eq!(switch.listen.load(Ordering::SeqCst), 0, "nobody asks while all is well");
    t.open(&format!("http://{at}/x"));
    assert!(t.b.failed());
    assert_eq!(switch.listen.load(Ordering::SeqCst), 1);
    serve(at);
    // It goes away once more: that is a change, too, but no reason.
    switch.turn(false);
    let start = Instant::now();
    while start.elapsed() < Duration::from_millis(1300) {
        t.step();
    }
    assert!(t.b.failed() && !t.b.loading());
    switch.turn(true);
    t.until("the page", |b| b.title() == "here" && !b.failed());
    t.settle();
    assert_eq!(switch.listen.load(Ordering::SeqCst), 0);
}

#[test]
fn a_host_that_was_typed_is_opened_without_encryption_only_when_the_user_says_so() {
    let at = nowhere();
    serve(at);
    let mut t = Bench::new(Options::default());
    t.open("about:newtab");
    // This machine as a number, which nothing takes for this machine.
    let typed = format!("2130706433:{}", at.port());
    t.key("cmd+l");
    for c in typed.chars() {
        t.b.key(&Key::Text(c.into()), Mods::default(), Instant::now());
    }
    t.key("enter");
    t.settle();
    assert!(t.b.failed());
    assert_eq!(t.b.url(), format!("https://{at}/"));
    assert!(t.text().contains("Open it without encryption?"));
    // Trying again does not lose the question, and does not answer it.
    t.press(1);
    assert!(t.b.failed() && t.b.url().starts_with("https:"));
    t.press(2);
    assert_eq!((t.b.url(), t.b.title()), (&*format!("http://{at}/"), "here"));

    // Whoever writes https means it.
    t.open(&format!("https://{at}/"));
    assert!(t.b.failed() && !t.text().contains("without encryption"));
}
