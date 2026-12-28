//! Who gets what is dropped on a page with a frame of another site: he in whose area it was, as
//! the browser knows it, or nobody.
#![cfg(target_os = "macos")]

use std::io::{Read, Write};
use std::net::TcpListener;
use std::path::PathBuf;
use std::sync::mpsc::{channel, Receiver};
use std::sync::Arc;
use std::time::{Duration, Instant};

use lean_window::input::Mods;
use lean_window::scroll::Phase;
use lean_window::ui::HEIGHT;
use lean_window::{Browser, Options};

const SIZE: (u32, u32) = (600, 400);

/// The upper 60 px are of the page, which adds what it gets to its title. Below that is the frame.
const PAGE: &str = "<!doctype html><title>-</title><style>*{margin:0;border:0}</style><div id=d style='height:60px'>page</div>\
    <iframe src='FRAME' style='display:block;width:200px;height:100px'></iframe>MORE<script>\
    const say = (x) => document.title += ' ' + x; onmessage = (e) => say(e.data);\
    addEventListener('dragover', (e) => e.preventDefault());\
    addEventListener('drop', (e) => { e.preventDefault(); say('page=' + e.dataTransfer.files.length); });</script>";
const FRAME: &str = "<!doctype html><body style='height:100px'><script>addEventListener('dragover', (e) => e.preventDefault());\
    addEventListener('drop', (e) => { e.preventDefault(); top.postMessage('frame=' + e.dataTransfer.files.length, '*'); });</script>";
/// Something of the page over its frame.
const COVER: &str = "<div style='position:absolute;top:60px;left:0;width:200px;height:100px'>drop it here</div>";
/// A click keeps the page busy for longer than something dropped waits.
const BUSY: &str = "<script>d.onclick = () => { const t = Date.now(); while (Date.now() - t < 4000); say('done'); };</script>";

/// Says what is in a folder that it gets, and reads one of the files.
const FOLDER: &str = "<!doctype html><title>-</title><body style='height:300px'><script>\
    addEventListener('dragover', (e) => e.preventDefault());\
    addEventListener('drop', (e) => { e.preventDefault(); const all = e.dataTransfer.items, count = all.length, folder = all[0].webkitGetAsEntry();\
      folder.createReader().readEntries((inside) => { const names = inside.map((x) => x.name + (x.isDirectory ? '/' : '')).join();\
        folder.getFile('deep/c.txt', {}, (x) => x.file(async (f) => { document.title = [count, folder.name, names, f.webkitRelativePath, await f.text(), all.length].join(' '); })); }); });</script>";

fn serve() -> String {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    std::thread::spawn(move || {
        for mut stream in listener.incoming().flatten() {
            let (mut got, mut chunk) = (Vec::new(), [0u8; 2048]);
            while !got.windows(4).any(|w| w == b"\r\n\r\n") {
                match stream.read(&mut chunk) {
                    Ok(n) if n > 0 => got.extend_from_slice(&chunk[..n]),
                    _ => break,
                }
            }
            let path = String::from_utf8_lossy(&got).split(' ').nth(1).unwrap_or("").to_owned();
            let page = |more: &str| PAGE.replace("FRAME", &format!("http://localhost:{port}/frame")).replace("MORE", more);
            let body = match path.as_str() {
                "/frame" => FRAME.to_owned(),
                "/cover" => page(COVER),
                "/busy" => page(BUSY),
                "/folder" => FOLDER.to_owned(),
                _ => page(""),
            };
            let _ = write!(stream, "HTTP/1.1 200 OK\r\ncontent-type: text/html; charset=utf-8\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}", body.len());
        }
    });
    format!("http://127.0.0.1:{port}")
}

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
    fn new(name: &str, page_processes: bool) -> Bench {
        let dir = std::env::temp_dir().join(format!("lean_window-dropping-{name}-{page_processes}-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let (tx, wake) = channel();
        let waker = Arc::new(move || {
            let _ = tx.send(());
        });
        let page_program = page_processes.then(|| env!("CARGO_BIN_EXE_leanium-page").into());
        let options = Options { page_processes, page_program, downloads: Some(dir.clone()), ..Options::default() };
        Bench { b: Browser::new(options, SIZE, 1.0, waker), pixels: vec![0; (SIZE.0 * SIZE.1) as usize], wake, dir }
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

    fn titled(&mut self, title: &str) {
        self.until(title, |t| t.b.title() == title);
    }

    fn open(&mut self, url: &str) {
        self.b.navigate(url, Instant::now());
        self.step();
        self.until("the page", |t| t.b.complete() && !t.b.loading() && t.b.url() == url);
    }

    /// Drops a file at a point below the bars, without waiting for anything.
    fn drop_file(&mut self, x: f32, y: f32) {
        let file = self.dir.join("a.txt");
        std::fs::write(&file, "words").unwrap();
        self.b.files_dropped(&[file], (x, y + HEIGHT), Mods::default(), Instant::now());
    }

    /// The same, until that is over.
    fn dropped(&mut self, x: f32, y: f32) {
        self.drop_file(x, y);
        self.until("the end of the drag", |t| !t.b.is_dragging());
    }

    fn settle(&mut self) {
        self.until("rest", |t| t.b.settled());
    }
}

/// The page is seen twice as large: what is in the frame then was beside it before.
#[test]
fn a_magnified_page_gives_it_to_whom_the_user_sees() {
    for page_processes in [false, true] {
        let mut t = Bench::new("large", page_processes);
        t.open(&format!("{}/", serve()));
        t.settle();
        t.dropped(20.0, 40.0);
        t.titled("- page=1");
        t.b.pointer_moved(0.0, HEIGHT);
        for (by, phase) in [(0.0, Phase::Began), (1.0, Phase::Moved), (0.0, Phase::Ended)] {
            t.b.pinch(by, phase, Instant::now());
        }
        t.settle();
        t.dropped(20.0, 100.0);
        t.titled("- page=1 page=1");
        t.dropped(20.0, 140.0);
        t.titled("- page=1 page=1 frame=1");
    }
}

/// The page says that it is over something of its own, where the browser has a frame.
#[test]
fn a_page_gets_nothing_that_was_dropped_in_the_area_of_a_frame() {
    let mut t = Bench::new("cover", true);
    t.open(&format!("{}/cover", serve()));
    t.settle();
    t.dropped(20.0, 100.0);
    t.dropped(20.0, 30.0);
    t.titled("- page=1");
}

/// The page gets what is in a folder, but nothing hidden, and no way to where it is.
#[test]
fn a_folder_is_dropped_with_what_is_in_it() {
    for page_processes in [false, true] {
        let mut t = Bench::new("folder", page_processes);
        t.open(&format!("{}/folder", serve()));
        t.settle();
        let folder = t.dir.join("in");
        std::fs::create_dir_all(folder.join("deep")).unwrap();
        for (name, text) in [("a.txt", "a"), (".hidden", "no"), ("deep/c.txt", "words")] {
            std::fs::write(folder.join(name), text).unwrap();
        }
        t.b.files_dropped(&[folder], (20.0, 40.0 + HEIGHT), Mods::default(), Instant::now());
        t.until("the end of the drag", |t| !t.b.is_dragging());
        t.titled("1 in a.txt,deep/ in/deep/c.txt words 0");
    }
}

/// It does not answer in time: nobody gets it, and the window goes on.
#[test]
fn a_busy_page_does_not_hold_the_user_up() {
    let mut t = Bench::new("busy", true);
    t.open(&format!("{}/busy", serve()));
    t.settle();
    t.b.pointer_moved(20.0, 30.0 + HEIGHT);
    t.b.pointer_pressed(Mods::default(), Instant::now());
    t.b.pointer_released(false, Instant::now());
    let start = Instant::now();
    t.dropped(20.0, 100.0);
    assert!(start.elapsed() < Duration::from_millis(3500), "{:?}", start.elapsed());
    t.titled("- done");
    t.settle();
    t.dropped(20.0, 100.0);
    t.titled("- done frame=1");
}
