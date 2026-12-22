//! Drives a [`Browser`] without a window, on local pages.

use std::io::{Read, Write};
use std::net::TcpListener;
use std::path::PathBuf;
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
    size: (u32, u32),
    wake: Receiver<()>,
}

impl Bench {
    fn new(scale: f32) -> Bench {
        let (tx, wake) = channel();
        let waker = Arc::new(move || {
            let _ = tx.send(());
        });
        let size = (
            (SIZE.0 as f32 * scale) as u32,
            (SIZE.1 as f32 * scale) as u32,
        );
        let b = Browser::new(Options::default(), size, scale, waker);
        Bench {
            b,
            pixels: vec![0; (size.0 * size.1) as usize],
            size,
            wake,
        }
    }

    fn frame(&mut self) {
        self.b.update(Instant::now());
        if self.b.needs_frame() {
            self.b.draw(&mut self.pixels, Instant::now());
        }
    }

    /// Runs until `done`; panics after 20 s.
    fn until(&mut self, what: &str, done: impl Fn(&Browser) -> bool) {
        let start = Instant::now();
        while !done(&self.b) {
            assert!(
                start.elapsed() < Duration::from_secs(20),
                "waiting for: {what}"
            );
            let _ = self.wake.recv_timeout(Duration::from_millis(5));
            self.frame();
        }
    }

    fn settle(&mut self) {
        self.frame();
        self.until("settled", Browser::settled);
    }

    fn open(&mut self, url: &str) {
        self.b.navigate(url, Instant::now());
        self.settle();
    }

    fn key(&mut self, name: &str) {
        let (k, m) = parse_key(name).unwrap();
        self.b.key(&k, m, Instant::now());
    }

    fn click(&mut self, x: f32, y: f32) {
        self.b.pointer_moved(x, y);
        self.b.pointer_pressed(Mods::default(), Instant::now());
        self.b.pointer_released(false, Instant::now());
    }

    /// The colour at a point of the page area, in CSS px, as `0xRRGGBB`.
    fn color(&self, x: f32, y: f32, scale: f32) -> u32 {
        let (px, py) = ((x * scale) as usize, ((y + HEIGHT) * scale) as usize);
        self.pixels[py * self.size.0 as usize + px] & 0xff_ffff
    }

    fn y(&self) -> f32 {
        self.b.scroll().0 .1
    }
}

/// A folder with pages that goes away again.
struct Site(PathBuf);

impl Site {
    fn new(name: &str, pages: &[(&str, &str)]) -> Site {
        let dir = std::env::temp_dir().join(format!("lean_window-{name}-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        for (file, body) in pages {
            let html = format!("<!doctype html><title>{file}</title><body style='margin:0;font:20px sans-serif'>{body}");
            std::fs::write(dir.join(file), html).unwrap();
        }
        Site(dir.canonicalize().unwrap())
    }

    fn url(&self, file: &str) -> String {
        format!("file://{}/{file}", self.0.display())
    }
}

impl Drop for Site {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

const LONG: &str = "<div style='height:3000px;background:#0000ff'></div><p><a href=two.html id=l>second page</a></p>\
                    <div id=end style='height:1000px;background:#00ff00'>end</div>";

#[test]
fn links_history_and_scroll_restore() {
    let site = Site::new(
        "history",
        &[
            ("one.html", LONG),
            ("two.html", "<p>two</p><div style='height:900px'></div>"),
        ],
    );
    let mut t = Bench::new(1.0);
    t.open(&site.url("one.html"));
    assert_eq!(t.b.title(), "one.html");
    assert_eq!(t.color(10.0, 10.0, 1.0), 0x0000ff);

    t.b.scroll_to(2900.0, Instant::now());
    t.settle();
    // The link is 100 px of blue and a margin of 20 px below the top.
    t.b.pointer_moved(30.0, HEIGHT + 130.0);
    t.until("pointer over the link", Browser::over_link);
    t.b.pointer_moved(400.0, HEIGHT + 130.0);
    t.until("pointer beside the link", |b| !b.over_link());
    t.click(30.0, HEIGHT + 130.0);
    t.until("second page", |b| b.title() == "two.html");
    t.settle();
    assert_eq!(t.y(), 0.0);

    t.key("alt+left");
    t.until("back", |b| b.title() == "one.html");
    t.settle();
    assert_eq!(t.y(), 2900.0, "the scroll offset is restored");
    assert_eq!(t.color(10.0, 10.0, 1.0), 0x0000ff);
    assert_eq!(t.color(10.0, 300.0, 1.0), 0x00ff00);

    t.key("alt+right");
    t.until("forward", |b| b.title() == "two.html");
}

#[test]
fn fragments_stay_in_the_document() {
    let body = format!("<a href=#end style='display:block;height:40px'>down</a>{LONG}");
    let site = Site::new("fragment", &[("one.html", &body)]);
    let mut t = Bench::new(1.0);
    t.open(&site.url("one.html"));
    t.click(20.0, HEIGHT + 12.0);
    t.until("jump", |b| b.url().ends_with("#end"));
    t.settle();
    assert!(t.y() > 3000.0);
    assert!(t.b.address().ends_with("one.html#end"));
    t.b.traverse(-1, Instant::now());
    assert!(!t.b.loading(), "the same document is not loaded again");
    assert_eq!(t.y(), 0.0);
    // Opened directly, the fragment is honoured as well.
    t.open(&site.url("one.html#end"));
    assert!(t.y() > 3000.0);
}

#[test]
fn keys_scroll_smoothly() {
    let site = Site::new("keys", &[("one.html", LONG)]);
    let mut t = Bench::new(1.0);
    t.open(&site.url("one.html"));
    t.key("Space");
    assert!(t.b.moving());
    t.settle();
    let page = t.y();
    assert!(page > 200.0 && page < 326.0, "{page}");
    t.key("shift+Space");
    t.settle();
    assert_eq!(t.y(), 0.0);
    t.key("End");
    t.settle();
    assert_eq!(t.y(), t.b.scroll().1 .1);
    t.key("Up");
    t.settle();
    assert_eq!(t.y(), t.b.scroll().1 .1 - 40.0);
    t.key("Home");
    t.settle();
    assert_eq!(t.y(), 0.0);
}

#[test]
fn background_tabs_drop_tiles_and_come_back() {
    let site = Site::new("tabs", &[("one.html", LONG), ("two.html", "<p>two")]);
    let mut t = Bench::new(1.0);
    t.open(&site.url("one.html"));
    t.b.scroll_to(3000.0, Instant::now());
    t.settle();
    t.b.open_tab(&site.url("two.html"), true, Instant::now());
    t.settle();
    assert_eq!(t.b.tab_count(), (2, 0));
    assert_eq!(t.b.title(), "one.html");
    t.b.select_tab(1);
    t.settle();
    t.until("memory figures", |b| {
        b.tab_memory().iter().all(|m| m.page.dom > 0)
    });
    let m = t.b.tab_memory();
    assert_eq!(
        (m[0].tiles, m[0].page.images_decoded, m[0].page.fonts),
        (0, 0, 0)
    );
    assert!(m[1].tiles > 0);
    t.b.select_tab(0);
    t.settle();
    assert_eq!(t.y(), 3000.0);
    assert_eq!(t.color(500.0, 300.0, 1.0), 0x00ff00);
    assert!(t.b.close_tab(0, Instant::now()));
    t.settle();
    assert_eq!(t.b.title(), "two.html");
    assert!(!t.b.close_tab(0, Instant::now()), "that was the last tab");
}

#[test]
fn resizing_lays_out_again() {
    let body = "<div style='width:50%;height:100px;background:#ff0000'></div>";
    let site = Site::new("resize", &[("one.html", body)]);
    let mut t = Bench::new(1.0);
    t.open(&site.url("one.html"));
    assert_eq!(t.color(290.0, 50.0, 1.0), 0xff0000);
    t.size = (400, 300);
    t.pixels = vec![0; 400 * 300];
    t.b.resize(t.size, 1.0, Instant::now());
    t.frame();
    assert_eq!(t.color(290.0, 50.0, 1.0), 0xff0000, "the old contents stay");
    t.settle();
    assert_eq!(t.color(190.0, 50.0, 1.0), 0xff0000);
    assert_eq!(t.color(210.0, 50.0, 1.0), 0xffffff);
}

#[test]
fn high_dpi() {
    let body = "<div style='width:100px;height:50px;background:#ff0000'></div>";
    let site = Site::new("dpi", &[("one.html", body)]);
    let mut t = Bench::new(2.0);
    t.open(&site.url("one.html"));
    assert_eq!(t.color(99.5, 49.5, 2.0), 0xff0000);
    assert_eq!(t.color(100.5, 49.0, 2.0), 0xffffff);
    assert_eq!(t.color(99.0, 50.5, 2.0), 0xffffff);
}

#[test]
fn fixed_boxes_stay_while_scrolling() {
    let body = format!("<div style='position:fixed;top:0;left:0;width:100%;height:30px;background:#ff0000'></div>{LONG}");
    let site = Site::new("fixed", &[("one.html", &body)]);
    let mut t = Bench::new(1.0);
    t.open(&site.url("one.html"));
    for y in [0.0, 700.0, 2990.0] {
        t.b.scroll_to(y, Instant::now());
        t.settle();
        assert_eq!(t.color(10.0, 10.0, 1.0), 0xff0000, "at {y}");
        assert_ne!(t.color(300.0, 40.0, 1.0), 0xff0000, "at {y}");
    }
}

#[test]
fn a_new_navigation_cancels_a_slow_one() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let slow = format!("http://{}/", listener.local_addr().unwrap());
    let server = std::thread::spawn(move || {
        let Ok((mut s, _)) = listener.accept() else {
            return;
        };
        let _ = s.read(&mut [0; 1024]);
        std::thread::sleep(Duration::from_millis(400));
        let _ = s.write_all(b"HTTP/1.1 200 OK\r\nContent-Type: text/html\r\nContent-Length: 18\r\nConnection: close\r\n\r\n<title>slow</title");
    });
    let site = Site::new("cancel", &[("one.html", LONG)]);
    let mut t = Bench::new(1.0);
    t.b.navigate(&slow, Instant::now());
    t.frame();
    assert!(t.b.loading() && t.b.address() == slow);
    // The UI thread does not wait for the server.
    let start = Instant::now();
    t.open(&site.url("one.html"));
    assert!(start.elapsed() < Duration::from_millis(390) || cfg!(debug_assertions));
    assert_eq!(t.b.title(), "one.html");
    server.join().unwrap();
    std::thread::sleep(Duration::from_millis(100));
    t.frame();
    assert_eq!(t.b.title(), "one.html", "the late answer is ignored");
    assert!(!t.b.loading());
}

#[test]
fn errors_are_shown_as_a_page() {
    let mut t = Bench::new(1.0);
    t.open("http://127.0.0.1:1/x");
    assert!(t.b.failed());
    assert_eq!(t.b.url(), "http://127.0.0.1:1/x");
    assert_eq!(t.b.address(), "http://127.0.0.1:1/x");
    assert_eq!(t.b.title(), "Cannot open page");
}

#[test]
fn typing_an_address() {
    let site = Site::new("address", &[("one.html", LONG)]);
    let mut t = Bench::new(1.0);
    t.b.open_tab("about:newtab", false, Instant::now());
    t.settle();
    assert_eq!(t.b.address(), "");
    for c in site.0.join("one.htmlx").to_str().unwrap().chars() {
        t.b.key(
            &lean_window::input::Key::Text(c.into()),
            Mods::default(),
            Instant::now(),
        );
    }
    t.key("Backspace");
    t.key("Enter");
    t.settle();
    assert_eq!(t.b.title(), "one.html");
    assert_eq!(t.b.address(), site.url("one.html"));
}

#[test]
fn nothing_happens_at_rest() {
    let site = Site::new("idle", &[("one.html", LONG)]);
    let mut t = Bench::new(1.0);
    t.open(&site.url("one.html"));
    let before = t.b.tile_usage().2;
    t.until("the cache is tidied", |b| {
        b.next_wakeup(Instant::now()).is_none()
    });
    assert!(!t.b.needs_frame());
    assert!(
        t.b.tile_usage().2 < before,
        "tiles outside the view are dropped"
    );
    while t.wake.try_recv().is_ok() {}
    assert!(
        t.wake.recv_timeout(Duration::from_millis(500)).is_err(),
        "no page wakes the window"
    );
}
