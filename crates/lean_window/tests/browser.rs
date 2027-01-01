//! Drives a [`Browser`] without a window, on local pages.

use std::io::{Read, Write};
use std::net::TcpListener;
use std::path::PathBuf;
use std::sync::mpsc::{channel, Receiver};
use std::sync::Arc;
use std::time::{Duration, Instant};

use lean_net::{OnLocked, Profile, ProfileOptions};
use lean_window::input::{parse_key, Mods};
use lean_window::recover::Wake;
use lean_window::ui::HEIGHT;
use lean_window::{Browser, FolderChooser, Options, TabState};

const SIZE: (u32, u32) = (600, 400);

struct Bench {
    b: Browser,
    pixels: Vec<u32>,
    size: (u32, u32),
    wake: Receiver<()>,
    /// Surfaces that are drawn on in turn, and the frame that each shows.
    surfaces: [(Vec<u32>, usize); 3],
    frames: usize,
    draws: usize,
    /// How often a surface was compared with a whole frame.
    compared: usize,
}

/// Pixels between the rows of a surface.
const GAP: usize = 5;

impl Bench {
    fn new(scale: f32) -> Bench {
        Bench::with(Options::default(), scale)
    }

    fn with(options: Options, scale: f32) -> Bench {
        let (tx, wake) = channel();
        let waker = Arc::new(move || {
            let _ = tx.send(());
        });
        let size = (
            (SIZE.0 as f32 * scale) as u32,
            (SIZE.1 as f32 * scale) as u32,
        );
        Bench::of(Browser::new(options, size, scale, waker), size, wake)
    }

    fn of(b: Browser, size: (u32, u32), wake: Receiver<()>) -> Bench {
        Bench {
            b,
            pixels: vec![0; (size.0 * size.1) as usize],
            size,
            wake,
            surfaces: std::array::from_fn(|_| (Vec::new(), 0)),
            frames: 0,
            draws: 0,
            compared: 0,
        }
    }

    fn frame(&mut self) {
        self.b.update(Instant::now());
        if self.b.needs_frame() {
            self.draw();
        }
    }

    /// Draws a surface that shows an older frame, and all of the window, which
    /// must be the same.
    fn draw(&mut self) {
        let (w, h) = (self.size.0 as usize, self.size.1 as usize);
        self.pixels.resize(w * h, 0);
        let now = Instant::now();
        let stride = w + GAP;
        let n = self.surfaces.len();
        // Now and then nothing is drawn beside it, so that the next one has to
        // know what this one has changed.
        let alone = self.draws % 3 == 2;
        self.draws += 1;
        if !alone {
            self.b.draw(&mut self.pixels, now);
            self.frames += 1;
        }
        self.frames += 1;
        // Not always the next one: the system can still read it.
        let (pixels, frame) = &mut self.surfaces[(self.draws + self.draws / 7) % n];
        if pixels.len() != stride * h {
            (*pixels, *frame) = (vec![0xdead_beef; stride * h], 0);
        }
        let age = if *frame == 0 { 0 } else { self.frames - *frame };
        self.b.draw_on(pixels, stride, age, now);
        *frame = self.frames;
        if alone {
            for (part, whole) in pixels.chunks(stride).zip(self.pixels.chunks_mut(w)) {
                whole.copy_from_slice(&part[..w]);
            }
            return;
        }
        let before = std::mem::take(&mut self.pixels);
        self.pixels = vec![0; w * h];
        self.b.draw(&mut self.pixels, now);
        self.frames += 1;
        if before != self.pixels {
            // The page has changed something in between.
            return;
        }
        self.compared += 1;
        for (y, (part, whole)) in pixels.chunks(stride).zip(self.pixels.chunks(w)).enumerate() {
            let differs = part[..w].iter().zip(whole).position(|(a, b)| a != b);
            assert!(differs.is_none(), "after {age} frames, row {y} differs from {}", differs.unwrap_or(0));
            assert!(part[w..].iter().all(|p| *p == 0xdead_beef), "row {y} is drawn too far");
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

/// The page is asked first, and hears only from the frames that they have no use for it.
#[test]
fn the_wheel_goes_on_from_nested_frames() {
    let frames = "<iframe style='border:0;display:block;width:300px;height:200px' srcdoc=\"<body style='margin:0;background:#f00'>\
        <iframe style='border:0;display:block;width:200px;height:100px' srcdoc='<body style=&quot;margin:0;background:#0f0&quot;>'></iframe>\">\
        </iframe><div style='height:3000px'></div>";
    let site = Site::new("nested-wheel", &[("one.html", frames)]);
    let mut t = Bench::new(1.0);
    t.open(&site.url("one.html"));
    let end = Instant::now() + Duration::from_secs(20);
    while t.color(50.0, 50.0, 1.0) != 0x00_ff00 {
        assert!(Instant::now() < end, "the nested frame is not there");
        std::thread::sleep(Duration::from_millis(5));
        t.b.scroll_to(0.0, Instant::now());
        t.frame();
        t.draw();
    }
    t.b.pointer_moved(50.0, HEIGHT + 50.0);
    std::thread::sleep(Duration::from_millis(300));
    t.settle();
    t.b.scroll_pixels(0.0, 40.0, Instant::now());
    t.until("the page", |b| b.scroll().0 .1 > 0.0);
    std::thread::sleep(Duration::from_millis(300));
    t.settle();
    assert_eq!(t.y(), 40.0, "once");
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
    t.b.select_tab(1, Instant::now());
    t.settle();
    t.until("memory figures", |b| {
        b.tab_memory().iter().all(|m| m.page.dom > 0)
    });
    // It is kept as it is until another thread has compressed it.
    t.until("a compressed picture", |b| b.tab_memory()[0].tiles < 50_000);
    let m = t.b.tab_memory();
    assert_eq!(
        (m[0].tiles, m[0].page.images_decoded, m[0].page.fonts),
        (m[0].tiles, 0, 0)
    );
    assert!((1..50_000).contains(&m[0].tiles), "only a compressed picture is kept");
    assert!(m[1].tiles > 0);
    t.b.select_tab(0, Instant::now());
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
fn smooth_scroll_with_new_layouts_keeps_the_headers_and_script_in_step() {
    let body = "<style>html{scroll-behavior:smooth}</style>\
        <div style='position:sticky;top:0;height:30px;background:red;backdrop-filter:blur(2px)'></div>\
        <div style='isolation:isolate'><div style='position:fixed;top:30px;left:50%;width:100%;\
        transform:translateX(-50%);height:30px;background:lime'></div></div>\
        <div id=space style='height:3000px'></div>\
        <script>window.ended = -1; document.addEventListener('scrollend', () => ended = scrollY);\
        onscroll = () => document.getElementById('space').style.width = (100 + scrollY / 10) + 'px'</script>";
    let site = Site::new("smooth-headers", &[("one.html", body)]);
    let mut t = Bench::new(1.0);
    t.open(&site.url("one.html"));
    assert_eq!(t.eval("scrollTo(0,700); scrollY"), "0");
    t.settle();
    assert_eq!(t.y(), 700.0);
    assert_eq!(t.eval("[scrollY, ended].join(',')"), "700,700");
    assert_eq!(t.color(10.0, 15.0, 1.0), 0xff0000);
    assert_eq!(t.color(10.0, 45.0, 1.0), 0x00ff00);

    // On the way back there is no layout change to refresh the sticky rows.
    t.eval("onscroll = null; scrollTo(0,0)");
    t.until("first visible step back", |b| b.scroll().0 .1 < 650.0);
    assert_eq!(t.color(10.0, 15.0, 1.0), 0xff0000);
    assert_eq!(t.color(10.0, 45.0, 1.0), 0x00ff00);
    t.settle();
    assert_eq!(t.eval("[scrollY, ended].join(',')"), "0,0");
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
fn sticky_boxes_follow_while_the_page_is_busy() {
    // One that moves in the window, one below something else, which cannot.
    let body = "<div style='height:100px'></div><div style='height:2000px;width:100px;float:left'>\
        <div style='position:sticky;top:10px;height:50px;background:#ff0000'></div></div>\
        <div style='height:2000px;width:100px;float:left;margin-left:20px;position:relative'>\
        <div style='position:sticky;top:10px;height:50px;background:#0000ff'></div>\
        <div style='position:absolute;top:300px;height:50px;width:100px;background:#00ff00'></div></div>\
        <button id=b onclick='let t=Date.now();while(Date.now()-t<1500);document.title=\"done\"'\
        style='position:absolute;left:400px;top:0;width:100px;height:300px'>x</button>";
    let site = Site::new("busy", &[("one.html", body)]);
    let mut t = Bench::new(1.0);
    t.open(&site.url("one.html"));
    t.click(450.0, HEIGHT + 100.0);
    // The page has the click by then.
    std::thread::sleep(Duration::from_millis(300));
    for y in [40, 95, 140, 180] {
        t.b.scroll_to(y as f32, Instant::now());
        t.frame();
        let top = 100u32.saturating_sub(y).max(10) as f32;
        for (at, red) in [(top - 2.0, false), (top + 1.0, true), (top + 48.0, true), (top + 52.0, false)] {
            assert_eq!(t.color(50.0, at, 1.0) == 0xff0000, red, "{at} at {y}");
        }
        assert_ne!(t.b.title(), "done", "the page was busy all the time");
    }
    t.until("the page goes on", |b| b.title() == "done");
    // The other one is right as well when the page has had its say, below what covers it.
    for y in [180, 420, 380, 700] {
        t.b.scroll_to(y as f32, Instant::now());
        t.settle();
        let green = 400.0 - y as f32;
        for at in [12.0f32, 30.0, 58.0] {
            let want = if at >= green && at < green + 50.0 { 0x00ff00 } else { 0x0000ff };
            assert_eq!(t.color(170.0, at, 1.0), want, "{at} at {y}");
        }
    }
}

#[test]
fn sticky_boxes_are_there_once_while_scrolling() {
    // A side box in a tall column, over several rows of tiles, and heads.
    let sections: String = (0..20)
        .map(|_| "<div style='height:400px'><p style='position:sticky;top:0;margin:0;height:20px;background:#0000ff'></p></div>")
        .collect();
    let body = format!(
        "<!doctype html><body style='margin:0'><div style='height:300px'></div>\
         <div style='position:relative'><div style='position:absolute;height:8000px;width:100px'>\
         <div style='position:sticky;top:30px;height:200px;background:#ff0000'></div></div>\
         <div style='margin-left:200px'>{sections}</div></div>",
    );
    let site = Site::new("sticky", &[("one.html", &body)]);
    let mut t = Bench::new(1.0);
    t.open(&site.url("one.html"));
    // Where runs of a color start in a column of the page.
    let runs = |t: &Bench, x: f32, color: u32| -> Vec<(u32, u32)> {
        let mut all: Vec<(u32, u32)> = Vec::new();
        for y in 0..310 {
            if t.color(x, y as f32 + 0.5, 1.0) == color {
                match all.last_mut() {
                    Some(r) if r.0 + r.1 == y => r.1 += 1,
                    _ => all.push((y, 1)),
                }
            }
        }
        all
    };
    for y in [0u32, 200, 290, 900, 2000, 2100, 7000, 500, 0] {
        t.b.scroll_to(y as f32, Instant::now());
        t.frame();
        assert!(runs(&t, 50.0, 0xff0000).len() <= 1, "at {y}");
        t.settle();
        let top = 300u32.saturating_sub(y).max(30);
        let want = (top, 200.min(310 - top));
        assert_eq!(runs(&t, 50.0, 0xff0000), [want], "at {y}");
        // The head of the section at the top, and maybe the next one.
        let heads = runs(&t, 300.0, 0x0000ff);
        if y >= 300 {
            let next = 400 - (y - 300) % 400;
            let mut want = vec![(0, 20.min(next)), (next, 20.min(310 - next.min(310)))];
            want.retain(|r| r.1 > 0);
            assert_eq!(heads, want, "at {y}");
        }
    }
    // While it moves there is never a second box.
    for i in 0..120 {
        t.b.scroll_to((i * 23) as f32, Instant::now());
        t.frame();
        let n = runs(&t, 50.0, 0xff0000).len();
        assert!(n <= 1, "{n} boxes in frame {i}");
        std::thread::sleep(Duration::from_millis(4));
    }
    t.settle();
    assert_eq!(runs(&t, 50.0, 0xff0000), [(30, 200)]);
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
        b.next_wakeup(Instant::now()).is_none_or(|t| t > Instant::now() + Duration::from_secs(5))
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

// ----- pages with scripts, from a local server -----

/// Serves the pages, whatever the query. `/echo` shows the request.
fn serve(pages: &'static [(&'static str, &'static str)]) -> String {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let origin = format!("http://{}", listener.local_addr().unwrap());
    std::thread::spawn(move || {
        for mut s in listener.incoming().flatten() {
            std::thread::spawn(move || {
                let mut buf = vec![0; 65536];
                let mut n = 0;
                let text = loop {
                    let got = s.read(&mut buf[n..]).unwrap_or(0);
                    n += got;
                    let text = String::from_utf8_lossy(&buf[..n]).into_owned();
                    let length = text.to_lowercase().split_once("content-length: ").and_then(|(_, r)| {
                        r.split("\r\n").next()?.parse::<usize>().ok()
                    });
                    let body = text.split_once("\r\n\r\n").map(|(_, b)| b.len());
                    if got == 0 || body.is_some_and(|b| b >= length.unwrap_or(0)) {
                        break text;
                    }
                };
                let path = text.split_whitespace().nth(1).unwrap_or("/");
                let page = pages.iter().find(|p| p.0 == path.split('?').next().unwrap_or(path));
                let body = match page {
                    Some((_, body)) => format!("<!doctype html><title>{path}</title><body style='margin:0;font:20px sans-serif'>{body}"),
                    None => {
                        let last = text.lines().last().unwrap_or("");
                        format!("<!doctype html><title>echo</title><p id=p>path={path} body={last}")
                    }
                };
                let _ = write!(s, "HTTP/1.1 200 OK\r\nContent-Type: text/html; charset=utf-8\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len());
            });
        }
    });
    origin
}

impl Bench {
    /// The value of a script.
    fn eval(&mut self, js: &str) -> String {
        self.b.eval(js);
        let start = Instant::now();
        loop {
            if let Some(v) = self.b.take_evaluated() {
                return v.unwrap();
            }
            assert!(start.elapsed() < Duration::from_secs(20), "waiting for {js}");
            let _ = self.wake.recv_timeout(Duration::from_millis(5));
            self.frame();
        }
    }

    /// Waits until the page shows a text.
    fn shows(&mut self, text: &str) {
        let start = Instant::now();
        loop {
            self.b.ask_contains(text);
            let asked = Instant::now();
            while asked.elapsed() < Duration::from_millis(100) {
                let _ = self.wake.recv_timeout(Duration::from_millis(5));
                self.frame();
                match self.b.take_contains() {
                    Some(true) => return,
                    Some(false) => break,
                    None => {}
                }
            }
            if start.elapsed() > Duration::from_secs(20) {
                let url = self.b.url().to_owned();
                panic!("waiting for the text {text}: {url} shows {}", self.eval("document.body.textContent"));
            }
        }
    }

    fn click_on(&mut self, selector: &str) {
        let at = self.eval(&format!(
            "(r => r.x + r.width / 2 + ' ' + (r.y + r.height / 2))(document.querySelector('{selector}').getBoundingClientRect())"
        ));
        let (x, y) = at.split_once(' ').unwrap();
        self.click(x.parse().unwrap(), y.parse::<f32>().unwrap() + HEIGHT);
    }

    fn write(&mut self, text: &str) {
        for c in text.chars() {
            let key = lean_window::input::Key::Text(c.into());
            self.b.key(&key, Mods::default(), Instant::now());
            self.b.key_up(&key, Mods::default());
        }
    }
}

#[test]
fn a_page_lives() {
    let origin = serve(&[
        ("/", "<style>#h{height:40px;background:#0000ff} #h:hover{background:#ff0000}</style><div id=h></div>\
            <button id=b>+</button> <span id=n>none</span><p><input id=i> <span id=m></span></p><p id=t>tick 0</p>\
            <form action=/echo><input name=q id=q value='a b'><input type=checkbox name=c checked></form><a id=l href=/two>two</a>\
            <script>let n=0,k=0;b.onclick=()=>document.getElementById('n').textContent='count '+(++n);\
            i.oninput=()=>m.textContent='mirror '+i.value;setInterval(()=>t.textContent='tick '+(++k),60)</script>"),
        ("/two", "<p>second</p><script>history.pushState(1,'','/two?x');onpopstate=e=>document.body.append('state '+e.state)</script>"),
    ]);
    let mut t = Bench::new(1.0);
    t.b.navigate(&origin, Instant::now());
    t.until("loaded", Browser::complete);
    t.shows("tick 3");
    assert_eq!(t.color(300.0, 20.0, 1.0), 0x0000ff);
    t.b.pointer_moved(300.0, HEIGHT + 20.0);
    let start = Instant::now();
    while t.color(300.0, 20.0, 1.0) != 0xff0000 {
        assert!(start.elapsed() < Duration::from_secs(20), "hover style");
        let _ = t.wake.recv_timeout(Duration::from_millis(5));
        t.frame();
    }
    t.click_on("#b");
    t.click_on("#b");
    t.shows("count 2");
    t.click_on("#i");
    t.write("hey");
    t.key("Backspace");
    t.shows("mirror he");

    t.click_on("#l");
    t.until("second page", |b| b.url().ends_with("/two?x"));
    t.shows("second");
    t.b.traverse(-1, Instant::now());
    t.shows("state null");
    assert!(t.b.url().ends_with("/two"));
    t.b.traverse(-1, Instant::now());
    t.shows("tick 1");

    t.click_on("#q");
    t.key("End");
    t.write("&c");
    t.key("Enter");
    t.shows("path=/echo?q=a+b%26c&c=on");
}

#[test]
fn unchanged_tiles_are_kept() {
    let origin = serve(&[(
        "/",
        "<div style='height:300px;background:linear-gradient(red,blue)'></div><div style='height:300px'><p id=p>0</p></div>\
         <script>window.f=()=>p.textContent++</script>",
    )]);
    let mut t = Bench::new(1.0);
    t.open(&origin);
    let (before, sum) = (t.b.tile_usage().2, t.pixels.iter().map(|p| u64::from(*p)).sum::<u64>());
    t.eval("f()");
    t.settle();
    assert_eq!(t.b.tile_usage().2, before);
    assert_ne!(sum, t.pixels.iter().map(|p| u64::from(*p)).sum::<u64>(), "the number has changed");
    assert_eq!(t.color(10.0, 1.0, 1.0) >> 16, 0xfe);
}

/// What a script draws on a canvas is painted again, and nothing else is.
#[test]
fn canvases_are_painted_as_they_change() {
    let origin = serve(&[(
        "/",
        "<canvas id=c width=600 height=100 style='display:block'></canvas><div style='height:600px;background:linear-gradient(red,blue)'></div>\
         <canvas id=d width=40 height=40 style='position:fixed;right:0;top:200px'></canvas>\
         <script>const g=c.getContext('2d'),h=d.getContext('2d');let n=0,stop=1;\
         const f=(x,color)=>{g.fillStyle=color;g.fillRect(x,0,50,100)};f(0,'#ff0000');\
         const step=()=>{f(300,++n%2?'#00ff00':'#0000ff');h.fillStyle='#00ffff';h.fillRect(0,0,40,40);if(n<stop)requestAnimationFrame(step)}</script>",
    )]);
    let mut t = Bench::new(1.0);
    t.open(&origin);
    assert_eq!((t.color(10.0, 10.0, 1.0), t.color(310.0, 10.0, 1.0)), (0xff0000, 0xffffff));
    t.eval("step()");
    t.settle();
    assert_eq!((t.color(10.0, 10.0, 1.0), t.color(310.0, 10.0, 1.0)), (0xff0000, 0x00ff00));
    assert_eq!(t.color(590.0, 210.0, 1.0), 0x00ffff);
    // Every frame shows a whole state.
    t.eval("stop=40;step()");
    let start = Instant::now();
    let mut seen = std::collections::HashSet::new();
    while start.elapsed() < Duration::from_millis(500) {
        let _ = t.wake.recv_timeout(Duration::from_millis(5));
        t.frame();
        let color = t.color(310.0, 10.0, 1.0);
        assert_eq!(color, t.color(340.0, 90.0, 1.0));
        assert_eq!(t.color(590.0, 210.0, 1.0), 0x00ffff);
        seen.insert(color);
    }
    assert_eq!(seen.len(), 2, "{seen:x?}");
    t.settle();
    assert_eq!(t.color(310.0, 10.0, 1.0), 0x0000ff);
}

/// The picture of a box that sticks is moved by whole pixels, so it looks the
/// same everywhere: also at the end of a page whose height is not whole.
#[test]
fn a_stuck_box_looks_the_same_everywhere() {
    let origin = serve(&[(
        "/",
        "<div style='height:100.4px'></div><div style='position:sticky;top:10px;width:200px;height:100px;background:#fff;border:1px solid #888'>\
         <svg width='40' height='40' style='display:block;margin:3.3px'><circle cx='20' cy='20' r='17'/></svg>sticks <u>here</u></div><div style='height:3000.3px'></div>",
    )]);
    for scale in [1.0, 2.0] {
        let mut t = Bench::new(scale);
        t.open(&origin);
        let mut looks = Vec::new();
        for y in [300.0, 1003.0, 9000.0] {
            t.b.scroll_to(y, Instant::now());
            t.settle();
            let row = t.size.0 as usize;
            let from = (HEIGHT * scale) as usize * row;
            looks.push(t.pixels[from..from + (150.0 * scale) as usize * row].to_vec());
        }
        assert!(looks[0].iter().any(|p| p & 0xff_ffff == 0), "nothing is drawn");
        assert!(looks.iter().all(|l| *l == looks[0]), "at {scale}");
    }
}

/// A row of boxes that sticks: a canvas, one that is hovered, a late picture, a
/// frame and a field to type in.
fn stuck_row() -> Bench {
    let origin = serve(&[
        ("/", "<div style='height:200px'></div>\
            <style>#s{position:sticky;top:0;display:flex;height:60px;background:#fff}#s>*{width:60px;height:60px;flex:none;border:0;padding:0;display:block}\
            #h{background:#0000ff}#h:hover{background:#00ff00}#t{font:40px monospace;outline:0;background:#ffff00;caret-color:#ff0000}</style>\
            <div id=s><canvas id=c width=60 height=60></canvas><div id=h></div><img id=i><iframe id=f src=/frame></iframe><input id=t></div>\
            <div style='height:3000px'></div>\
            <script>const g=c.getContext('2d');window.fill=v=>{g.fillStyle=v;g.fillRect(0,0,60,60)};fill('#ff0000')</script>"),
        ("/frame", "<style>body{background:#ff0000}</style>frame"),
    ]);
    let mut t = Bench::new(1.0);
    t.open(&format!("{origin}/"));
    t
}

#[test]
fn what_is_in_a_stuck_box_changes_without_a_new_layout() {
    for (y, top) in [(0.0, 200.0), (1000.0, 0.0)] {
        let mut t = stuck_row();
        t.b.scroll_to(y, Instant::now());
        t.settle();
        let is = move |x: f32, color: u32| move |t: &Bench| t.color(x, top + 30.0, 1.0) == color;
        wait_until(&mut t, "the canvas is there", is(30.0, 0xff0000));
        for (js, color) in [("fill('#00ff00')", 0x00ff00), ("fill('#0000ff')", 0x0000ff)] {
            t.eval(&format!("{js};1"));
            wait_until(&mut t, js, is(30.0, color));
        }
        wait_until(&mut t, "no pointer", is(90.0, 0x0000ff));
        t.b.pointer_moved(90.0, HEIGHT + top + 30.0);
        wait_until(&mut t, "the pointer is over it", is(90.0, 0x00ff00));
        t.b.pointer_moved(90.0, HEIGHT + top + 130.0);
        wait_until(&mut t, "the pointer has left", is(90.0, 0x0000ff));
        t.eval("setTimeout(()=>i.src=\"data:image/svg+xml,<svg xmlns='http://www.w3.org/2000/svg' width='60' height='60'><rect width='60' height='60' fill='lime'/></svg>\",200);1");
        wait_until(&mut t, "the late picture", is(150.0, 0x00ff00));
        wait_until(&mut t, "the frame is there", is(210.0, 0xff0000));
        t.click(270.0, HEIGHT + top + 30.0);
        t.write("M");
        let dark = |t: &Bench| (240..270).any(|x| t.color(x as f32 + 0.5, top + 30.0, 1.0) & 0xffff00 == 0);
        wait_until(&mut t, "a letter", dark);
    }
}

#[test]
fn the_caret_and_a_frame_in_a_stuck_box() {
    let mut t = stuck_row();
    t.b.scroll_to(1000.0, Instant::now());
    t.settle();
    t.click(270.0, HEIGHT + 30.0);
    wait_until(&mut t, "the caret is there", |t| (240..246).any(|x| t.color(x as f32 + 0.5, 30.0, 1.0) == 0xff0000));
    t.eval("f.contentDocument.body.style.background='#00ff00';1");
    wait_until(&mut t, "the frame has changed", |t| t.color(210.0, 30.0, 1.0) == 0x00ff00);
}

/// Drawing only what has changed gives the pixels of a whole frame, which
/// [`Bench::draw`] checks each time.
#[test]
fn parts_of_frames_are_right_whatever_happens() {
    let origin = serve(&[("/", "<style>@keyframes r{to{transform:rotate(1turn)}}@keyframes o{50%{opacity:.2}}\
        #a{animation:r 1s linear infinite;width:80px;height:80px;background:linear-gradient(red,blue);margin:120px}\
        #b{animation:o .4s infinite;width:90px;height:30px;background:#0a0;position:fixed;right:30px;top:60px}\
        #s{position:sticky;top:0;background:#fffc;height:40px}p{height:300px;background:linear-gradient(90deg,#fea,#aef)}</style>\
        <div id=b></div><div id=a></div><div id=s>sticks <input id=t><select id=c><option>one<option>two<option>three</select></div>\
        <canvas id=k width=200 height=80></canvas><div id=m style='width:2000px'></div><p>1<p>2<p>3<p>4<p>5<p>6<p>7<p>8\
        <script>const g=k.getContext('2d');let n=0;setInterval(()=>{g.fillStyle='hsl('+(n+=40)+',90%,50%)';g.fillRect(n%200,0,30,80)},50)</script>")]);
    let mut t = Bench::new(1.0);
    t.b.navigate(&origin, Instant::now());
    t.until("loaded", Browser::complete);
    let mut x = 9u32;
    let mut random = |below: u32| {
        (x ^= x << 13, x ^= x >> 17, x ^= x << 5);
        x % below
    };
    let sizes = [(SIZE, 1.0), ((500, 700), 1.0), ((900, 640), 2.0), ((801, 333), 1.25)];
    for _ in 0..500 {
        let now = Instant::now();
        let at = (random(600) as f32, random(400) as f32);
        match random(24) {
            0..6 => t.b.scroll_pixels(0.0, random(400) as f32 - 180.0, now),
            6 => t.b.scroll_to(random(3000) as f32, now),
            7 => t.b.scroll_pixels(random(300) as f32 - 100.0, 0.0, now),
            8..11 => t.b.pointer_moved(at.0, at.1),
            11 => t.click(at.0, at.1),
            12 => t.write("a"),
            13 => {
                let (size, scale) = sizes[random(4) as usize];
                t.size = size;
                t.b.resize(size, scale, now);
            }
            14 => t.b.eval(["m.textContent+='x '", "a.hidden=!a.hidden", "k.style.opacity=.5", "document.body.style.background=n%80?'#eee':'#fff'"][random(4) as usize]),
            _ => {}
        }
        let _ = t.wake.recv_timeout(Duration::from_millis(4));
        t.frame();
    }
    assert!(t.compared > 100, "only {} of {} frames", t.compared, t.draws);
}

/// Frames in 1.2 s that are handed over, and those that are drawn. One that is
/// not handed over would look like what is on screen.
fn handed_over(body: &str) -> (usize, usize) {
    let origin = serve(Box::leak(Box::new([("/", &*String::leak(body.into()))])));
    let mut t = Bench::new(1.0);
    t.b.navigate(&origin, Instant::now());
    t.until("loaded", Browser::complete);
    let rest = Instant::now();
    while rest.elapsed() < Duration::from_millis(700) {
        let _ = t.wake.recv_timeout(Duration::from_millis(5));
        t.frame();
    }
    let (w, size) = (t.size.0 as usize, t.pixels.len());
    let (mut shown, mut whole) = (vec![0; size], vec![0; size]);
    t.b.draw_on(&mut shown, w, 0, Instant::now());
    // That of what `shown` shows, as the next frame sees it.
    let mut age = 1;
    let (mut handed, mut drawn, mut same) = (0, 0, 0);
    let start = Instant::now();
    while start.elapsed() < Duration::from_millis(1200) {
        let _ = t.wake.recv_timeout(Duration::from_millis(5));
        let now = Instant::now();
        t.b.update(now);
        if !t.b.needs_frame() {
            continue;
        }
        drawn += 1;
        if t.b.draw_if_new(now, || Ok::<_, ()>((&mut shown[..], w, age))).unwrap() {
            handed += 1;
            age = 1;
        }
        // The page can change something in between.
        let changed = t.b.draw_on(&mut whole, w, 0, now);
        handed += usize::from(changed);
        if !changed {
            same += 1;
            assert!(shown == whole, "frame {drawn} is not what is on screen");
        }
        age += 1;
    }
    assert!(same + handed >= drawn, "{same} compared");
    (handed, drawn)
}

#[test]
fn only_frames_that_look_different_are_handed_over() {
    const TURN: &str = "<style>@keyframes r{to{transform:rotate(1turn)}}div{width:80px;height:20px;background:red;margin:100px}</style>";
    // 1.2 s have 6 steps, and one more can begin before.
    let (steps, drawn) = handed_over(&format!("{TURN}<div style='animation:r 1.6s steps(8) infinite'></div>"));
    assert!((3..=8).contains(&steps), "{steps} of {drawn}");
    // As a control, one that never stands still.
    let (smooth, _) = handed_over(&format!("{TURN}<div style='animation:r 1.6s linear infinite'></div>"));
    assert!(smooth > 15, "{smooth}");
    let (canvas, _) = handed_over("<canvas id=c></canvas><script>let g=c.getContext('2d'),n=0;setInterval(()=>{g.fillStyle='#ff000'+n++%9;g.fillRect(n%100,0,1,1)},20)</script>");
    assert!(canvas > 15, "{canvas}");
    // Out of view.
    let (away, drawn) = handed_over(&format!("{TURN}<p style='height:3000px'></p><div style='animation:r 1s linear infinite'></div>"));
    assert_eq!(away, 0, "of {drawn}");
    // The page is laid out again, but nothing of it can be seen.
    let tick = |what: &str, body: &str| format!("<body style='margin:0'>{body}<script>let n=0;setInterval(()=>{{n++;{what}}},20)</script>");
    let canvas = "<canvas id=c></canvas><script>g=c.getContext('2d')</script>";
    for body in [
        tick("g.fillStyle='red';g.fillRect(0,0,99,99)", canvas),
        tick("g.fillStyle='red';g.fillRect(0,0,99,99)", &format!("<div style='position:fixed;top:0'>{canvas}</div>")),
        tick("p.textContent=n", "<div style='height:3000px'></div><p id=p>x</p>"),
        tick("p.textContent=n", "<p id=p>x</p><div style='position:absolute;inset:0;background:#0f0'></div>"),
        tick("p.style.width=n%50+'px'", "<p id=p style='opacity:0;height:20px'></p>"),
    ] {
        let (timer, drawn) = handed_over(&body);
        assert_eq!(timer, 0, "of {drawn}: {body}");
        assert!(drawn > 5, "{drawn}: {body}");
    }
}

/// Shows a page for a while, looks at each frame, and returns how many there
/// were.
fn frames_of(t: &mut Bench, time: Duration, mut seen: impl FnMut(&Bench)) -> usize {
    let (start, mut frames) = (Instant::now(), 0);
    while start.elapsed() < time {
        let _ = t.wake.recv_timeout(Duration::from_millis(5));
        t.b.update(Instant::now());
        if t.b.needs_frame() {
            frames += 1;
            let mut p = std::mem::take(&mut t.pixels);
            t.b.draw(&mut p, Instant::now());
            t.pixels = p;
            seen(t);
        }
    }
    frames
}

/// A script that measures has the page laid out in a state that it does not
/// leave it in. Nobody sees that.
#[test]
fn what_a_script_measures_is_not_shown() {
    const BOX: &str = "<body style='margin:0'><p id=p style='position:relative;margin:0;width:50px;height:50px;background:#f00'></p><b id=b>x</b>";
    // The number shows that there are frames.
    const MEASURE: &str = "function m(){p.style.left='200px';p.offsetLeft;p.style.left='0';b.textContent=n++}let n=0;";
    let frame = |script: &str| format!("{BOX}<script>{MEASURE}{script}</script>");
    let inner = frame("setInterval(m,20)").replace('\'', "&#39;");
    for (name, body) in [
        ("timer", frame("setInterval(m,20)")),
        ("slow timer", frame("setInterval(()=>{m();p.style.left='200px';p.offsetLeft;const e=performance.now()+30;while(performance.now()<e);p.style.left='0'},40)")),
        ("one after another", frame("const c=new MessageChannel;c.port1.onmessage=()=>{m();c.port2.postMessage(0)};c.port2.postMessage(0)")),
        ("frames", frame("(function f(){m();requestAnimationFrame(f)})()")),
        ("a promise", frame("setInterval(()=>{p.style.left='200px';p.offsetLeft;Promise.resolve().then(()=>{p.style.left='0';b.textContent=n++})},20)")),
        ("in a frame", format!("<body style='margin:0'><iframe style='border:0;width:400px;height:200px' srcdoc='{inner}'></iframe>")),
    ] {
        let origin = serve(Box::leak(Box::new([("/", &*String::leak(body))])));
        let mut t = Bench::new(1.0);
        t.b.navigate(&origin, Instant::now());
        t.until("loaded", |b| b.complete());
        let (mut between, mut there, first) = (0, 0, t.b.layout_id());
        let frames = frames_of(&mut t, Duration::from_millis(1200), |t| {
            between += usize::from(t.color(220.0, 20.0, 1.0) == 0xff0000);
            there += usize::from(t.color(20.0, 20.0, 1.0) == 0xff0000);
        });
        println!("{name}: {frames} frames, {between} between, layouts {}", t.b.layout_id() - first);
        assert!(between == 0 && there + 3 > frames, "{name}: {between} of {frames} show what was between, {there} the box");
        assert!(frames > 10, "{name}: {frames}");
    }
}

/// The page scrolls to what a script has just added, and to nothing else.
#[test]
fn a_scroll_waits_for_the_layout_it_belongs_to() {
    let origin = serve(&[("/", "<body style='margin:0'><div id=d style='background:#00f'></div>\
        <script>let n=0;setInterval(()=>{const e=document.createElement('p');e.style='margin:0;height:50px';d.append(e);\
        scrollTo(0,1e9);d.style.color=n++%2?'red':'blue'},20)</script>")]);
    let mut t = Bench::new(1.0);
    t.b.navigate(&origin, Instant::now());
    t.until("scrolled", |b| b.scroll().0 .1 > 100.0);
    let (mut last, mut far) = (0.0, 0);
    let frames = frames_of(&mut t, Duration::from_millis(1000), |t| {
        let y = t.y();
        assert!(y >= last, "{y} after {last}");
        far += usize::from(y > last);
        last = y;
    });
    assert!(far > 10, "{far} of {frames}");
}

/// A hidden page has no frames. What it shows when it is back is whole.
#[test]
fn a_page_comes_back_whole() {
    let origin = serve(&[("/", "<body style='margin:0'><p id=p style='position:relative;margin:0;width:50px;height:50px;background:#f00'></p>\
        <script>let n=0;setInterval(()=>{p.style.left='200px';p.offsetLeft;p.style.left='0';document.title=++n},50)</script>")]);
    let mut t = Bench::new(1.0);
    t.b.navigate(&origin, Instant::now());
    t.until("loaded", |b| b.complete());
    for _ in 0..5 {
        t.b.open_tab("about:blank", false, Instant::now());
        frames_of(&mut t, Duration::from_millis(300), |_| {});
        t.b.close_tab(1, Instant::now());
        let mut between = 0;
        let frames = frames_of(&mut t, Duration::from_millis(300), |t| between += usize::from(t.color(220.0, 20.0, 1.0) == 0xff0000));
        assert!(frames > 0 && between == 0, "{between} of {frames}");
        assert_eq!(t.color(20.0, 20.0, 1.0), 0xff0000);
    }
}

/// Scrolling goes on while a script keeps the page busy.
/// Documents in frames are painted by the window itself. Scrolling one paints
/// only the tiles that it is on.
#[test]
fn frames_scroll_and_change() {
    const INNER: &str = "<body style='margin:0'><div style='height:200px;background:#2040c0'></div><div style='height:2000px;background:#c04020'></div>";
    const PAGE: &str = "<body style='margin:0'><div style='height:300px;background:#00ff00'>x</div>
        <iframe id=f src=/in style='position:absolute;left:300px;top:20px;width:250px;height:250px;border:0'></iframe>";
    let origin = serve(&[("/", PAGE), ("/in", INNER)]);
    let mut t = Bench::new(1.0);
    t.open(&origin);
    let looks = |t: &Bench| [(310.0, 30.0), (310.0, 230.0), (290.0, 30.0)].map(|(x, y)| t.color(x, y, 1.0));
    assert_eq!(looks(&t), [0x2040c0, 0xc04020, 0x00ff00]);
    t.b.pointer_moved(400.0, HEIGHT + 100.0);
    t.settle();
    for _ in 0..30 {
        t.b.scroll_pixels(0.0, 10.0, Instant::now());
        t.frame();
    }
    t.until("scrolling", |b| b.settled());
    let end = Instant::now() + Duration::from_secs(5);
    while looks(&t) != [0xc04020, 0xc04020, 0x00ff00] {
        assert!(Instant::now() < end, "{:x?}", looks(&t));
        t.settle();
    }
    assert_eq!((t.eval("f.contentWindow.scrollY"), t.y()), ("300".into(), 0.0));
    t.eval("f.contentDocument.body.innerHTML = '<div style=\"height:250px;background:#000\">'");
    t.settle();
    assert_eq!(looks(&t), [0, 0, 0x00ff00]);
}

/// The colour of the page is one of its own, so anything else is a scrollbar.
fn wait_until(t: &mut Bench, what: &str, done: impl Fn(&Bench) -> bool) {
    let end = Instant::now() + Duration::from_secs(10);
    while !done(t) {
        assert!(Instant::now() < end, "waiting for: {what}");
        let _ = t.wake.recv_timeout(Duration::from_millis(5));
        t.frame();
    }
}

#[test]
fn scrollbars_fade_and_can_be_dragged() {
    let origin = serve(&[("/", "<body style='margin:0;background:#fff'><div style='height:4000px'>")]);
    let mut t = Bench::new(1.0);
    t.open(&origin);
    let height = SIZE.1 as f32 - HEIGHT;
    let edge = SIZE.0 as f32 - 5.0;
    let there = |t: &Bench| (0..height as u32).any(|y| t.color(edge, y as f32, 1.0) != 0xffffff);
    assert!(!there(&t), "none before anything was scrolled");
    t.b.scroll_pixels(0.0, 40.0, Instant::now());
    t.settle();
    assert!(there(&t));
    // The last frame of it may be too faint to be seen, and is drawn all the same.
    let soon = |at: Instant| at <= Instant::now() + Duration::from_millis(50);
    wait_until(&mut t, "fading", |t| !there(t) && !t.b.needs_frame() && !t.b.next_wakeup(Instant::now()).is_some_and(soon));
    // At rest, nothing is drawn any more, and nobody wants to wake up soon.
    for _ in 0..20 {
        std::thread::sleep(Duration::from_millis(5));
        t.b.update(Instant::now());
        assert!(!t.b.needs_frame());
    }
    let now = Instant::now();
    assert!(t.b.next_wakeup(now).is_none_or(|at| at > now + Duration::from_millis(50)));

    // A press where one was is for the page.
    t.click(edge, HEIGHT + height - 5.0);
    t.settle();
    assert_eq!(t.y(), 40.0);
    // Dragged to the end, also when the pointer leaves the bar.
    t.b.scroll_pixels(0.0, -40.0, Instant::now());
    t.settle();
    t.b.pointer_moved(edge, HEIGHT + 10.0);
    t.b.pointer_pressed(Mods::default(), Instant::now());
    t.b.pointer_moved(100.0, HEIGHT + height * 2.0);
    t.settle();
    assert_eq!(t.y(), 4000.0 - height);
    t.b.pointer_moved(100.0, HEIGHT + 10.0);
    t.settle();
    assert_eq!(t.y(), 0.0);
    t.b.pointer_released(false, Instant::now());
    // Beside the thumb it goes on by a page.
    t.b.pointer_moved(edge, HEIGHT + height - 20.0);
    t.b.pointer_pressed(Mods::default(), Instant::now());
    t.b.pointer_released(false, Instant::now());
    t.settle();
    assert_eq!(t.y(), height * 0.875);
}

/// The same for a box and for a frame, whose bars are drawn by the window.
#[test]
fn scrollbars_inside_the_page() {
    const PAGE: &str = "<body style='margin:0;background:#fff' onmousedown='n++'><script>n=0</script>
        <div id=b style='position:absolute;left:0;top:0;width:200px;height:200px;overflow:auto'><div style='height:1000px'></div></div>
        <iframe id=f src=/in style='position:absolute;left:300px;top:0;width:200px;height:200px;border:0'></iframe>";
    let origin = serve(&[("/", PAGE), ("/in", "<body style='margin:0;background:#fff'><div style='height:1000px'>")]);
    let mut t = Bench::new(1.0);
    t.open(&origin);
    for (right, read) in [(200.0, "b.scrollTop"), (500.0, "f.contentWindow.scrollY")] {
        let there = |t: &Bench| t.color(right - 5.0, 20.0, 1.0) != 0xffffff;
        t.b.pointer_moved(right - 100.0, HEIGHT + 100.0);
        t.settle();
        assert!(!there(&t));
        t.b.scroll_pixels(0.0, 5.0, Instant::now());
        wait_until(&mut t, "the bar", there);
        wait_until(&mut t, "fading", |t| !there(t));
        t.b.scroll_pixels(0.0, -5.0, Instant::now());
        wait_until(&mut t, "the bar again", there);
        t.b.pointer_moved(right - 5.0, HEIGHT + 10.0);
        t.b.pointer_pressed(Mods::default(), Instant::now());
        t.b.pointer_moved(right - 5.0, HEIGHT + 190.0);
        t.settle();
        assert_eq!(t.eval(read), "800", "{read}");
        t.b.pointer_released(false, Instant::now());
        t.b.pointer_moved(right - 100.0, HEIGHT + 100.0);
        assert_eq!(t.eval("n"), "0", "script does not see it");
        wait_until(&mut t, "fading at the end", |t| t.color(right - 5.0, 180.0, 1.0) == 0xffffff);
        t.settle();
    }
}

/// Text from an input method, in a field, in a frame and in the address.
#[test]
fn text_is_composed() {
    const FIELD: &str = "<body style='margin:0'><input id=i value=ab style='position:absolute;left:0;top:0;width:200px;height:30px'>
        <script>l=[];for (const t of ['compositionstart','compositionupdate','compositionend','beforeinput','input'])
        i.addEventListener(t, e => l.push(t.slice(0, 1) + t.slice(-3) + ':' + e.data + (e.isComposing ? '*' : '')))</script>";
    const FRAMED: &str = "<body style='margin:0'><iframe id=f src=/ style='border:0;width:300px;height:100px'></iframe>";
    let origin = serve(&[("/", FIELD), ("/framed", FRAMED)]);
    let mut t = Bench::new(1.0);
    for (path, window) in [("/", "window"), ("/framed", "f.contentWindow")] {
        t.open(&format!("{origin}{path}"));
        t.click(150.0, HEIGHT + 15.0);
        t.settle();
        assert!(t.b.takes_text());
        let now = Instant::now();
        t.b.compose("n", None, now);
        t.b.compose("ni", Some(1), now);
        t.settle();
        assert_eq!(t.eval(&format!("{window}.i.value")), "abni");
        // As the system does it: the text goes, and comes back for good.
        t.b.compose("", None, now);
        t.b.composed("\u{4f60}", now);
        t.settle();
        assert_eq!(t.eval(&format!("{window}.i.value")), "ab\u{4f60}");
        assert_eq!(
            t.eval(&format!("{window}.l.splice(0).join(' ')")),
            "cart: bput:n* cate:n iput:n* bput:ni* cate:ni iput:ni* bput:\u{4f60}* cate:\u{4f60} iput:\u{4f60}* cend:\u{4f60}"
        );
        // Given up, and without anything seen before.
        t.b.compose("x", None, now);
        t.b.compose("", None, now);
        t.settle();
        t.b.composed("!", now);
        t.settle();
        assert_eq!(t.eval(&format!("{window}.i.value")), "ab\u{4f60}!");
        assert!(t.eval(&format!("{window}.l.join(' ')")).ends_with("cend: bput:! iput:!"));
    }
    t.b.key(&lean_window::input::Key::Text("l".into()), Mods { meta: cfg!(target_os = "macos"), ctrl: !cfg!(target_os = "macos"), ..Mods::default() }, Instant::now());
    let now = Instant::now();
    t.b.compose("ha", None, now);
    t.b.compose("hao", None, now);
    t.b.composed("\u{597d}", now);
    assert_eq!(t.b.address(), "\u{597d}");
}

#[test]
fn a_busy_page_scrolls() {
    let origin = serve(&[(
        "/",
        "<div style='height:9000px;background:#00ff00'>x</div><script>onwheel=()=>{};\
         setInterval(()=>{const e=performance.now()+200;while(performance.now()<e);},10)</script>",
    )]);
    let mut t = Bench::new(1.0);
    t.b.navigate(&origin, Instant::now());
    t.until("loaded", Browser::complete);
    let mut times = Vec::new();
    for i in 1..60 {
        let start = Instant::now();
        t.b.scroll_pixels(0.0, 10.0, start);
        t.frame();
        times.push(start.elapsed());
        assert_eq!(t.y(), i as f32 * 10.0);
        std::thread::sleep(Duration::from_millis(5));
    }
    // The machine may be busy with other tests.
    times.sort();
    assert!(times[45] < Duration::from_millis(60), "{times:?}");
    // Leaving does not wait for the script either.
    let start = Instant::now();
    t.open("about:blank");
    assert!(start.elapsed() < Duration::from_secs(2));
}

#[test]
fn the_wheel_can_be_taken() {
    let origin = serve(&[(
        "/",
        "<div style='height:9000px'>x</div><script>let on=true;window.n=0;\
         addEventListener('wheel',e=>{n+=e.deltaY;if(on)e.preventDefault()},{passive:false});window.off=()=>on=false</script>",
    )]);
    let mut t = Bench::new(1.0);
    t.open(&origin);
    t.b.pointer_moved(100.0, HEIGHT + 100.0);
    t.b.scroll_pixels(0.0, 50.0, Instant::now());
    t.settle();
    assert_eq!((t.y(), t.eval("n").as_str()), (0.0, "50"));
    t.eval("off()");
    t.b.scroll_pixels(0.0, 50.0, Instant::now());
    t.settle();
    assert_eq!(t.y(), 50.0);
}

#[test]
fn hidden_pages_freeze() {
    let origin = serve(&[("/", "<p id=p>0</p><script>let n=0;setInterval(()=>p.textContent=++n,20)</script>"), ("/x", "x")]);
    let (tx, wake) = channel();
    let options = Options { freeze_after: Duration::from_millis(300), ..Options::default() };
    let waker = Arc::new(move || {
        let _ = tx.send(());
    });
    let b = Browser::new(options, SIZE, 1.0, waker);
    let mut t = Bench::of(b, SIZE, wake);
    t.b.navigate(&origin, Instant::now());
    t.shows("5");
    t.b.open_tab(&format!("{origin}/x"), false, Instant::now());
    t.settle();
    std::thread::sleep(Duration::from_millis(1500));
    t.b.select_tab(0, Instant::now());
    let n: f32 = t.eval("n").parse().unwrap();
    assert!(n < 60.0, "{n}");
    t.shows(&(n + 7.0).to_string());
}

/// Any sequence of input is survived, and the page still answers.
#[test]
fn random_input() {
    let origin = serve(&[(
        "/",
        "<input id=i value=abc><select id=s><option>1<option>2<option disabled>3</select><textarea>x\ny</textarea>\
         <a href='#e'>e</a> <a href='/?2'>next</a><button onclick='document.body.append(\"more \")'>b</button>\
         <label><input type=checkbox>l</label><form action=/><input name=q><button>go</button></form><p style='height:900px'>p<p id=e>e\
         <script>addEventListener('keydown',e=>{if(e.key=='x')e.preventDefault()});setInterval(()=>document.title=Date.now(),30);\
         addEventListener('wheel',e=>{if(e.deltaX>5)e.preventDefault()},{passive:false})</script>",
    )]);
    let mut t = Bench::new(1.0);
    t.b.navigate(&origin, Instant::now());
    let mut seed = 0x9e37_79b9_7f4a_7c15u64;
    let mut next = move |n: u64| {
        seed ^= seed << 13;
        seed ^= seed >> 7;
        seed ^= seed << 17;
        seed % n
    };
    let keys = [
        "Enter", "Tab", "shift+Tab", "a", "x", "Left", "Down", "Up", "Space", "PageDown", "Home", "Backspace", "Escape", "alt+Left",
        "alt+Right", "F5", "cmd+a", "cmd+l", "End", "F12",
    ];
    for _ in 0..1200 {
        let now = Instant::now();
        let mods = Mods { shift: next(4) == 0, ..Mods::default() };
        match next(12) {
            0..=2 => t.b.pointer_moved(next(620) as f32 - 10.0, next(420) as f32 - 10.0),
            // Below the toolbar, so that no tab is closed.
            3 | 4 => {
                t.b.pointer_moved(next(600) as f32, HEIGHT + next(300) as f32);
                t.b.pointer_pressed(mods, now);
            }
            5 | 6 => t.b.pointer_released(next(9) == 0, now),
            7 => t.b.secondary(next(2) == 0, mods, now),
            8 => t.b.scroll_pixels(next(12) as f32, next(300) as f32 - 100.0, now),
            9 => match next(6) {
                0 => {
                    t.size = (300 + next(400) as u32, 200 + next(300) as u32);
                    t.pixels = vec![0; (t.size.0 * t.size.1) as usize];
                    t.b.resize(t.size, 1.0, now);
                }
                1 => t.b.select_tab(next(3) as usize, now),
                2 => t.b.pointer_left(),
                3 => t.b.middle_pressed(now),
                _ => t.b.scroll_lines(0.0, next(5) as f32 - 2.0, now),
            },
            _ => t.key(keys[next(keys.len() as u64) as usize]),
        }
        if next(4) == 0 {
            let _ = t.wake.recv_timeout(Duration::from_millis(2));
            t.frame();
        }
    }
    t.b.open_tab(&origin, false, Instant::now());
    t.until("a page", Browser::complete);
    assert_eq!(t.eval("1+1"), "2");
}

/// `127.0.0.1` and `localhost` are different sites, on the same server.
#[test]
fn strict_cookies_stay_behind_on_links_from_other_sites() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let (tx, seen) = channel();
    std::thread::spawn(move || {
        for mut stream in listener.incoming().flatten() {
            let (mut head, mut chunk) = (Vec::new(), [0u8; 2048]);
            while !head.windows(4).any(|w| w == b"\r\n\r\n") {
                match stream.read(&mut chunk) {
                    Ok(n) if n > 0 => head.extend_from_slice(&chunk[..n]),
                    _ => break,
                }
            }
            let head = String::from_utf8_lossy(&head).to_ascii_lowercase();
            let path = head.split(' ').nth(1).unwrap_or("").to_owned();
            let cookie = head.lines().find_map(|l| l.strip_prefix("cookie: ")).unwrap_or("-").to_owned();
            let _ = tx.send((path.clone(), cookie));
            let extra = if path == "/set" {
                "Set-Cookie: strict=1; SameSite=Strict\r\nSet-Cookie: lax=1; SameSite=Lax\r\n"
            } else {
                "Cache-Control: no-store\r\n"
            };
            let link = |to: &str, more: &str| {
                format!("<a href=http://localhost:{port}/{to} {more} style='display:block;height:100px'>{to}</a>")
            };
            let body = format!(
                "<!doctype html><title>{path}</title><body style='margin:0'>{}{}<div style='height:100px' onclick=\"location='http://localhost:{port}/script'\">s</div>",
                link("link", ""), link("tab", "target=_blank")
            );
            let _ = write!(
                stream,
                "HTTP/1.1 200 OK\r\nContent-Type: text/html\r\n{extra}Content-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            );
        }
    });
    let mut t = Bench::new(1.0);
    // The icon of the tab is asked for after its page, whenever it comes.
    let last = || seen.try_iter().filter(|(path, _)| path != "/favicon.ico").last().unwrap();
    let (all, lax) = ("strict=1; lax=1".to_owned(), "lax=1".to_owned());
    t.open(&format!("http://localhost:{port}/set"));
    t.open(&format!("http://localhost:{port}/link"));
    assert_eq!(last(), ("/link".into(), all.clone()), "typed");
    let start = format!("http://127.0.0.1:{port}/start");
    for (path, y) in [("/link", 50.0), ("/script", 250.0), ("/tab", 150.0)] {
        t.open(&start);
        t.click(20.0, HEIGHT + y);
        if path == "/tab" {
            t.until("the tab", |b| b.tab_count().0 == 2);
            t.b.select_tab(1, Instant::now());
        }
        t.until(path, |b| b.title() == path);
        t.settle();
        assert_eq!(last(), (path.into(), lax.clone()));
    }
    t.b.close_tab(1, Instant::now());
    // Going back to it is not asking for it, loading it again is.
    t.open(&start);
    t.click(20.0, HEIGHT + 50.0);
    t.until("the link", |b| b.title() == "/link");
    t.settle();
    for (step, title) in [(-1, "/start"), (1, "/link")] {
        t.b.traverse(step, Instant::now());
        t.until(title, |b| b.title() == title);
        t.settle();
    }
    assert_eq!(last(), ("/link".into(), lax));
    t.b.reload(false, Instant::now());
    t.settle();
    assert_eq!(last(), ("/link".into(), all.clone()));
    // Scripts share the cookies with the network.
    assert_eq!(t.eval("document.cookie"), all);
    t.eval("document.cookie = 'js=1'");
    t.open(&format!("http://localhost:{port}/sent"));
    assert_eq!(last(), ("/sent".into(), format!("{all}; js=1")));
    t.open(&start);
    assert_eq!(t.eval("document.cookie"), "", "another site");
}

/// A page of coloured rows of 100 px, so that every place has a known colour.
fn striped(extra: &str) -> String {
    let rows: String = (0..120)
        .map(|i| format!("<div style='height:100px;background:#0000{:02x}'></div>", i + 100))
        .collect();
    format!("<!doctype html><body style='margin:0'>{rows}{extra}")
}

#[test]
fn scrolled_rows_are_painted_after_many_small_updates() {
    // Every update leaves the page tiles as they are, painted or not.
    let page = striped(
        "<div style='position:fixed;top:0;left:0;width:100px;height:30px;background:#ff0000'><p id=p>0</p></div>\
         <script>window.f=()=>p.textContent++</script>",
    );
    let site = Site::new("updates", &[("one.html", &page)]);
    let mut t = Bench::new(1.0);
    t.open(&site.url("one.html"));
    for _ in 0..10 {
        t.eval("f()");
        t.settle();
    }
    for y in [1000.0, 5000.0, 9000.0] {
        t.b.scroll_to(y, Instant::now());
        t.settle();
        assert_eq!(t.color(300.0, 150.0, 1.0), (y as u32 / 100 + 1 + 100), "at {y}");
    }
    // Fixed boxes are back after the tab was hidden.
    t.b.open_tab(&site.url("one.html"), false, Instant::now());
    t.settle();
    t.b.select_tab(0, Instant::now());
    t.settle();
    assert_eq!(t.color(90.0, 10.0, 1.0), 0xff0000);
    assert_eq!(t.color(300.0, 150.0, 1.0), 191);
}

#[test]
fn no_blank_tiles_under_a_busy_script() {
    let page = striped("<script>0</script>");
    let site = Site::new("blank", &[("one.html", &page)]);
    let mut t = Bench::new(1.0);
    t.open(&site.url("one.html"));
    // Let the page record ahead, then block it.
    std::thread::sleep(Duration::from_millis(100));
    t.b.eval("const e=performance.now()+600;while(performance.now()<e);");
    std::thread::sleep(Duration::from_millis(30));
    let start = Instant::now();
    let mut y = 0;
    while start.elapsed() < Duration::from_millis(400) {
        // 1500 px/s, half of what is recorded ahead.
        y = (start.elapsed().as_millis() * 3 / 2) as u32;
        t.b.scroll_to(y as f32, Instant::now());
        t.frame();
        let row = (y + 310) / 100;
        assert_eq!(t.color(300.0, 310.0, 1.0), row + 100, "at {y}");
        std::thread::sleep(Duration::from_millis(12));
    }
    assert!(y > 400);
    assert!(t.b.take_evaluated().is_none(), "the script has blocked the page all the time");
    t.settle();
}

#[test]
fn the_old_state_stays_until_the_new_one_is_painted() {
    let site = Site::new("stale", &[("one.html", "<div id=d style='height:9000px;background:#00ff00'></div><script>0</script>")]);
    let mut t = Bench::new(1.0);
    t.open(&site.url("one.html"));
    t.b.eval("let n=0;setInterval(()=>d.style.background=++n%2?'#0000ff':'#00ff00',1)");
    let mut seen = [0; 2];
    for i in 0..200 {
        t.b.scroll_to((i * 20) as f32, Instant::now());
        // What has come into the window was never painted, so it may be empty
        // for as long as that takes. What was there before may not, in any frame.
        let start = Instant::now();
        loop {
            t.frame();
            for y in [5.0, 200.0, 290.0] {
                match t.color(300.0, y, 1.0) {
                    0x00ff00 => seen[0] += 1,
                    0x0000ff => seen[1] += 1,
                    other => panic!("{other:06x} at frame {i}, y {y}"),
                }
            }
            if t.color(300.0, 310.0, 1.0) != 0xffffff {
                break;
            }
            assert!(start.elapsed() < Duration::from_secs(20), "nothing is painted at frame {i}");
            let _ = t.wake.recv_timeout(Duration::from_millis(5));
        }
        std::thread::sleep(Duration::from_millis(4));
    }
    assert!(seen[0] > 0 && seen[1] > 0, "{seen:?}");
}

#[test]
fn many_sizes_in_a_row_end_with_the_last() {
    let site = Site::new("sizes", &[("one.html", "<div style='width:50%;height:100px;background:#ff0000'></div>")]);
    let mut t = Bench::new(1.0);
    t.open(&site.url("one.html"));
    for i in 0..60 {
        t.size = (600 - 5 * i, 400 - 2 * i);
        t.pixels = vec![0; (t.size.0 * t.size.1) as usize];
        t.b.resize(t.size, 1.0, Instant::now());
        t.frame();
        assert!(t.b.next_wakeup(Instant::now()).is_some());
        std::thread::sleep(Duration::from_millis(3));
    }
    t.settle();
    assert_eq!(t.color(148.0, 50.0, 1.0), 0xff0000);
    assert_eq!(t.color(156.0, 50.0, 1.0), 0xffffff);
}

#[test]
fn browsing_data_needs_selection_and_confirmation() {
    let (url, log) = keeping_server();
    let took = || std::mem::take(&mut *log.lock().unwrap());
    let mut w = Bench::new(1.0);
    w.open(&url);
    took();
    let keys = if cfg!(target_os = "macos") { "cmd+shift+Backspace" } else { "ctrl+shift+Backspace" };
    w.key(keys);
    assert!(w.b.menu().is_some());
    w.key(keys);
    assert!(w.b.choose_menu("Cancel", Instant::now()));
    w.open(&url);
    assert_eq!(took(), [], "nothing is gone yet");
    w.key(keys);
    for label in [
        "Last hour",
        "All time",
        "Cookies and site data",
        "Cached images",
        "Delete data",
    ] {
        assert!(w.b.choose_menu(label, Instant::now()), "{label}");
    }
    assert_eq!(w.b.window_title(), "kept");
    // It is deleted on another thread.
    std::thread::sleep(Duration::from_millis(300));
    w.open(&url);
    assert_eq!(took().first(), Some(&("/".to_owned(), false)));
}

/// Counts what arrives. Everything may be kept for an hour.
fn keeping_server() -> (String, Arc<std::sync::Mutex<Vec<(String, bool)>>>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let log = Arc::new(std::sync::Mutex::new(Vec::new()));
    let seen = log.clone();
    std::thread::spawn(move || {
        for mut stream in listener.incoming().flatten() {
            let (mut head, mut chunk) = (Vec::new(), [0; 2048]);
            while !head.windows(4).any(|w| w == b"\r\n\r\n") {
                match stream.read(&mut chunk) {
                    Ok(n) if n > 0 => head.extend_from_slice(&chunk[..n]),
                    _ => break,
                }
            }
            let head = String::from_utf8_lossy(&head).into_owned();
            let path = head.split(' ').nth(1).unwrap_or("").to_owned();
            let (mime, body) = match path.as_str() {
                "/s.css" => ("text/css", "body { color: red }"),
                _ => ("text/html", "<!doctype html><title>kept</title><link rel=stylesheet href=/s.css><p>x"),
            };
            seen.lock().unwrap().push((path, head.to_ascii_lowercase().contains("cookie: a=1")));
            let _ = write!(
                stream,
                "HTTP/1.1 200 OK\r\nContent-Type: {mime}\r\nCache-Control: max-age=3600\r\nSet-Cookie: a=1; Max-Age=1000\r\n\
                 Content-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            );
        }
    });
    (url, log)
}

#[test]
fn a_profile_outlives_the_browser() {
    let (url, log) = keeping_server();
    let dir = std::env::temp_dir().join(format!("lean_window-profile-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let bench = |keep: bool| {
        // Else nothing from this machine goes to the disk.
        let options = ProfileOptions { cache_private_networks: true, on_locked: OnLocked::Fail, ..ProfileOptions::default() };
        // It is free again once the last page of the old browser is gone.
        let free = || (0..500).find_map(|_| {
            let opened = Profile::open_with(&dir, options.clone()).ok();
            opened.or_else(|| { std::thread::sleep(Duration::from_millis(10)); None })
        });
        let profile = keep.then(|| free().unwrap());
        Bench::with(Options { profile, ..Options::default() }, 1.0)
    };
    // Not the icon of the tab, which is asked for after the page.
    let took = || {
        let mut all = std::mem::take(&mut *log.lock().unwrap());
        all.retain(|(path, _)| path != "/favicon.ico");
        all
    };
    let both = |cookie| vec![("/".to_owned(), cookie), ("/s.css".to_owned(), true)];

    let mut w = bench(true);
    w.open(&url);
    assert_eq!(took(), both(false));
    drop(w);

    let mut w = bench(true);
    w.open(&url);
    assert_eq!(took(), [], "all from the disk");
    w.b.reload(false, Instant::now());
    w.settle();
    assert_eq!(took(), both(true)[..1], "reloading asks for the document, with the cookie of the last run");
    w.b.reload(true, Instant::now());
    w.settle();
    assert_eq!(took(), both(true), "a hard reload goes past the cache");
    drop(w);

    // Without a profile nothing is known, and nothing is kept.
    for _ in 0..2 {
        let mut w = bench(false);
        w.open(&url);
        assert_eq!(took(), both(false));
    }
    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn a_page_does_not_lead_to_this_machine() {
    let (url, log) = keeping_server();
    let mut t = Bench::new(1.0);
    // Such a page counts as public.
    t.open(&format!("data:text/html,<body style=margin:0><a href={url}/ style=display:block;height:200px>x</a>"));
    t.click(50.0, HEIGHT + 100.0);
    t.settle();
    assert_eq!((t.b.title(), t.b.url()), ("Cannot open page", &*format!("{url}/")));
    t.b.reload(false, Instant::now());
    t.settle();
    assert_eq!(t.b.title(), "Cannot open page", "loading it again is no way around");
    assert!(log.lock().unwrap().is_empty());
    t.open(&url);
    assert_eq!(t.b.title(), "kept", "the user may type it");
}

const TALL: &str = "<div style='height:700px;background:#2040c0'></div><input type=checkbox id=c><select id=s><option>1<option>2</select>\
                    <div style='height:2000px;background:#c04020'></div><script>let n=1</script>";

fn states(b: &Browser) -> Vec<&'static str> {
    b.tab_memory().iter().map(|t| t.state.name()).collect()
}

#[test]
fn tabs_come_back_from_every_state() {
    let origin = serve(&[("/", TALL), ("/x", "x"), ("/before", "before")]);
    let mut t = Bench::new(1.0);
    t.open(&format!("{origin}/before"));
    t.open(&origin);
    t.eval("n=7");
    t.b.scroll_to(600.0, Instant::now());
    t.settle();
    assert_eq!((t.color(10.0, 10.0, 1.0), t.color(10.0, 300.0, 1.0)), (0x2040c0, 0xc04020));
    let looks = t.pixels.clone();
    t.b.open_tab(&format!("{origin}/x"), false, Instant::now());
    t.settle();
    assert_eq!(states(&t.b), ["hidden", "active"]);

    for (state, n) in [(TabState::Hidden, "7"), (TabState::Frozen, "7"), (TabState::Discarded, "1")] {
        t.b.retire(state);
        t.until(state.name(), |b| states(b)[0] == state.name());
        t.b.select_tab(0, Instant::now());
        // The first frame shows it already, though no page has answered yet.
        t.pixels.fill(0);
        t.draw();
        t.b.frame_done(Instant::now(), Instant::now(), Duration::from_millis(16));
        let from = (HEIGHT as u32 * t.size.0) as usize;
        assert!(t.pixels[from..] == looks[from..], "{state:?}");
        t.settle();
        assert!(t.pixels[from..] == looks[from..], "{state:?} afterwards");
        assert_eq!((states(&t.b)[0], t.y()), ("active", 600.0));
        assert_eq!(t.eval("n"), n);
        t.b.select_tab(1, Instant::now());
        t.settle();
    }
    t.b.select_tab(0, Instant::now());
    t.settle();
    t.b.traverse(-1, Instant::now());
    t.settle();
    assert!(t.b.url().ends_with("/before"));
}

/// Who comes back at once finds the tab as it was, not a white one.
#[test]
fn a_tab_left_for_a_moment_is_there_at_once() {
    let origin = serve(&[("/", TALL), ("/x", "x")]);
    let mut t = Bench::new(2.0);
    t.open(&origin);
    let looks = t.pixels.clone();
    t.b.open_tab(&format!("{origin}/x"), false, Instant::now());
    t.settle();
    let from = (HEIGHT as u32 * 2 * t.size.0) as usize;
    for i in 0..20 {
        t.b.select_tab(0, Instant::now());
        t.pixels.fill(0);
        t.draw();
        assert!(t.pixels[from..] == looks[from..], "{i}");
        if i % 3 == 0 {
            t.settle();
        }
        t.b.select_tab(1, Instant::now());
        if i % 2 == 0 {
            t.frame();
        }
    }
}

#[test]
fn what_the_user_chose_survives_a_discarded_tab() {
    let origin = serve(&[("/", TALL), ("/x", "x")]);
    let mut t = Bench::new(1.0);
    t.open(&origin);
    t.b.scroll_to(500.0, Instant::now());
    t.settle();
    t.click(10.0, HEIGHT + 210.0);
    t.settle();
    assert_eq!(t.eval("c.checked"), "true");
    t.b.open_tab(&format!("{origin}/x"), false, Instant::now());
    t.settle();
    t.b.retire(TabState::Discarded);
    t.until("discarded", |b| states(b)[0] == "discarded");
    t.b.select_tab(0, Instant::now());
    t.settle();
    assert_eq!((t.eval("c.checked").as_str(), t.eval("s.value").as_str()), ("true", "1"));
    assert_eq!(t.y(), 500.0);
}

#[test]
fn typed_text_and_posted_forms_keep_their_tabs() {
    let origin = serve(&[
        ("/", "<input id=i style='position:absolute;left:0;top:0;width:200px;height:30px'>"),
        ("/form", "<form method=post action=/answer><button style='position:absolute;left:0;top:0;width:200px;height:30px'>go</button></form>"),
        ("/answer", "answer"),
        ("/x", "x"),
    ]);
    let mut t = Bench::new(1.0);
    t.open(&origin);
    t.click(20.0, HEIGHT + 10.0);
    t.settle();
    t.key("a");
    t.settle();
    t.b.open_tab(&format!("{origin}/form"), false, Instant::now());
    t.settle();
    t.click(20.0, HEIGHT + 10.0);
    t.until("the answer", |b| b.url().ends_with("/answer"));
    t.b.open_tab(&format!("{origin}/x"), false, Instant::now());
    t.settle();
    t.b.retire(TabState::Discarded);
    t.b.retire(TabState::Frozen);
    t.until("the answer is frozen", |b| states(b)[1] == "frozen");
    t.b.retire(TabState::Discarded);
    t.settle();
    std::thread::sleep(Duration::from_millis(50));
    t.settle();
    assert_eq!(states(&t.b), ["hidden", "frozen", "active"]);
}

#[test]
fn a_budget_takes_the_oldest_tabs_first() {
    let origin = serve(&[("/", TALL), ("/x", "x")]);
    // Less than any process needs, so every step is taken.
    let options = Options { memory_budget: Some(1 << 20), system_pressure: false, ..Options::default() };
    let mut t = Bench::with(options, 1.0);
    t.open(&origin);
    for _ in 0..2 {
        t.b.open_tab(&format!("{origin}/x"), false, Instant::now());
        t.settle();
    }
    t.b.select_tab(0, Instant::now());
    t.b.select_tab(1, Instant::now());
    // Tab 3 was left first, then tab 1.
    t.until("frozen", |b| states(b) == ["hidden", "active", "frozen"]);
    t.until("both frozen", |b| states(b) == ["frozen", "active", "frozen"]);
    t.until("discarded", |b| states(b) == ["frozen", "active", "discarded"]);
    t.until("both discarded", |b| states(b) == ["discarded", "active", "discarded"]);
    t.shows("x");
}

/// The process may end right after `close`, so what pages send last has to be
/// under way by then, and arrive if the server is quick.
#[test]
fn closing_leaves_time_for_last_words() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}/", listener.local_addr().unwrap());
    let log = Arc::new(std::sync::Mutex::new(Vec::new()));
    let seen = log.clone();
    std::thread::spawn(move || {
        for mut stream in listener.incoming().flatten() {
            let mut chunk = [0; 4096];
            let n = stream.read(&mut chunk).unwrap_or(0);
            let path = String::from_utf8_lossy(&chunk[..n]).split(' ').nth(1).unwrap_or("").to_owned();
            let body = match path.as_str() {
                "/" => "<!doctype html><title>x</title><script>addEventListener('pagehide', () => navigator.sendBeacon('/bye'));\
                        addEventListener('click', () => { for (;;); })</script>",
                _ => "",
            };
            std::thread::sleep(Duration::from_millis(30));
            seen.lock().unwrap().push(path);
            let _ = write!(stream, "HTTP/1.1 200 OK\r\nContent-Type: text/html\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len());
        }
    });
    for busy in [false, true] {
        let mut t = Bench::new(1.0);
        t.open(&url);
        if busy {
            t.click(20.0, HEIGHT + 50.0);
            std::thread::sleep(Duration::from_millis(50));
        }
        log.lock().unwrap().clear();
        let started = Instant::now();
        t.b.close();
        assert!(started.elapsed() < Duration::from_millis(1000), "{:?}", started.elapsed());
        assert_eq!(*log.lock().unwrap(), ["/bye"], "busy: {busy}");
    }
}

/// However often the loop wakes, the page moves once per frame. Without
/// frames, as in a window that nobody sees, it arrives all the same and wakes
/// the loop only now and then.
#[test]
fn a_page_moves_once_per_frame() {
    let mut t = Bench::new(1.0);
    t.open("data:text/html,<body style='margin:0;height:9000px'>");
    let before = t.b.ticks();
    t.b.scroll_lines(0.0, 100.0, Instant::now());
    let (mut frames, mut wakes) = (0, 0);
    while t.b.moving() {
        for _ in 0..20 {
            t.b.update(Instant::now());
            wakes += 1;
        }
        let now = Instant::now();
        assert!(t.b.next_wakeup(now).is_none_or(|at| at > now + Duration::from_millis(20)) || !t.b.moving());
        t.draw();
        t.b.frame_done(now, Instant::now(), Duration::from_millis(16));
        assert!(t.b.next_wakeup(now).is_some_and(|at| at <= now) || !t.b.moving(), "the next frame is due");
        frames += 1;
        std::thread::sleep(Duration::from_millis(8));
        assert!(frames < 1000);
    }
    let ticks = t.b.ticks() - before;
    assert!(ticks <= frames + 1 && wakes >= 20 * ticks - 20, "{ticks} in {frames} frames, {wakes} wakes");
    assert!(t.y() > 1000.0);

    let before = t.b.ticks();
    t.b.scroll_lines(0.0, -1000.0, Instant::now());
    let (start, mut wakes) = (Instant::now(), 0);
    while t.b.moving() {
        t.b.update(Instant::now());
        wakes += 1;
        let now = Instant::now();
        let at = t.b.next_wakeup(now).unwrap();
        std::thread::sleep(at.saturating_duration_since(now));
        assert!(start.elapsed() < Duration::from_secs(20));
    }
    assert!(wakes < 100 && t.b.ticks() - before < 60, "{wakes} wakes");
    assert_eq!(t.y(), 0.0);
}

/// Nobody else knows that a page has a use for these keys.
#[test]
fn access_keys_reach_a_page_without_scripts() {
    let mut t = Bench::new(1.0);
    t.open("data:text/html,<body style='height:5000px'><a href='%23there' accesskey=s>x</a>");
    t.key("ctrl+alt+s");
    t.until("the link", |b| b.url().ends_with("#there"));
}

/// Serves pages, counts the requests, and answers `/slow` late.
fn serve_slowly(pages: &'static [(&'static str, &'static str)]) -> (String, Arc<std::sync::atomic::AtomicUsize>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let origin = format!("http://{}", listener.local_addr().unwrap());
    let count = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let seen = count.clone();
    std::thread::spawn(move || {
        for mut s in listener.incoming().flatten() {
            let seen = seen.clone();
            std::thread::spawn(move || {
                let mut buf = vec![0; 65536];
                let n = s.read(&mut buf).unwrap_or(0);
                let text = String::from_utf8_lossy(&buf[..n]).into_owned();
                let path = text.split_whitespace().nth(1).unwrap_or("/");
                let Some((_, body)) = pages.iter().find(|p| p.0 == path) else { return };
                seen.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                if path == "/slow" {
                    std::thread::sleep(Duration::from_millis(3000));
                }
                let body = format!("<!doctype html><title>{path}</title><body style='margin:0'>{body}");
                let _ = write!(s, "HTTP/1.1 200 OK\r\nContent-Type: text/html\r\nCache-Control: no-store\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len());
            });
        }
    });
    (origin, count)
}

impl Bench {
    /// The same until there is this title, or for much longer than it takes.
    fn watch_until(&mut self, title: &str) -> Vec<String> {
        let (start, mut out) = (Instant::now(), Vec::new());
        while start.elapsed() < Duration::from_secs(20) && self.b.title() != title {
            out.extend(self.watch(Duration::from_millis(20)));
        }
        out.push(self.b.title().to_owned());
        out.dedup();
        out
    }

    /// Runs for a while. Returns the titles that were seen, one after another.
    fn watch(&mut self, time: Duration) -> Vec<String> {
        let start = Instant::now();
        let mut out: Vec<String> = Vec::new();
        while start.elapsed() < time {
            let _ = self.wake.recv_timeout(Duration::from_millis(5));
            self.frame();
            if out.last().is_none_or(|l| l != self.b.title()) {
                out.push(self.b.title().to_owned());
            }
        }
        out
    }
}

/// Two pages that lead to each other at once: both are seen, and the network
/// has its rest.
#[test]
fn pages_that_refresh_each_other_have_a_limit() {
    let (origin, count) = serve_slowly(&[
        ("/a", "<meta http-equiv=refresh content='0;url=/b'>a"),
        ("/b", "<meta http-equiv=refresh content='0;url=/a'>b"),
        ("/c", "<p>c"),
    ]);
    let requests = || count.swap(0, std::sync::atomic::Ordering::SeqCst);
    let mut t = Bench::with(Options { freeze_after: Duration::from_millis(1500), ..Options::default() }, 1.0);
    t.b.navigate(&format!("{origin}/a"), Instant::now());
    let seen = t.watch(Duration::from_secs(3));
    let all = requests();
    assert!((8..16).contains(&all), "{all} requests, {seen:?}");
    assert!(seen.len() >= 8 && seen.iter().any(|s| s == "/a") && seen.iter().any(|s| s == "/b"), "{seen:?}");
    // In the background it comes to an end, until someone looks again.
    t.b.open_tab(&format!("{origin}/c"), false, Instant::now());
    t.watch(Duration::from_secs(4));
    requests();
    t.watch(Duration::from_secs(3));
    assert_eq!(requests(), 0);
    t.until("rest", |b| b.tab_memory()[0].state != TabState::Hidden);
    t.b.select_tab(0, Instant::now());
    assert!(t.watch(Duration::from_secs(3)).len() > 1);
}

/// The page that is left does not hold back who leaves it.
#[test]
fn a_page_does_not_stop_the_user_from_leaving() {
    let (origin, _) = serve_slowly(&[
        ("/slow", "<p>slow"),
        ("/other", "<p>other"),
        ("/refresh", "<a href=/slow style='display:block;height:50px'>x</a><meta http-equiv=refresh content='2;url=/other'>"),
        ("/script", "<script>setTimeout(() => location = '/other', 2000)</script>"),
        ("/again", "<script>setTimeout(() => location.reload(), 2000)</script>"),
        ("/back", "<script>setTimeout(() => history.back(), 2000)</script>"),
        ("/alone", "<script>setTimeout(() => location = '/slow', 100); setTimeout(() => location = '/other', 600)</script>"),
    ]);
    for page in ["/refresh", "/script", "/again", "/back"] {
        let mut t = Bench::new(1.0);
        t.open(&format!("{origin}/other"));
        t.b.navigate(&format!("{origin}{page}"), Instant::now());
        t.until(page, |b| b.title() == page && !b.loading());
        t.b.navigate(&format!("{origin}/slow"), Instant::now());
        assert_eq!(t.watch_until("/slow"), [page, "/slow"], "{page}");
    }
    // The same for a link.
    let mut t = Bench::new(1.0);
    t.b.navigate(&format!("{origin}/refresh"), Instant::now());
    t.until("the page", |b| b.title() == "/refresh" && b.complete());
    t.click(5.0, HEIGHT + 10.0);
    assert_eq!(t.watch_until("/slow"), ["/refresh", "/slow"]);
    // A page may change its own mind.
    t.b.navigate(&format!("{origin}/alone"), Instant::now());
    t.until("the other page", |b| b.title() == "/other");
}

/// What a page can do about the tabs that come back after a crash.
#[test]
fn saved_tabs_keep_their_limits() {
    let origin = serve(&[
        ("/confined", "<iframe src=link sandbox=allow-popups style='border:0;width:300px;height:200px'></iframe>"),
        ("/free", "<iframe src=link sandbox='allow-popups allow-popups-to-escape-sandbox' style='border:0;width:300px;height:200px'></iframe>"),
        ("/link", "<a href=two target=_blank style='display:block;height:100px'>open</a>"),
        ("/two", LONG),
    ]);
    let mut t = Bench::new(1.0);
    for (page, confined) in [("/confined", true), ("/free", false)] {
        t.open(&format!("{origin}{page}"));
        t.click(20.0, HEIGHT + 20.0);
        t.until("a second tab", |b| b.tab_count().0 == 2);
        t.b.select_tab(1, Instant::now());
        t.until("its page", |b| b.title() == "/two");
        t.settle();
        t.b.scroll_to(700.0, Instant::now());
        t.settle();
        let saved = t.b.saved();
        assert_eq!((saved.tabs.len(), saved.active, saved.tabs[0].led), (2, 1, None));
        let two = &saved.tabs[1];
        if confined {
            // Without its sandbox the page must not come back, whoever clicks.
            assert_eq!((two.url.as_str(), two.title.as_str(), two.led, two.wake), ("", "/two", None, Wake::Asked));
            let mut again = Bench::with(Options { saved: saved.clone(), ..Options::default() }, 1.0);
            again.frame();
            assert_eq!(again.b.tabs_line(), format!("discarded {origin}/confined, *lost "));
            let dark = again.pixels.iter().filter(|p| *p & 0xff_ffff < 0x40_4040).count();
            assert!(dark > 1000, "there is a note: {dark}");
            again.click(300.0, HEIGHT + 100.0);
            again.b.reload(false, Instant::now());
            again.b.traverse(-1, Instant::now());
            assert!(!again.b.loading());
            let two = again.b.saved().tabs.remove(1);
            assert_eq!((two.url.as_str(), two.title.as_str(), two.wake), ("", "/two", Wake::Asked), "it stays as it is");
            // But the tab is as good as any other.
            again.open(&format!("{origin}/two"));
            assert_eq!(again.b.saved().tabs[1].url, format!("{origin}/two"));
        } else {
            assert!(two.led.is_some(), "a page has led to it");
            assert_eq!((saved.active, two.scroll), (1, (0.0, 700.0)));

            // The other window, where nothing is loaded that is not looked at.
            let mut again = Bench::with(Options { saved: saved.clone(), ..Options::default() }, 1.0);
            again.settle();
            assert_eq!((again.b.title().to_owned(), again.y()), ("/two".into(), 700.0));
            assert_eq!(again.b.tab_memory()[0].state, TabState::Discarded);
            assert_eq!(again.b.saved().tabs[1].led, two.led, "that is not forgotten");
        }
        t.b.close_tab(1, Instant::now());
    }

    // One that has to be asked for does not load by itself.
    let mut saved = t.b.saved();
    saved.tabs[0].wake = Wake::Guilty;
    let mut again = Bench::with(Options { saved, ..Options::default() }, 1.0);
    again.frame();
    std::thread::sleep(Duration::from_millis(300));
    again.frame();
    assert!(!again.b.loading() && again.b.address().ends_with("/free"));
    let dark = again.pixels.iter().filter(|p| *p & 0xff_ffff < 0x40_4040).count();
    assert!(dark > 1000, "there is a note: {dark}");
    assert_eq!(again.b.saved().tabs[0].wake, Wake::Guilty);
    again.click(300.0, HEIGHT + 100.0);
    assert!(again.b.loading());
    again.settle();
    assert_eq!(again.b.title(), "/free");
    assert_eq!(again.b.saved().tabs[0].wake, Wake::Shown);
}

/// A page may give itself addresses of megabytes, one after another.
#[test]
fn long_addresses_do_not_hold_the_window() {
    let origin = serve(&[("/", "<p>long</p><script>const text='x'.repeat(1900000),more='y'.repeat(20000000);let n=0;
        const go=()=>{history.replaceState(0,'','?'+(++n)+text);if(n%10===5)try{history.replaceState(0,'','?'+more)}catch{}
        if(n<40)setTimeout(go,1);else document.body.append('ready')};onclick=go</script>")]);
    let mut t = Bench::new(1.0);
    t.b.navigate(&origin, Instant::now());
    t.shows("long");
    t.click_on("p");
    let (start, mut longest) = (Instant::now(), Duration::ZERO);
    while !t.b.url().contains("?40x") {
        assert!(start.elapsed() < Duration::from_secs(60), "{}", &t.b.address()[..60]);
        let _ = t.wake.recv_timeout(Duration::from_millis(5));
        let now = Instant::now();
        t.frame();
        longest = longest.max(now.elapsed());
    }
    assert!(longest < Duration::from_millis(500), "{longest:?}");
    assert_eq!((t.b.address().len(), t.b.url().len() > 1_900_000), (2000, true));

    // What is not shown is not forgotten.
    let long = format!("{origin}/echo?q={}end", "x".repeat(3000));
    t.open(&long);
    assert_eq!(t.b.address(), &long[..2000]);
    let primary = Mods { meta: cfg!(target_os = "macos"), ctrl: !cfg!(target_os = "macos"), ..Mods::default() };
    t.b.key(&lean_window::input::Key::Text("l".into()), primary, Instant::now());
    t.key("Enter");
    t.settle();
    assert!(t.b.url() == long, "{} of {}", t.b.url().len(), long.len());
}

/// Something that turns is moved by the window: the page is not laid out for
/// it, and what is around it, over it and in the way stays right.
#[test]
fn a_spinner_turns_without_the_page() {
    let turn = "@keyframes turn{to{transform:rotate(360deg)}} @keyframes slide{to{transform:translateX(200px)}}";
    let body = format!("<style>{turn} body{{margin:0;background:#fff}}</style>\
        <div style='position:absolute;left:100px;top:100px;width:40px;height:10px;background:#ff0000;animation:turn 1s linear infinite'></div>\
        <div style='position:absolute;left:0;top:200px;width:20px;height:20px;background:#0000ff;animation:slide 1s linear infinite alternate'></div>\
        <div style='position:absolute;left:100px;top:190px;width:20px;height:40px;background:#00ff00'></div>\
        <p style='position:absolute;top:300px'>words</p><div style='height:4000px'></div>\
        <button onclick='document.querySelectorAll(\"div\")[1].remove();document.title=\"gone\"' \
        style='position:absolute;left:300px;top:0;width:60px;height:30px'>x</button>");
    let site = Site::new("spinner", &[("one.html", &body)]);
    let mut t = Bench::new(1.0);
    t.b.navigate(&site.url("one.html"), Instant::now());
    t.until("loaded", Browser::complete);
    // It begins on the page and is taken off it with the next layout.
    let start = Instant::now();
    while start.elapsed() < Duration::from_millis(500) {
        let _ = t.wake.recv_timeout(Duration::from_millis(5));
        t.frame();
    }
    let (layout, mut ends) = (t.b.layout_id(), [0, 0]);
    let start = Instant::now();
    while start.elapsed() < Duration::from_millis(1500) {
        let _ = t.wake.recv_timeout(Duration::from_millis(5));
        t.frame();
        // The middle is always red, the ends are at times.
        assert_eq!(t.color(120.0, 105.0, 1.0), 0xff0000);
        ends[(t.color(120.0, 90.0, 1.0) == 0xff0000) as usize] += 1;
        // What is above the other one stays there.
        assert_eq!(t.color(110.0, 210.0, 1.0), 0x00ff00);
    }
    assert!(ends[0] > 5 && ends[1] > 5, "{ends:?}");
    // What the other one goes below is taken off the page, too, so that neither
    // needs the page to be laid out.
    assert_eq!(t.b.layout_id(), layout);
    t.click(330.0, HEIGHT + 15.0);
    t.until("removed", |b| b.title() == "gone");
    let quiet = Instant::now();
    while quiet.elapsed() < Duration::from_millis(500) {
        let _ = t.wake.recv_timeout(Duration::from_millis(5));
        t.frame();
    }
    let layout = t.b.layout_id();
    let (mut seen, start) = (std::collections::HashSet::new(), Instant::now());
    while start.elapsed() < Duration::from_millis(1000) {
        let _ = t.wake.recv_timeout(Duration::from_millis(5));
        t.frame();
        seen.insert(t.color(105.0, 105.0, 1.0));
    }
    assert_eq!(t.b.layout_id(), layout, "no layout for the one that turns");
    assert!(seen.len() > 1);
    // Out of view nothing happens; back again it still turns, once.
    t.b.scroll_to(2000.0, Instant::now());
    t.until("rest", Browser::settled);
    t.b.scroll_to(60.0, Instant::now());
    t.frame();
    t.until("turns", |b| b.scroll().0 .1 == 60.0);
    let start = Instant::now();
    let mut seen = std::collections::HashSet::new();
    while start.elapsed() < Duration::from_millis(1000) {
        let _ = t.wake.recv_timeout(Duration::from_millis(5));
        t.frame();
        assert_eq!(t.color(120.0, 45.0, 1.0), 0xff0000);
        seen.insert(t.color(105.0, 45.0, 1.0));
    }
    assert!(seen.len() > 1);
}

/// What is animated inside of a box that sticks goes where that is, whether the
/// box has a picture of its own or is painted with the page.
#[test]
fn a_spinner_in_a_stuck_box_goes_with_it() {
    // Moves for a second, and is still under way when it has stopped.
    let moving = "animation:go 100s linear";
    let still = "transform:translateX(60px)";
    let page = |how: &str, over: &str| {
        format!("<style>@keyframes go{{1%,to{{transform:translateX(60px)}}}} body{{margin:0;background:#fff}}</style><div style='height:100px;background:#eeeeee'></div>\
            <div style='position:sticky;top:10px;height:60px;background:#0000ff'><div style='width:30px;height:20px;background:#ff0000;{how}'></div>\
            <p style='position:absolute;margin:0;left:200px;top:5px;width:20px;height:20px;background:#ffff00;{how}'></p></div>{over}\
            <div style='height:3000px;background:linear-gradient(#ffffff,#000000)'></div>")
    };
    let over = "<div style='position:absolute;left:70px;top:0;width:10px;height:3000px;background:#00ff00'></div>";
    // In a box that scrolls itself, by as much as the page.
    let inner = |how: &str| {
        format!("<style>@keyframes go{{1%,to{{transform:translateX(60px)}}}} body{{margin:0;background:#fff}}</style>\
            <div id=o style='position:fixed;left:0;top:0;width:300px;height:200px;overflow:hidden;background:#eeeeee'><div style='height:100px'></div>\
            <div style='position:sticky;top:10px;height:60px;background:#0000ff'><div style='width:30px;height:20px;background:#ff0000;{how}'></div>\
            <p style='position:absolute;margin:0;left:200px;top:5px;width:20px;height:20px;background:#ffff00;{how}'></p></div>\
            <div style='height:3000px;background:linear-gradient(#ffffff,#000000)'></div></div><div style='height:4000px'></div>\
            <script>onscroll=()=>{{o.scrollTop=scrollY}}</script>")
    };
    let mut pages = vec![("a.html", page(moving, "")), ("a-still.html", page(still, "")), ("b.html", page(moving, over)), ("b-still.html", page(still, over))];
    pages.extend([("c.html", inner(moving)), ("c-still.html", inner(still))]);
    // The same without `position: fixed`, which stays on the page.
    let flow = |how: &str| inner(how).replace("position:fixed;left:0;top:0;", "").replace("height:4000px", "height:180px").replace("scrollTop=scrollY", "scrollTop=scrollY*40");
    pages.extend([("d.html", flow(moving)), ("d-still.html", flow(still))]);
    // Something above it that is only in the way where it sticks.
    let lid = |how: &str| flow(how) + "<div style='position:absolute;left:70px;top:22px;width:10px;height:8px;background:#00ff00'></div>";
    pages.extend([("e.html", lid(moving)), ("e-still.html", lid(still))]);
    pages.push(("f.html", lid("animation:to 300ms linear infinite alternate").replace("@keyframes go", "@keyframes to{to{transform:translateX(60px)}} @keyframes go")));
    let files: Vec<(&str, &str)> = pages.iter().map(|(n, p)| (*n, p.as_str())).collect();
    let site = Site::new("stuck-spinner", &files);
    let looks = |name: &str| {
        let mut t = Bench::new(1.0);
        t.open(&site.url(name));
        let start = Instant::now();
        while start.elapsed() < Duration::from_millis(1400) {
            let _ = t.wake.recv_timeout(Duration::from_millis(5));
            t.frame();
        }
        let top = t.size.0 as usize * HEIGHT as usize;
        // Down in steps, far away, and back.
        let small = [0.0, 1.0, 2.0, 3.0, 6.0, 9.0, 2.0, 0.0];
        let places = if name.starts_with(['d', 'e']) { small } else { [0.0, 40.0, 95.0, 130.0, 700.0, 2000.0, 60.0, 0.0] };
        places.map(|y| {
            t.b.scroll_to(y, Instant::now());
            t.settle();
            // Without the bar that fades at the edge.
            let quiet = Instant::now();
            while quiet.elapsed() < Duration::from_millis(60) {
                let _ = t.wake.recv_timeout(Duration::from_millis(5));
                t.frame();
            }
            let w = t.size.0 as usize;
            t.pixels[top..].chunks(w).flat_map(|r| &r[..w - 20]).copied().collect::<Vec<u32>>()
        })
    };
    for name in ["a", "b", "c", "d", "e"] {
        let (got, want) = (looks(&format!("{name}.html")), looks(&format!("{name}-still.html")));
        assert!(want[4].iter().any(|c| c & 0xff_ffff == 0xff0000) && want[4].iter().any(|c| c & 0xff_ffff == 0xffff00), "the box is in view");
        for (i, (got, want)) in got.iter().zip(&want).enumerate() {
            let other = got.iter().zip(want).filter(|(a, b)| a != b).count();
            assert_eq!(other, 0, "{name}, place {i}: {other} pixels are others");
        }
    }
    // It has its own picture while nothing is in its way, and goes below the
    // other one without a new layout.
    let mut t = Bench::new(1.0);
    t.b.navigate(&site.url("f.html"), Instant::now());
    t.until("loaded", Browser::complete);
    let mut seen = std::collections::HashSet::new();
    for y in [3.0, 3.125].into_iter().cycle().take(12) {
        t.b.scroll_to(y, Instant::now());
        let start = Instant::now();
        while start.elapsed() < Duration::from_millis(230) {
            let _ = t.wake.recv_timeout(Duration::from_millis(5));
            t.frame();
            if t.y() == y && start.elapsed() > Duration::from_millis(60) {
                assert_eq!(t.color(75.0, 22.0, 1.0), 0x00ff00, "at {y}");
                seen.insert(t.color(65.0, 22.0, 1.0));
            }
        }
    }
    assert!(seen.contains(&0xff0000) && seen.contains(&0x0000ff), "{seen:x?}");
}

/// A page whose red box is on the right only while a script measures. `rest` comes
/// later.
fn measured(every: &'static str, rest: &'static str, later: Duration) -> String {
    let l = TcpListener::bind("127.0.0.1:0").unwrap();
    let origin = format!("http://{}", l.local_addr().unwrap());
    std::thread::spawn(move || {
        for mut s in l.incoming().flatten() {
            let _ = s.read(&mut [0; 4096]);
            let start = "<!doctype html><title>x</title><body style='margin:0'><div id=p style='position:relative;width:100px;height:50px;background:#f00'>\
                <select id=s style='position:absolute;left:10px;top:10px;width:60px'><option>1<option>2<option>3</select></div>\
                <script>const m=()=>{p.style.left='200px';p.offsetLeft;p.style.left='0'};EVERY</script>".replace("EVERY", every);
            let _ = write!(s, "HTTP/1.1 200 OK\r\nContent-Type: text/html; charset=utf-8\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{start}", start.len() + rest.len());
            let _ = s.flush();
            std::thread::sleep(later);
            let _ = write!(s, "{rest}");
        }
    });
    origin
}

/// The list of a `<select>` is where the page shows the box, not where a script has
/// measured it.
#[test]
fn a_list_opens_where_its_box_is_seen() {
    let mut t = Bench::new(1.0);
    t.b.navigate(&measured("setInterval(m,20)", "<p>x", Duration::ZERO), Instant::now());
    t.until("loaded", |b| b.complete());
    t.click(20.0, 20.0 + HEIGHT);
    let paper = |t: &Bench, x: f32| (60..100).all(|y| t.color(x, y as f32, 1.0) == 0xffffff);
    // The border of the list runs down on the left.
    let listed = |t: &Bench, from: u32| (from..from + 60).any(|x| !paper(t, x as f32));
    let start = Instant::now();
    while !listed(&t, 0) {
        assert!(start.elapsed() < Duration::from_secs(20), "no list");
        let _ = t.wake.recv_timeout(Duration::from_millis(5));
        t.frame();
    }
    let (mut between, mut there) = (0, 0);
    let frames = frames_of(&mut t, Duration::from_millis(800), |t| {
        between += usize::from(listed(t, 205));
        there += usize::from(listed(t, 0));
    });
    assert!(between == 0 && there == frames, "{between} between, {there} there, of {frames}");
}

/// The first picture does not wait until a page that measures all the time is
/// complete, and does not show it in between.
#[test]
fn a_page_that_measures_is_seen_while_it_loads() {
    for every in ["", "m()", "setInterval(m,20)", "setInterval(m,0)", "(function f(){m();requestAnimationFrame(f)})()"] {
        let mut t = Bench::new(1.0);
        t.b.navigate(&measured(every, "<p id=end>x", Duration::from_secs(3)), Instant::now());
        let (mut between, mut early) = (0, 0);
        let start = Instant::now();
        while start.elapsed() < Duration::from_millis(2500) {
            frames_of(&mut t, Duration::from_millis(50), |t| {
                between += usize::from(t.color(290.0, 5.0, 1.0) == 0xff0000);
                early += usize::from(t.color(90.0, 5.0, 1.0) == 0xff0000);
            });
        }
        println!("{every:?}: {between} between, {early} before the end, after {:?}", start.elapsed());
        assert!(between == 0 && early > 0, "{every}: {between} between, {early} before the end");
    }
}

/// A long script has had the page laid out in between. Meanwhile the user scrolls
/// what was there, and what he types arrives after it.
#[test]
fn scrolling_and_typing_under_a_script_that_has_measured() {
    let origin = serve(&[("/", "<body style='margin:0'><p id=p style='position:relative;margin:0;width:50px;height:50px;background:#f00'></p>\
        <input id=i autofocus><div style='height:5000px'></div><script>i.focus({preventScroll:true})</script>")]);
    let mut t = Bench::new(1.0);
    t.b.navigate(&origin, Instant::now());
    t.until("loaded", |b| b.complete());
    t.settle();
    t.click_on("#i");
    t.settle();
    t.b.eval("p.style.left='200px';p.offsetLeft;{const e=performance.now()+800;while(performance.now()<e);}p.style.left='0';'done'");
    std::thread::sleep(Duration::from_millis(50));
    t.write("abc");
    let start = Instant::now();
    while start.elapsed() < Duration::from_millis(500) {
        let y = (start.elapsed().as_millis() / 20) as f32;
        t.b.scroll_to(y, Instant::now());
        t.frame();
        assert_eq!(t.y(), y);
        assert_eq!((t.color(20.0, 2.0, 1.0), t.color(220.0, 2.0, 1.0)), (0xff0000, 0xffffff), "at {y}");
        std::thread::sleep(Duration::from_millis(12));
    }
    assert!(t.b.take_evaluated().is_none(), "the script has not run all the time");
    t.until("the script", |b| b.settled());
    t.settle();
    let _ = t.b.take_evaluated();
    assert_eq!(t.eval("i.value + ' ' + p.offsetLeft"), "abc 0");
    assert_eq!((t.color(20.0, 2.0, 1.0), t.color(220.0, 2.0, 1.0)), (0xff0000, 0xffffff));
}

#[test]
fn a_press_in_the_row_of_the_tabs() {
    let site = Site::new("row", &[("one.html", "one"), ("two.html", "two")]);
    let mut t = Bench::new(1.0);
    t.open(&site.url("one.html"));
    t.b.open_tab(&site.url("two.html"), false, Instant::now());
    t.settle();
    let on = |t: &mut Bench, x: f32, y: f32| {
        t.b.pointer_moved(x, y);
        t.b.is_on_title_row()
    };
    let width = SIZE.0 as f32;
    assert!(!on(&mut t, width - 10.0, 10.0), "the system has a bar of its own");
    t.b.set_title_row(Some((78.0, 0.0)));
    assert!(t.b.needs_frame());
    t.settle();
    assert!(on(&mut t, width - 10.0, 10.0) && on(&mut t, 40.0, 10.0));
    // Neither tabs and their crosses, nor what is below them, moves the window.
    let start = [80.0, 90.0, 290.0, 310.0];
    assert!(start.into_iter().all(|x| !on(&mut t, x, 10.0)));
    assert!(!on(&mut t, width - 10.0, 40.0) && !on(&mut t, width - 10.0, HEIGHT + 10.0) && !on(&mut t, -1.0, 10.0));
    t.click(90.0, 10.0);
    assert_eq!(t.b.title(), "one.html", "the first tab is beside the buttons");
    t.settle();
    // A press on the free place leaves the address, as any other does.
    t.key(if cfg!(target_os = "macos") { "cmd+l" } else { "ctrl+l" });
    assert!(on(&mut t, width - 10.0, 10.0) && t.b.takes_text());
    t.click(width - 10.0, 10.0);
    assert!(!t.b.takes_text() && t.b.tab_count().0 == 2);
    // In full screen there are no buttons, and nothing to move.
    t.b.set_title_row(None);
    assert!(!on(&mut t, width - 10.0, 10.0));
    t.click(10.0, 10.0);
    assert_eq!(t.b.title(), "one.html");
    // There is room to take hold of the window however many tabs there are.
    t.b.set_title_row(Some((78.0, 0.0)));
    for _ in 0..40 {
        t.b.open_tab("about:blank", true, Instant::now());
    }
    assert!(on(&mut t, width - 30.0, 10.0));
}

#[test]
fn settings_filter_keeps_edits_and_clears_without_navigation() {
    let mut t = Bench::new(1.0);
    t.open("about:settings");
    t.key("Tab");
    t.settle();
    assert_eq!(t.eval("document.activeElement.id"), "filter");
    t.eval("document.querySelector('[name=search]').value='https://search.test/?q=%s'");
    for key in ["z", "o", "o", "m"] {
        t.key(key);
    }
    t.settle();
    assert_eq!(t.eval("document.querySelector('select').getBoundingClientRect().width > 0"), "true");
    assert_eq!(t.eval("document.querySelector('[name=search]').getBoundingClientRect().width"), "0");
    t.key("x");
    t.settle();
    t.shows("No settings found");
    t.eval("document.getElementById('clear').click()");
    t.settle();
    assert_eq!(t.eval("document.activeElement.id"), "filter");
    assert_eq!(t.eval("document.getElementById('filter').value"), "");
    assert_eq!(t.eval("document.querySelector('[name=search]').value"), "https://search.test/?q=%s");
    assert_eq!(t.b.url(), "about:settings");
}

#[test]
fn settings_categories_show_only_the_selected_group() {
    let mut t = Bench::new(1.0);
    t.open("about:settings");
    t.eval("document.querySelector('[data-group=privacy]').click()");
    t.settle();
    assert_eq!(t.eval("document.querySelector('[name=filter-add]').getBoundingClientRect().width > 0"), "true");
    assert_eq!(t.eval("document.querySelector('select').getBoundingClientRect().width"), "0");
    t.eval("document.querySelector('[data-group=all]').click()");
    t.settle();
    assert_eq!(t.eval("document.querySelector('select').getBoundingClientRect().width > 0"), "true");
}

#[test]
fn settings_filter_drops_hidden_deletion_before_keyboard_change() {
    let dir = Site::new("filtered-preferences", &[]);
    let profile = Profile::open(&dir.0).unwrap();
    let rules = "translate-always language:de\ntranslate-never site:a.test\n";
    profile.write_own("settings", format!("{}\n{rules}", lean_shell::settings::HEAD).as_bytes()).unwrap();
    let mut t = Bench::with(Options { profile: Some(profile.clone()), ..Options::default() }, 1.0);
    t.open("about:settings");
    t.key("Tab");
    t.eval("document.querySelector('[name=start-page]').focus()");
    t.b.composed("about:newtab", Instant::now());
    t.settle();
    t.eval("document.getElementById('filter').focus()");
    t.eval("document.querySelector('[name=forget-translations]').checked=true");
    let pending = "new FormData(document.getElementById('preferences')).has('forget-translations')";
    assert_eq!(t.eval(pending), "true");
    assert_eq!(t.eval("document.activeElement.id"), "filter");
    for key in ["z", "o", "o", "m"] {
        t.key(key);
    }
    t.settle();
    assert_eq!(t.eval("document.querySelector('[name=forget-translations]').getBoundingClientRect().width"), "0");
    // Never submit a deletion, even when running this test on a broken build.
    assert_eq!(t.eval(pending), "false");
    t.eval("document.querySelector('select').focus()");
    t.key("Down");
    t.key("Down");
    t.settle();
    assert_eq!(t.b.zoom(), 125);
    t.until("applied scale", |b| b.enlarged() == 1.25);
    assert_eq!(t.eval("document.activeElement.name"), "default-zoom");
    t.key("Enter");
    t.settle();
    let saved = String::from_utf8(lean_shell::settings::read(&profile).unwrap()).unwrap();
    for line in rules.lines().chain(["start-page about:newtab", "default-zoom 125"]) {
        assert!(saved.lines().any(|s| s == line), "missing {line}");
    }
}

#[test]
fn settings_filter_cancels_destructive_choices_only_when_hidden() {
    let mut t = Bench::new(1.0);
    t.open("about:settings");
    t.eval("document.querySelector('[name=filter-add]').value='draft'");
    t.eval("document.querySelector('[name=forget-translations]').checked=true");
    t.eval("document.getElementById('filter').focus()");
    for key in ["t", "r", "a", "n", "s"] {
        t.key(key);
    }
    t.settle();
    let checked = "document.querySelector('[name=forget-translations]').checked";
    assert_eq!(t.eval(checked), "true");
    assert_eq!(t.eval("document.querySelector('[name=clear-history]').disabled"), "true");
    t.key("x");
    t.settle();
    t.shows("No settings found");
    t.key("Escape");
    t.settle();
    assert_eq!(t.eval(checked), "false");
    assert_eq!(t.eval("document.querySelector('[name=clear-history]').disabled"), "false");
    t.eval("document.querySelector('[name=forget-translations]').checked=true");
    t.eval("document.querySelector('[data-group=privacy]').focus()");
    t.key("Enter");
    t.settle();
    assert_eq!(t.eval("document.querySelector('[name=filter-add]').value"), "draft");
    assert_eq!(t.eval("document.querySelector('button.danger').disabled"), "true");
    t.eval("document.querySelector('[data-group=all]').click()");
    t.settle();
    assert_eq!(t.eval(checked), "false");
    assert_eq!(t.eval("document.querySelector('button.danger').disabled"), "false");
}

#[test]
fn settings_user_agent_can_be_found_saved_and_reopened() {
    let dir = Site::new("agent-preferences", &[]);
    let profile = Profile::open(&dir.0).unwrap();
    let open = || {
        let mut t = Bench::with(Options { profile: Some(profile.clone()), ..Options::default() }, 1.0);
        t.open("about:settings");
        t
    };
    let mut t = open();
    let value = "document.querySelector('[name=user-agent]').value";
    assert_eq!(t.eval("Array.from(document.querySelectorAll('select[name=user-agent] option'), o => o.value).join()"), "leanium,safari,chrome");
    assert_eq!(t.eval(value), "leanium");
    t.key("Tab");
    for key in ["c", "h", "r", "o", "m", "e"] {
        t.key(key);
    }
    t.settle();
    assert_eq!(t.eval("document.querySelector('[name=user-agent]').getBoundingClientRect().width > 0"), "true");
    assert_eq!(t.eval("document.querySelector('[name=search]').getBoundingClientRect().width"), "0");
    t.eval("document.querySelector('[name=user-agent]').focus()");
    t.key("Down");
    t.key("Down");
    t.settle();
    assert_eq!(t.eval(value), "chrome");
    assert_eq!(t.eval("document.getElementById('restart').textContent.includes('Chrome')"), "true");
    assert_eq!(t.eval("document.getElementById('filter').value"), "chrome");
    let saved = String::from_utf8(lean_shell::settings::read(&profile).unwrap()).unwrap();
    assert!(saved.lines().any(|line| line == "user-agent chrome"));
    drop(t);
    assert_eq!(open().eval(value), "chrome");
}

#[test]
fn settings_apply_in_place_and_survive_reopening_the_profile() {
    let dir = Site::new("automatic-settings", &[]);
    let open = || {
        let profile = Profile::open(&dir.0).unwrap();
        assert_eq!(profile.mode(), lean_net::ProfileMode::ReadWrite);
        let mut t = Bench::with(Options { profile: Some(profile), ..Options::default() }, 1.0);
        t.open("about:settings");
        t
    };
    let mut t = open();
    t.key("Tab");
    t.eval("window.original=document; document.querySelector('input[type=checkbox][name=bookmark-bar]').focus()");
    let top = t.b.top();
    t.key("Space");
    let (space, mods) = parse_key("Space").unwrap();
    t.b.key_up(&space, mods);
    t.settle();
    assert_eq!(t.eval("document.activeElement.checked"), "true");
    assert!(t.b.top() > top, "the bookmark bar must appear without submitting");
    assert_eq!(t.eval("original===document && document.activeElement.name==='bookmark-bar'"), "true");
    t.eval("window.homeField=document.querySelector('[name=start-page]'); homeField.focus()");
    t.b.composed("https://example.test/one", Instant::now());
    t.settle();
    assert_eq!(t.b.start_page(), None);
    t.until("automatic start page", |b| b.start_page().as_deref()==Some("https://example.test/one"));
    assert_eq!(t.eval("original===document && document.activeElement===homeField && homeField.selectionStart===homeField.value.length"), "true");
    t.b.composed("2", Instant::now());
    t.key("Tab");
    t.settle();
    assert_eq!(t.b.start_page().as_deref(), Some("https://example.test/one2"));
    drop(t);
    let t = open();
    assert!(t.b.top() > top);
    assert_eq!(t.b.start_page().as_deref(), Some("https://example.test/one2"));
    assert_eq!(Bench::new(1.0).b.start_page(), None);
}

#[test]
fn settings_invalid_text_cancels_the_draft_and_composition_waits() {
    let mut t = Bench::new(1.0);
    t.open("about:settings");
    t.key("Tab");
    t.eval("window.homeField=document.querySelector('[name=start-page]'); homeField.focus()");
    t.b.composed("https://example.test/", Instant::now());
    t.b.composed(" bad", Instant::now());
    t.settle();
    assert_eq!(t.eval("homeField.getAttribute('aria-invalid')"), "true");
    assert_eq!(t.eval("document.getElementById('start-page-error').textContent.length > 0"), "true");
    t.key("Tab");
    t.settle();
    assert_eq!(t.b.start_page(), None);
    t.eval("homeField.focus(); homeField.select()");
    t.b.compose("https://example.test/draft", None, Instant::now());
    t.settle();
    t.b.update(Instant::now() + Duration::from_secs(1));
    assert_eq!(t.b.start_page(), None);
    t.b.composed("https://example.test/final", Instant::now());
    t.settle();
    assert_eq!(t.eval("homeField.getAttribute('aria-invalid')"), "false");
    assert_eq!(t.eval("document.activeElement===homeField"), "true");
    t.b.set_in_front(false);
    assert_eq!(t.b.start_page().as_deref(), Some("https://example.test/final"));
}

#[test]
fn settings_leave_flushes_queued_input_without_confirming_a_deletion() {
    let dir = Site::new("leave-settings", &[]);
    let profile = Profile::open(&dir.0).unwrap();
    let rule = "translate-always language:de";
    profile.write_own("settings", format!("{}\n{rule}\n", lean_shell::settings::HEAD).as_bytes()).unwrap();
    let mut t = Bench::with(Options { profile: Some(profile.clone()), ..Options::default() }, 1.0);
    t.open("about:settings");
    t.key("Tab");
    t.eval("document.querySelector('[name=forget-translations]').checked=true; document.querySelector('[name=search]').focus()");
    t.b.composed("https://search.test/?q=%s&lang=de", Instant::now());
    t.open("about:blank");
    t.until("navigation", |b| b.url()=="about:blank");
    let saved = String::from_utf8(lean_shell::settings::read(&profile).unwrap()).unwrap();
    assert!(saved.lines().any(|s| s == rule));
    assert!(saved.lines().any(|s| s == "search https://search.test/?q=%s&lang=de"));
}

#[test]
fn settings_filter_switch_is_independent_of_other_drafts() {
    let dir = Site::new("automatic-filter", &[]);
    let profile = Profile::open(&dir.0).unwrap();
    let mut t = Bench::with(Options { profile: Some(profile.clone()), ..Options::default() }, 1.0);
    t.open("about:settings");
    t.key("Tab");
    t.eval("document.querySelector('[name=filter-add]').value='unfinished'; document.querySelector('input[type=checkbox][name=filter-list-0]').focus()");
    let (space, mods) = parse_key("Space").unwrap();
    t.key("Space");
    t.b.key_up(&space, mods);
    t.settle();
    assert_eq!(t.eval("document.activeElement.checked"), "true");
    assert_eq!(t.eval("document.querySelector('[name=filter-add]').value"), "unfinished");
    assert!(lean_shell::settings::read(&profile).is_none());
    assert!(profile.read_own("filters", 256 << 10).is_some());
    t.open("about:settings");
    assert_eq!(t.eval("document.querySelector('input[type=checkbox][name=filter-list-0]').checked"), "true");
    assert_eq!(t.eval("document.querySelector('input[type=checkbox][name=blocker]').checked"), "false");
}

#[test]
fn settings_read_only_profile_reports_session_only_and_keeps_disk_intact() {
    let dir = Site::new("settings-read-only", &[]);
    let writer = Profile::open(&dir.0).unwrap();
    let reader = Profile::open(&dir.0).unwrap();
    assert_eq!(reader.mode(), lean_net::ProfileMode::ReadOnly);
    let mut t = Bench::with(Options { profile: Some(reader), ..Options::default() }, 1.0);
    t.open("about:settings");
    t.shows("Changes apply only to this session.");
    t.key("Tab");
    t.eval("document.querySelector('[name=start-page]').focus()");
    t.b.composed("about:newtab", Instant::now());
    t.key("Enter");
    t.settle();
    assert_eq!(t.b.start_page().as_deref(), Some("about:newtab"));
    assert!(t.b.window_title().contains("Not saved"));
    assert!(lean_shell::settings::read(&writer).is_none());
}

#[test]
fn settings_invalid_list_and_search_stay_editable() {
    let mut t = Bench::new(1.0);
    t.open("about:settings");
    t.key("Tab");
    t.eval("window.original=document; document.querySelector('[name=search]').focus()");
    t.b.composed("https://search.test/no-placeholder", Instant::now());
    t.key("Enter");
    t.settle();
    assert_eq!(t.eval("document.getElementById('search-error').textContent.includes('%s')"), "true");
    t.eval("document.querySelector('[name=filter-add]').focus()");
    t.b.composed("bad", Instant::now());
    t.key("Enter");
    t.settle();
    assert_eq!(t.eval("original===document && document.activeElement.value==='bad'"), "true");
    assert_eq!(t.eval("document.getElementById('list-error').textContent.includes('HTTPS')"), "true");
}

#[test]
fn settings_deletion_needs_both_the_checkbox_and_the_action() {
    let dir = Site::new("settings-confirm", &[]);
    let profile = Profile::open(&dir.0).unwrap();
    let rule = "translate-always language:de";
    profile.write_own("settings", format!("{}\n{rule}\n", lean_shell::settings::HEAD).as_bytes()).unwrap();
    let mut t = Bench::with(Options { profile: Some(profile.clone()), ..Options::default() }, 1.0);
    t.open("about:settings");
    let has_rule = || String::from_utf8(lean_shell::settings::read(&profile).unwrap()).unwrap().lines().any(|s| s == rule);
    t.key("Tab");
    t.eval("document.getElementById('forget').focus()");
    t.key("Enter");
    t.settle();
    assert!(has_rule());
    t.eval("document.querySelector('[name=forget-translations]').focus()");
    let (space, mods) = parse_key("Space").unwrap();
    t.key("Space");
    t.b.key_up(&space, mods);
    t.settle();
    assert_eq!(t.eval("document.activeElement.checked"), "true");
    assert!(has_rule());
    t.eval("document.getElementById('forget').focus()");
    t.key("Enter");
    t.settle();
    assert!(!has_rule());
}

#[test]
fn settings_tab_switch_and_close_keep_the_last_edit() {
    let dir = Site::new("settings-tab-close", &[]);
    let profile = Profile::open(&dir.0).unwrap();
    let mut t = Bench::with(Options { profile: Some(profile.clone()), ..Options::default() }, 1.0);
    t.open("about:settings");
    t.key("Tab");
    t.eval("document.querySelector('[name=start-page]').focus()");
    t.b.composed("about:newtab", Instant::now());
    t.settle();
    t.b.open_tab("about:blank", false, Instant::now());
    assert_eq!(t.b.start_page().as_deref(), Some("about:newtab"));
    t.settle();
    t.b.select_tab(0, Instant::now());
    t.settle();
    t.eval("document.querySelector('[name=search]').focus()");
    t.b.composed("https://search.test/?q=%s", Instant::now());
    t.b.close_tab(0, Instant::now());
    t.until("settings tab closed", |b| b.tab_count().0 == 1);
    let saved = String::from_utf8(lean_shell::settings::read(&profile).unwrap()).unwrap();
    assert!(saved.lines().any(|s| s == "search https://search.test/?q=%s"));
    assert!(saved.lines().any(|s| s == "start-page about:newtab"));
}

#[test]
fn settings_switch_profiles_with_pending_text_and_reopen_both() {
    let first = Site::new("settings-profile-a", &[]);
    let second = Site::new("settings-profile-b", &[]);
    let open = |dir: &Site| {
        let profile = Profile::open(&dir.0).unwrap();
        assert_eq!(profile.mode(), lean_net::ProfileMode::ReadWrite);
        let mut t = Bench::with(Options { profile: Some(profile), local_only: true, ..Options::default() }, 1.0);
        t.open("about:settings");
        t
    };
    let mut a = open(&first);
    let mut b = open(&second);
    b.b.set_in_front(false);
    let edit = |t: &mut Bench, value: &str| {
        t.key("Tab");
        t.eval("document.querySelector('[name=start-page]').focus()");
        t.b.composed(value, Instant::now());
        t.settle();
        assert_eq!(t.eval("document.activeElement.value"), value);
        assert_eq!(t.b.start_page(), None, "the edit must still be pending");
    };
    let switch = |from: &mut Bench, to: &mut Bench| {
        from.b.set_in_front(false);
        to.b.set_in_front(true);
    };
    let one = "https://a.test/first";
    let two = "https://b.test/second";
    edit(&mut a, one);
    switch(&mut a, &mut b);
    assert_eq!(a.b.start_page().as_deref(), Some(one));
    assert_eq!(b.b.start_page(), None);
    edit(&mut b, two);
    switch(&mut b, &mut a);
    assert_eq!(b.b.start_page().as_deref(), Some(two));
    assert_eq!(a.eval("document.activeElement.value"), one);
    a.b.composed("-continued", Instant::now());
    switch(&mut a, &mut b);
    a.settle();
    let continued = "https://a.test/first-continued";
    assert_eq!(a.b.start_page().as_deref(), Some(continued));
    assert_eq!(b.eval("document.activeElement.value"), two);
    drop((a, b));

    for (dir, expected) in [(&second, two), (&first, continued)] {
        let mut reopened = open(dir);
        assert_eq!(reopened.b.start_page().as_deref(), Some(expected));
        assert_eq!(reopened.eval("document.querySelector('[name=start-page]').value"), expected);
    }
}

fn formdata_server(form: &'static str, count: usize) -> (String, Receiver<String>, std::thread::JoinHandle<()>) {
    use std::io::{BufRead, BufReader};

    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}/form", listener.local_addr().unwrap());
    let (send, received) = channel();
    let server = std::thread::spawn(move || {
        let mut posts = 0;
        for mut socket in listener.incoming().flatten() {
            let mut reader = BufReader::new(&socket);
            let mut lines = reader.by_ref().lines().map(Result::unwrap);
            let request = lines.next().unwrap();
            let mut size = 0;
            for line in lines.take_while(|line| !line.is_empty()) {
                if let Some(len) = line.to_ascii_lowercase().strip_prefix("content-length:") {
                    size = len.trim().parse().unwrap();
                }
            }
            let html = if request.starts_with("POST /sent ") {
                let mut body = vec![0; size];
                reader.read_exact(&mut body).unwrap();
                send.send(String::from_utf8(body).unwrap()).unwrap();
                posts += 1;
                "<title>sent</title>"
            } else if request.starts_with("GET /form ") {
                form
            } else {
                ""
            };
            let _ = write!(socket, "HTTP/1.1 200 OK\r\nContent-Type: text/html\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{html}", html.len());
            if posts == count {
                break;
            }
        }
    });
    (url, received, server)
}

#[test]
fn formdata_changes_reach_post_on_click_enter_and_request_submit() {
    let (url, received, server) = formdata_server(r#"<form method=post action=/sent><input name=x value=old><input type=hidden name=y value=drop>
                <button name=go value=yes>Send</button></form>
                <script>document.querySelector('form').addEventListener('formdata', e => {
                    e.formData.set('x', 'new value');
                    e.formData.delete('y');
                    e.formData.append('z', 'a&b');
                });</script>"#, 3);
    let mut t = Bench::with(Options { local_only: true, ..Options::default() }, 1.0);
    let mut bodies = Vec::new();
    for action in ["click", "enter", "requestSubmit"] {
        t.open(&url);
        match action {
            "click" => t.click_on("button"),
            "enter" => {
                t.click_on("input");
                t.key("Enter");
            }
            _ => { t.eval("document.querySelector('form').requestSubmit(document.querySelector('button'))"); }
        }
        t.until(action, |b| b.title() == "sent");
        bodies.push(received.recv_timeout(Duration::from_secs(2)).unwrap());
    }
    server.join().unwrap();
    assert_eq!(bodies, ["x=new+value&go=yes&z=a%26b"; 3]);
}

#[test]
fn formdata_multipart_keeps_the_file_and_omits_deleted_fields() {
    let (url, received, server) = formdata_server(r#"
        <form method=post action=/sent enctype=multipart/form-data>
          <input name=discard value=removed-text>
          <input name=upload type=file multiple>
          <button>Send</button>
        </form>
        <script>
          const transfer = new DataTransfer();
          transfer.items.add(new File(['keep-bytes'], 'same.txt', {type:'text/plain'}));
          transfer.items.add(new File(['removed-bytes'], 'same.txt', {type:'text/plain'}));
          document.querySelector('[name=upload]').files = transfer.files;
          document.querySelector('form').addEventListener('formdata', e => {
            const data = e.formData;
            data.delete('discard');
            const keep = data.get('upload');
            data.delete('upload');
            data.append('retained', keep);
            data.append('extra', new File(['extra-bytes'], 'added.txt'));
            data.append('note', 'after-edit');
          });
        </script>"#, 1);
    let mut t = Bench::with(Options { local_only: true, ..Options::default() }, 1.0);
    t.open(&url);
    t.click_on("button");
    t.until("multipart response", |b| b.title() == "sent");
    let body = received.recv_timeout(Duration::from_secs(2)).unwrap();
    server.join().unwrap();
    assert!(body.contains("keep-bytes"), "{body}");
    assert!(!body.contains("removed-text") && !body.contains("discard"), "{body}");
    assert!(!body.contains("removed-bytes") && !body.contains("name=\"upload\""), "{body}");
    assert!(body.contains("name=\"retained\"; filename=\"same.txt\"\r\nContent-Type: text/plain\r\n\r\nkeep-bytes\r\n"), "{body}");
    assert!(body.contains("name=\"extra\"; filename=\"added.txt\"") && body.contains("extra-bytes"), "{body}");
    assert!(body.contains("name=\"note\"\r\n\r\nafter-edit\r\n"), "{body}");
}

fn formdata_post_after_handler(html: &'static str) -> String {
    let (url, received, server) = formdata_server(html, 1);
    let mut t = Bench::with(Options { local_only: true, ..Options::default() }, 1.0);
    t.open(&url);
    t.eval("document.querySelector('form').requestSubmit(document.querySelector('button'))");
    t.settle();
    let body = received.recv_timeout(Duration::from_secs(2)).expect("POST /sent");
    server.join().unwrap();
    body
}

#[test]
fn formdata_skips_disabled_selected_options() {
    let body = formdata_post_after_handler(r#"
        <form method=post action=/sent>
          <select name=x multiple>
            <option selected>first</option>
            <option disabled selected>disabled</option>
            <optgroup disabled><option selected>grouped</option></optgroup>
            <optgroup><option selected>last</option></optgroup>
          </select>
          <select name=y><option>fallback</option><option disabled selected>blocked</option></select>
          <button>Go</button>
        </form>
        <script>
          const f = document.querySelector('form');
          const values = new FormData(f).getAll('x').join('-');
          f.addEventListener('formdata', e => e.formData.append('seen', values));
        </script>"#);
    assert_eq!(body, "x=first&x=last&seen=first-last");
}

#[test]
fn formdata_direct_submit_does_not_inherit_the_cancelled_submitter() {
    let body = formdata_post_after_handler(r#"
        <form id=a method=post action=/sent><input name=wrong value=A><button name=go value=A>Go</button></form>
        <form id=b method=post action=/sent><input name=right value=B><button name=go value=B>Go</button></form>
        <script>
          const other = document.getElementById('b');
          other.addEventListener('formdata', e => e.formData.append('edited', 'yes'));
          document.getElementById('a').onsubmit = e => { e.preventDefault(); other.submit(); };
        </script>"#);
    assert_eq!(body, "right=B&edited=yes");
}

#[test]
fn formdata_reassigned_button_is_not_sent_with_the_old_form() {
    let body = formdata_post_after_handler(r#"
        <form method=post action=/sent><input name=x value=1><button name=wrong value=A>Go</button></form>
        <form id=other><input name=wrong value=B></form>
        <script>
          const f = document.querySelector('form');
          f.addEventListener('formdata', e => e.formData.append('checked', f.dataset.error));
          f.onsubmit = e => {
            e.submitter.setAttribute('form', 'other');
            try { new FormData(f, e.submitter); } catch (err) { f.dataset.error = err.name; }
          };
        </script>"#);
    assert_eq!(body, "x=1&checked=NotFoundError");
}

#[test]
fn formdata_retyped_button_is_not_a_submit_control() {
    let body = formdata_post_after_handler(r#"
        <form method=post action=/sent><input name=x value=1><button name=wrong value=A>Go</button></form>
        <script>
          const f = document.querySelector('form');
          f.addEventListener('formdata', e => e.formData.append('checked', f.dataset.error));
          f.onsubmit = e => {
            e.submitter.type = 'button';
            try { new FormData(f, e.submitter); } catch (err) { f.dataset.error = err.name; }
          };
        </script>"#);
    assert_eq!(body, "x=1&checked=TypeError");
}

#[test]
fn formdata_charset_is_set_before_the_listener_and_preserves_edits() {
    let body = formdata_post_after_handler(r#"
        <form method=post action=/sent accept-charset=UTF-8>
          <input type=hidden name=_charset_ value=original><input name=_charset_ value=text>
          <button name=go value=yes>Go</button>
        </form>
        <script>
          document.querySelector('form').addEventListener('formdata', e => {
            const data = e.formData;
            data.append('seen', data.getAll('_charset_').join('-'));
            data.set('_charset_', 'edited');
          });
        </script>"#);
    assert_eq!(body, "_charset_=edited&go=yes&seen=UTF-8-text");
}

#[test]
fn formdata_direct_submit_on_the_same_form_has_no_button() {
    let body = formdata_post_after_handler(r#"
        <form method=post action=/sent><input name=x value=1><button name=wrong value=A>Go</button></form>
        <script>
          const f = document.querySelector('form');
          f.addEventListener('formdata', e => e.formData.append('edited', 'yes'));
          f.onsubmit = e => { e.preventDefault(); f.submit(); };
        </script>"#);
    assert_eq!(body, "x=1&edited=yes");
}

/// The way of a skill through the settings: it comes from the dialog only, is off, and a page of
/// the browser shows its text without being changed by it.
#[test]
fn settings_import_a_skill_that_stays_off_until_it_is_turned_on() {
    let dir = Site::new("skill-settings", &[]);
    let folder = dir.0.join("fill-forms");
    std::fs::create_dir(&folder).unwrap();
    let text = "---\nname: fill-forms\ndescription: Fills <b id=evil>forms</b>\n---\nRead first. </pre><b id=evil>x</b>\n";
    std::fs::write(folder.join("SKILL.md"), text).unwrap();
    std::fs::write(folder.join("run.sh"), "exit 1").unwrap();
    let profile = Profile::open(&dir.0.join("profile")).unwrap();
    let options = Options {
        profile: Some(profile.clone()),
        folders: Some(FolderChooser(Arc::new(move |_| Some(folder.clone())))),
        ..Options::default()
    };
    let mut t = Bench::with(options, 1.0);
    t.open("about:settings");
    t.key("Tab");
    t.eval("document.querySelector('[data-group=agents]').click()");
    t.shows("No skills imported.");
    assert_eq!(t.eval("document.querySelector('[name=search]').getBoundingClientRect().width"), "0");
    let press = |t: &mut Bench, what: &str| {
        t.eval(&format!("document.querySelector('[name=skill][value={what}]').form.querySelector('button').focus()"));
        t.key("Enter");
    };
    press(&mut t, "folder");
    t.until("the skill", |b| b.window_title().contains("fill-forms"));
    assert!(t.b.window_title().contains("off"), "{}", t.b.window_title());
    t.settle();
    t.shows("fill-forms");
    assert_eq!(t.eval("document.querySelectorAll('#evil').length"), "0");
    assert_eq!(t.eval("document.querySelectorAll('[name=skill][value=on]').length"), "1");
    assert_eq!(t.eval("document.querySelector('.item small').textContent.includes('1 left out')"), "true");
    let kept = || String::from_utf8(profile.read_own("skills", 1 << 20).unwrap()).unwrap();
    assert!(kept().contains("\"on\":false") && !kept().contains("exit 1"));
    press(&mut t, "on");
    t.until("that it is on", |_| kept().contains("\"on\":true"));
    t.settle();
    assert_eq!(t.eval("document.querySelectorAll('.badge.on').length"), "1");
    press(&mut t, "remove");
    t.until("that it is gone", |_| kept() == "[]");
}

#[test]
fn the_keyboard_goes_through_a_menu_and_a_list_of_choices() {
    let site = Site::new("menu-keys", &[("one.html", "<script>var ready = 1;</script><p>x<p><select id=s><option>one<option>two<option>three</select>")]);
    let mut t = Bench::new(1.0);
    t.open(&site.url("one.html"));
    t.b.pointer_moved(500.0, 350.0);
    t.b.secondary(true, Mods::default(), Instant::now());
    t.b.secondary(false, Mods::default(), Instant::now());
    t.until("the menu", |b| b.menu().is_some());
    let rows = t.b.menu().unwrap();
    let usable: Vec<usize> = (0..rows.len()).filter(|&i| rows[i].1).collect();
    let mut marked = |key: &str| {
        t.key(key);
        t.b.menu_marked()
    };
    assert_eq!(marked("End"), usable.last().copied());
    assert_eq!(marked("Home"), usable.first().copied());
    let reload = rows.iter().position(|r| r.0 == "Reload");
    assert_eq!(marked("r"), reload);
    t.key("Escape");
    assert!(t.b.menu().is_none());
    let middle: f32 = t.eval("(r => r.top + r.height / 2)(document.getElementById('s').getBoundingClientRect())").parse().unwrap();
    t.click(10.0, HEIGHT + middle);
    t.settle();
    for key in ["End", "Enter"] {
        t.key(key);
        t.settle();
    }
    assert_eq!(t.eval("document.getElementById('s').value"), "three");
}
