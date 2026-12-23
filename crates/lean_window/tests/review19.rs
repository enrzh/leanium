//! An independent review of downloads: how many files a page saves, and what a sandbox forbids.
#![allow(dead_code, unused_imports)]
use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::PathBuf;
use std::sync::mpsc::{channel, Receiver};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use lean_window::downloads::{Act, Row};
use lean_window::input::Mods;
use lean_window::ui::HEIGHT;
use lean_window::{Browser, Chooser, Options};

const SIZE: (u32, u32) = (600, 400);
const BIG: usize = 3_000_000;

struct Bench {
    b: Browser,
    pixels: Vec<u32>,
    wake: Receiver<()>,
    dir: PathBuf,
}

impl Drop for Bench {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

impl Bench {
    fn new(name: &str) -> Bench {
        Bench::with(name, None)
    }

    fn with(name: &str, chooser: Option<Chooser>) -> Bench {
        let dir = std::env::temp_dir().join(format!("lean_window-downloads-{name}-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let (tx, wake) = channel();
        let waker = Arc::new(move || {
            let _ = tx.send(());
        });
        let options = Options { downloads: Some(dir.clone()), chooser, ..Options::default() };
        Bench { b: Browser::new(options, SIZE, 1.0, waker), pixels: vec![0; (SIZE.0 * SIZE.1) as usize], wake, dir }
    }

    fn step(&mut self) {
        let _ = self.wake.recv_timeout(Duration::from_millis(5));
        self.b.update(Instant::now());
        if self.b.needs_frame() {
            self.b.draw(&mut self.pixels, Instant::now());
        }
    }

    fn until(&mut self, what: &str, done: impl Fn(&mut Browser) -> bool) {
        let start = Instant::now();
        while !done(&mut self.b) {
            assert!(start.elapsed() < Duration::from_secs(20), "waiting for: {what}; {:?} at {:?}, {:?}", self.b.downloads().rows(), self.b.address(), self.b.title());
            self.step();
        }
    }

    fn open(&mut self, url: &str) {
        self.b.navigate(url, Instant::now());
        self.step();
        self.until("settled", |b| b.settled());
    }

    /// Clicks at a point of the window.
    fn click(&mut self, x: f32, y: f32) {
        self.b.pointer_moved(x, y);
        self.b.pointer_pressed(Mods::default(), Instant::now());
        self.b.pointer_released(false, Instant::now());
    }

    fn rows(&mut self) -> Vec<Row> {
        self.b.downloads().rows()
    }

    fn saved(&mut self, count: usize) {
        self.until("saved files", move |b| {
            let rows = b.downloads().rows();
            rows.len() == count && rows.iter().all(|r| r.state == "Saved")
        });
    }

    /// The names in the folder.
    fn files(&self) -> Vec<String> {
        let mut all: Vec<String> =
            std::fs::read_dir(&self.dir).unwrap().map(|f| f.unwrap().file_name().into_string().unwrap()).collect();
        all.sort();
        all
    }

    fn read(&self, name: &str) -> Vec<u8> {
        std::fs::read(self.dir.join(name)).unwrap()
    }
}


const FILL: &str = "style='display:block;width:500px;height:300px;border:0;background:#ff0000'";

fn answer(s: &mut TcpStream, path: &str, base: &str) {
    // The same with the permission, to see that the ways are open then.
    let (path, more) = path.strip_suffix("!").map_or((path, ""), |p| (p, " allow-downloads"));
    let mut send = |more: &str, body: &str| {
        let _ = write!(s, "HTTP/1.1 200 OK\r\nConnection: close\r\nContent-Length: {}\r\n{more}\r\n\r\n{body}", body.len());
    };
    let web = "Content-Type: text/html";
    let page = |body: String| format!("<!doctype html><title>page</title><body style='margin:0'>{body}").replace("sandbox='allow-scripts", &format!("sandbox='allow-scripts{more}"));
    let file = "Content-Type: application/octet-stream\r\nContent-Disposition: attachment; filename=\"a.bin\"";
    // Of another origin than `localhost`.
    let other = base.replace("127.0.0.1", "localhost");
    match path {
        // The page and the frame in it save in turn, after one click in the frame.
        "/turns" => send(web, &page(format!("<iframe src=/turn {FILL}></iframe><a id=k href=/turn download=page.html></a>
            <script>onmessage = () => {{ let n = 0; const t = setInterval(() => {{ k.click(); if (++n > 9) clearInterval(t) }}, 200) }}</script>"))),
        "/turn" => send(web, &page(format!("<div {FILL}>x</div><a id=k href=/turn download=frame.html></a>
            <script>onclick = (e) => {{ if (e.target === k) return; parent.postMessage(1, '*'); setTimeout(() => {{ let n = 0; const t = setInterval(() => {{ k.click(); if (++n > 9) clearInterval(t) }}, 200) }}, 100) }}</script>"))),
        "/late" => {
            std::thread::sleep(Duration::from_millis(1500));
            send(file, "content");
        }
        "/file" => send(file, "content"),
        // A sandbox without `allow-downloads`, and all the ways out of it.
        "/top" => send(web, &page(format!("<iframe sandbox='allow-scripts allow-top-navigation allow-popups' src=/top-in {FILL}></iframe>"))),
        "/top-in" => send(web, &page("<div style='height:300px'>x</div><script>onclick = () => { top.location = '/file' }</script>".into())),
        "/popup" => send(web, &page(format!("<iframe sandbox='allow-scripts allow-popups' src=/popup-in {FILL}></iframe>"))),
        "/popup-in" => send(web, &page("<div style='height:300px'>x</div><script>onclick = () => { open('/file') }</script>".into())),
        "/escape" => send(web, &page(format!("<iframe sandbox='allow-scripts allow-popups allow-popups-to-escape-sandbox' src=/popup-in {FILL}></iframe>"))),
        "/nested" => send(web, &page(format!("<iframe sandbox='allow-scripts' src=/nested-in {FILL}></iframe>"))),
        "/nested-in" => send(web, &page(format!("<iframe src='{other}/file'></iframe><iframe srcdoc=\"<meta http-equiv=refresh content='0;url={base}/file'>\"></iframe><iframe id=e></iframe><script>e.contentWindow.location = '{base}/file'</script>"))),
        "/link" => send(web, &page(format!("<iframe sandbox='allow-scripts' src=/link-in {FILL}></iframe>"))),
        "/link-in" => send(web, &page("<div style='height:300px'>x</div><a id=k></a><script>onclick = (e) => { if (e.target === k) return;
            for (const [h, d] of [['data:text/plain,x', 'x.txt'], [URL.createObjectURL(new Blob(['x'])), 'y.txt'], ['/file', 'z'], ['/file', null]]) { k.href = h; d === null ? k.removeAttribute('download') : k.download = d; k.click() } }</script>".into())),
        "/csp" => send(&format!("{web}\r\nContent-Security-Policy: sandbox allow-scripts{more}"), &page(format!("<div {FILL}>x</div><script>onclick = () => {{ location = '/file' }}</script>"))),
        "/names" => send(web, &page(format!("<a {FILL} href='data:text/plain,x' download='../\u{202e}..//.x\u{202e}txt.command '>x</a>"))),
        _ => send(web, "?"),
    }
}

fn serve() -> String {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let own = base.clone();
    std::thread::spawn(move || {
        for s in listener.incoming() {
            let (mut s, base) = (s.unwrap(), own.clone());
            std::thread::spawn(move || {
                let mut buf = [0; 8192];
                let n = s.read(&mut buf).unwrap_or(0);
                let head = String::from_utf8_lossy(&buf[..n]).into_owned();
                answer(&mut s, head.split(' ').nth(1).unwrap_or(""), &base);
            });
        }
    });
    base
}

impl Bench {
    fn linger(&mut self, ms: u64) {
        let end = Instant::now() + Duration::from_millis(ms);
        while Instant::now() < end {
            self.step();
        }
    }
}

/// "A page may start one download for each click or key press."
#[test]
#[ignore = "review19: a page and its frame save files in turn after one click"]
fn one_click_in_a_frame_saves_no_heap_of_files() {
    let (base, mut t) = (serve(), Bench::new("r19-turns"));
    t.open(&format!("{base}/turns"));
    t.click(20.0, HEIGHT + 20.0);
    t.linger(4000);
    let files = t.files();
    assert!(files.len() <= 2, "{} files after one click: {files:?}", files.len());
}

#[test]
fn a_sandbox_saves_nothing() {
    let base = serve();
    for path in ["top", "popup", "nested", "link", "csp"] {
        let mut t = Bench::new(&format!("r19-{path}"));
        t.open(&format!("{base}/{path}"));
        t.click(20.0, HEIGHT + 20.0);
        t.linger(700);
        assert!(t.rows().is_empty() && t.files().is_empty(), "{path}: {:?}", t.rows());
        t.open(&format!("{base}/{path}!"));
        t.click(20.0, HEIGHT + 20.0);
        t.until(path, |b| !b.downloads().is_empty());
    }
}

#[test]
fn a_link_cannot_choose_the_folder() {
    let (base, mut t) = (serve(), Bench::new("r19-names"));
    t.open(&format!("{base}/names"));
    t.click(20.0, HEIGHT + 20.0);
    t.saved(1);
    assert_eq!(t.files(), ["xtxt.command"]);
}
