//! The blocker in the window: what it refuses and hides, the count beside the address, and the
//! switch for a site. The list is made up and lies in the profile.

use std::io::{Read, Write};
use std::net::TcpListener;
use std::sync::mpsc::{channel, Receiver};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use lean_net::{Profile, ProfileOptions};
use lean_window::input::Mods;
use lean_window::ui::{HEIGHT, TABS};
use lean_window::{Browser, Options};

const SIZE: (u32, u32) = (900, 400);
const LIST: &str = "! made up\n/adverts/*$script\n/frames/ad.$subdocument\n/stats/beacon\n##.advert\n127.0.0.1##.own-advert\n";
const PAGE: &str = "<!doctype html><title>quiet</title><div class=advert id=a>a</div><div class=own-advert id=b>b</div><p id=c>c</p>\
    <script src=/adverts/1.js></script><script src=/plain.js></script><iframe src=/frames/ad.html></iframe>\
    <script>fetch('/stats/beacon').catch(() => 0)</script>";

/// Serves the page, and tells what was asked for.
fn serve() -> (String, Arc<Mutex<Vec<String>>>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let at = format!("http://{}/", listener.local_addr().unwrap());
    let asked: Arc<Mutex<Vec<String>>> = Arc::default();
    let heard = asked.clone();
    std::thread::spawn(move || {
        for mut stream in listener.incoming().flatten() {
            let mut buf = [0u8; 8192];
            let n = stream.read(&mut buf).unwrap_or(0);
            let head = String::from_utf8_lossy(&buf[..n]).into_owned();
            let path = head.split(' ').nth(1).unwrap_or("/").to_owned();
            let (kind, body) = match path.as_str() {
                "/" => ("text/html", PAGE),
                "/adverts/1.js" => ("text/javascript", "document.title = 'loud'"),
                "/plain.js" => ("text/javascript", "window.plain = 1"),
                _ => ("text/html", ""),
            };
            heard.lock().unwrap().push(path);
            let _ = write!(stream, "HTTP/1.1 200 OK\r\ncontent-type: {kind}\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}", body.len());
        }
    });
    (at, asked)
}

struct Bench {
    b: Browser,
    pixels: Vec<u32>,
    wake: Receiver<()>,
}

impl Bench {
    fn until(&mut self, what: &str, done: impl Fn(&Browser) -> bool) {
        let start = Instant::now();
        while !done(&self.b) {
            assert!(start.elapsed() < Duration::from_secs(20), "waiting for: {what}; {:?} {:?}", self.b.title(), self.b.refusals());
            let _ = self.wake.recv_timeout(Duration::from_millis(5));
            self.b.update(Instant::now());
            if self.b.needs_frame() {
                self.b.draw(&mut self.pixels, Instant::now());
            }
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
            let _ = self.wake.recv_timeout(Duration::from_millis(5));
            self.b.update(Instant::now());
        }
    }
}

fn blocks_until_told_otherwise(page_processes: bool, name: &str) {
    let dir = std::path::Path::new(env!("CARGO_TARGET_TMPDIR")).join(format!("blocker-{name}-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let profile = Profile::open_with(&dir, ProfileOptions::default()).unwrap();
    profile.write_own("filters", b"leanium-filters 1\nstamp 1\nblocker on\nlist 0 0 0 5 0 file made up\n").unwrap();
    profile.write_own("filterlista", LIST.as_bytes()).unwrap();
    let (url, asked) = serve();
    let (tx, wake) = channel();
    let waker = Arc::new(move || {
        let _ = tx.send(());
    });
    let options = Options { profile: Some(profile), page_processes, page_processes_given: true, page_program: Some(env!("CARGO_BIN_EXE_leanium-page").into()), ..Options::default() };
    let mut t = Bench { b: Browser::new(options, SIZE, 1.0, waker), pixels: vec![0; (SIZE.0 * SIZE.1) as usize], wake };
    t.b.navigate(&url, Instant::now());
    t.until("three refusals", |b| b.complete() && !b.loading() && b.refusals() == Some((3, false)));
    assert_eq!(t.b.title(), "quiet");
    let shown = "[...'abc'].map(i => document.getElementById(i).offsetHeight > 0).join() + window.plain";
    assert!(t.eval(shown).contains("false,false,true1"));
    // One that comes later is hidden, too.
    assert!(t.eval("c.className = 'advert'; String(c.offsetHeight === 0)").contains("true"));
    assert!(asked.lock().unwrap().iter().all(|p| !["/adverts/1.js", "/frames/ad.html", "/stats/beacon"].contains(&p.as_str())), "{asked:?}");

    // A click on the count.
    t.b.pointer_moved(SIZE.0 as f32 - 40.0, (TABS + HEIGHT) / 2.0);
    t.b.pointer_pressed(Mods::default(), Instant::now());
    t.b.pointer_released(false, Instant::now());
    t.until("the page as it is", |b| b.title() == "loud" && !b.loading());
    assert_eq!(t.b.refusals(), Some((0, true)));
    assert!(t.eval(shown).contains("true,true,true1"));
    assert!(asked.lock().unwrap().iter().any(|p| p == "/adverts/1.js"));
    drop(t);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn blocks_in_this_process() {
    blocks_until_told_otherwise(false, "here");
}

#[test]
fn blocks_for_page_processes() {
    blocks_until_told_otherwise(true, "apart");
}
