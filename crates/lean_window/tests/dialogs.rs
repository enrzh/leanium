//! `alert`, `confirm` and `prompt`: scripts wait, the user is not kept.

use std::io::{Read, Write};
use std::net::TcpListener;
use std::sync::mpsc::{channel, Receiver};
use std::sync::Arc;
use std::time::{Duration, Instant};

use lean_window::input::{parse_key, Mods};
use lean_window::ui::HEIGHT;
use lean_window::{Browser, Options};

const SIZE: (u32, u32) = (600, 400);

struct Bench {
    b: Browser,
    pixels: Vec<u32>,
    wake: Receiver<()>,
}

fn serve(pages: &'static [(&'static str, &'static str)]) -> String {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let at = format!("http://{}", listener.local_addr().unwrap());
    std::thread::spawn(move || {
        for mut stream in listener.incoming().flatten() {
            let mut buf = [0u8; 4096];
            let n = stream.read(&mut buf).unwrap_or(0);
            let head = String::from_utf8_lossy(&buf[..n]).into_owned();
            let path = head.split(' ').nth(1).unwrap_or("/");
            let body = pages.iter().find(|p| p.0 == path).map_or("", |p| p.1);
            let _ = write!(stream, "HTTP/1.1 200 OK\r\ncontent-type: text/html; charset=utf-8\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}", body.len());
        }
    });
    at
}

impl Bench {
    fn new() -> Bench {
        let (tx, wake) = channel();
        let waker = Arc::new(move || {
            let _ = tx.send(());
        });
        Bench { b: Browser::new(Options::default(), SIZE, 1.0, waker), pixels: vec![0; (SIZE.0 * SIZE.1) as usize], wake }
    }

    fn until(&mut self, what: &str, done: impl Fn(&Browser) -> bool) {
        let start = Instant::now();
        while !done(&self.b) {
            assert!(start.elapsed() < Duration::from_secs(20), "waiting for: {what}; {:?} {:?}", self.b.title(), self.b.dialog());
            let _ = self.wake.recv_timeout(Duration::from_millis(5));
            self.b.update(Instant::now());
            if self.b.needs_frame() {
                self.b.draw(&mut self.pixels, Instant::now());
            }
        }
    }

    fn asks(&mut self, message: &str) {
        self.until(message, |b| b.dialog().is_some_and(|d| d.1 == message));
    }

    fn titled(&mut self, title: &str) {
        self.until(title, |b| b.title() == title);
    }

    fn key(&mut self, name: &str) {
        let (k, m) = parse_key(name).unwrap();
        self.b.key(&k, m, Instant::now());
        self.b.key_up(&k, m);
    }
}

const ASKS: &str = "<title>-</title><script>
setTimeout(() => {
  alert('one');
  const two = confirm('two');
  const three = prompt('three', 'old');
  const four = confirm('four');
  document.title = [two, three, four].join();
}, 50);
</script>";

const LOOPS: &str = "<title>-</title><script>
setTimeout(() => { for (let i = 0; i < 100; i++) alert('again'); document.title = 'out'; }, 50);
</script>";

const FRAMED: &str = "<title>-</title><iframe sandbox='allow-scripts' srcdoc=\"<script>
parent.postMessage(String(confirm('no')), '*')</script>\"></iframe>
<script>onmessage = (e) => { document.title = 'frame ' + e.data; };</script>";

const PAGES: &[(&str, &str)] = &[("/asks", ASKS), ("/loops", LOOPS), ("/framed", FRAMED), ("/plain", "<title>plain</title>")];

#[test]
fn script_waits_for_each_answer() {
    let at = serve(PAGES);
    let mut t = Bench::new();
    t.b.navigate(&format!("{at}/asks"), Instant::now());
    t.asks("one");
    assert!(t.b.dialog().unwrap().0.starts_with("127.0.0.1:"));
    t.key("Enter");
    t.asks("two");
    t.key("Enter");
    t.asks("three");
    t.key("n");
    t.key("e");
    t.key("w");
    t.key("Enter");
    t.asks("four");
    t.key("Escape");
    t.titled("true,new,false");
    assert!(t.b.dialog().is_none());
}

#[test]
fn the_user_can_have_no_more() {
    let at = serve(PAGES);
    let mut t = Bench::new();
    t.b.navigate(&format!("{at}/loops"), Instant::now());
    t.asks("again");
    assert!(t.b.answer_dialog(false, true));
    t.titled("out");
    assert!(t.b.dialog().is_none());
}

#[test]
fn a_tab_behind_does_not_come_forward_and_can_be_closed() {
    let at = serve(PAGES);
    let mut t = Bench::new();
    t.b.navigate(&format!("{at}/plain"), Instant::now());
    t.titled("plain");
    t.b.open_tab(&format!("{at}/loops"), true, Instant::now());
    // Nothing is shown for it while another tab is in front.
    let end = Instant::now() + Duration::from_millis(500);
    t.until("a while", |_| Instant::now() > end);
    assert!(t.b.dialog().is_none() && t.b.title() == "plain");
    t.b.select_tab(1, Instant::now());
    t.asks("again");
    // Clicks in the page do not reach it, and the tab can go.
    t.b.pointer_moved(20.0, HEIGHT + 300.0);
    t.b.pointer_pressed(Mods::default(), Instant::now());
    t.b.pointer_released(false, Instant::now());
    assert!(t.b.dialog().is_some());
    t.b.close_tab(1, Instant::now());
    assert!(t.b.dialog().is_none());
    t.titled("plain");
}

#[test]
fn a_sandboxed_frame_is_not_heard() {
    let at = serve(PAGES);
    let mut t = Bench::new();
    t.b.navigate(&format!("{at}/framed"), Instant::now());
    t.titled("frame false");
    assert!(t.b.dialog().is_none());
}
