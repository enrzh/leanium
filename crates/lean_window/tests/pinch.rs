//! Two fingers on the trackpad: they magnify the page, pull it, and go back. With and
//! without page processes.
#![cfg(target_os = "macos")]

use std::io::{Read, Write};
use std::net::TcpListener;
use std::path::PathBuf;
use std::sync::mpsc::{channel, Receiver};
use std::sync::Arc;
use std::time::{Duration, Instant};

use lean_ipc::access::Touch;
use lean_window::input::{Key, Mods};
use lean_window::scroll::Phase;
use lean_window::ui::HEIGHT;
use lean_window::{Browser, Options};

const SIZE: (u32, u32) = (600, 400);

const STYLE: &str = "<!doctype html><title>-</title><style>*{margin:0;border:0}#d{width:100px;height:50px;background:#f00}#f{position:fixed;right:0;bottom:0;width:60px;height:40px;background:#00f}</style>";

fn page(path: &str) -> &'static str {
    match path {
        "/box" => {
            "<div id=d></div><div id=f></div><div style='height:3000px'></div>
             <script>d.onclick = (e) => document.title = 'hit ' + Math.round(e.clientX) + ' ' + Math.round(e.clientY);
             f.onclick = () => document.title = 'fixed';</script>"
        }
        "/look" => {
            "<div style='height:3000px'></div><script>
             const v = visualViewport, seen = new Set;
             const say = (e) => { seen.add(e.type); document.title = [v.scale, v.width, v.offsetLeft, v.pageLeft, innerWidth, seen.size].join(' '); };
             v.addEventListener('resize', say); v.addEventListener('scroll', say);</script>"
        }
        "/map" => {
            "<div id=d></div><script>let n = 0;
             addEventListener('wheel', (e) => { if (e.ctrlKey) { e.preventDefault(); document.title = 'map ' + ++n + (e.deltaY < 0); } }, { passive: false });</script>"
        }
        "/still" => "<div style='touch-action:none'><p style='height:300px'>still</p></div>",
        "/hears" => {
            "<p tabindex=0>hears</p><script>for (const k of ['pointerdown', 'mousedown', 'mouseup', 'click', 'keydown', 'keyup', 'input'])
             addEventListener(k, () => document.title = 'heard ' + k, true);</script>"
        }
        "/lists" => {
            "<select id=s style='display:block;width:300px;height:50px'><option>one<option>two</select><button id=b style='width:300px;height:50px'>go</button>
             <script>for (const k of ['input', 'change', 'click']) b.addEventListener(k, () => document.title = 'heard ' + k);
             for (const k of ['input', 'change']) s.addEventListener(k, () => document.title = 'chosen');</script>"
        }
        "/held" => {
            "<p style='height:100px'>held</p><script>const s = [];
             for (const k of ['mousedown', 'mousemove', 'mouseup', 'click']) addEventListener(k, (e) => {
             if (s.at(-1) !== k) s.push(k); document.title = s.join(' ') + ' ' + e.buttons; }, true);</script>"
        }
        "/rows" => {
            "<script>let n = 0; document.write('<p style=height:30px>row</p>'.repeat(100));
             addEventListener('mouseover', () => document.title = 'over ' + ++n, true);</script>"
        }
        "/slow" => "<div id=d></div>",
        "/next" => "<p>next</p>",
        _ => "",
    }
}

fn serve() -> String {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let at = format!("http://{}", listener.local_addr().unwrap());
    std::thread::spawn(move || {
        let mut slow = 0;
        for mut stream in listener.incoming().flatten() {
            let (mut got, mut chunk) = (Vec::new(), [0u8; 2048]);
            while !got.windows(4).any(|w| w == b"\r\n\r\n") {
                match stream.read(&mut chunk) {
                    Ok(n) if n > 0 => got.extend_from_slice(&chunk[..n]),
                    _ => break,
                }
            }
            let path = String::from_utf8_lossy(&got).split(' ').nth(1).unwrap_or("").to_owned();
            if path == "/slow" {
                // The second time it takes a while.
                std::thread::sleep(Duration::from_millis(1500 * slow));
                slow = 1;
            }
            let body = format!("{STYLE}{}", page(&path));
            let _ = write!(stream, "HTTP/1.1 200 OK\r\ncontent-type: text/html; charset=utf-8\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}", body.len());
        }
    });
    at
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
        let dir = std::env::temp_dir().join(format!("lean_window-pinch-{name}-{page_processes}-{}", std::process::id()));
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
            assert!(start.elapsed() < Duration::from_secs(20), "waiting for: {what}; {:?}, {:?}", self.b.title(), self.b.look());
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

    /// Clicks at a point of the window below the bars.
    fn click(&mut self, x: f32, y: f32, mods: Mods) {
        self.b.pointer_moved(x, y + HEIGHT);
        self.b.pointer_pressed(mods, Instant::now());
        self.b.pointer_released(false, Instant::now());
    }

    fn red(&self) -> usize {
        let from = (HEIGHT as u32 * SIZE.0) as usize;
        self.pixels[from..].iter().filter(|p| **p & 0x00ff_ffff == 0x00ff_0000).count()
    }
}

/// Runs it both ways.
fn both(name: &str, f: impl Fn(&mut Bench, &str)) {
    for page_processes in [false, true] {
        f(&mut Bench::new(name, page_processes), &serve());
    }
}

/// Height of the page in the window.
const HIGH: f32 = SIZE.1 as f32 - HEIGHT;

impl Bench {
    /// Two fingers at a point below the bars that spread by these parts.
    fn pinch(&mut self, x: f32, y: f32, by: &[f32]) {
        self.b.pointer_moved(x, y + HEIGHT);
        self.b.pinch(0.0, Phase::Began, Instant::now());
        for by in by {
            self.b.pinch(*by, Phase::Moved, Instant::now());
        }
        self.b.pinch(0.0, Phase::Ended, Instant::now());
    }

    fn settle(&mut self) {
        self.until("rest", |t| t.b.settled());
    }

    fn slide(&mut self, dx: f32, dy: f32, phase: Phase) {
        self.b.scroll_phase(dx, dy, phase, Instant::now());
    }
}

#[test]
fn a_magnified_page_is_sharp_and_presses_land() {
    both("sharp", |t, at| {
        t.open(&format!("{at}/box"));
        t.until("the box", |t| t.red() == 5000);
        t.settle();
        t.pinch(0.0, 0.0, &[1.0]);
        // Its edges are those of a box that was painted so large.
        t.until("a larger box", |t| t.red() == 20_000);
        assert_eq!(t.b.look().scale, 2.0);
        t.click(150.0, 80.0, Mods::default());
        t.titled("hit 75 40");
        // First what is seen moves in the window of the page.
        t.b.scroll_pixels(600.0, HIGH, Instant::now());
        assert_eq!((t.b.look().left, t.b.scroll().0), (300.0, (0.0, 0.0)));
        t.click(540.0, HIGH - 40.0, Mods::default());
        t.titled("fixed");
        t.settle();
        t.pinch(300.0, 100.0, &[-0.5, -0.5]);
        t.until("the box as before", |t| t.red() == 5000);
        assert_eq!(t.b.look().scale, 1.0);
        t.settle();
        // It has a limit.
        t.pinch(0.0, 0.0, &[1.0, 1.0, 1.0, 1.0]);
        assert_eq!(t.b.look().scale, 5.0);
        t.settle();
    });
}

#[test]
fn a_page_knows_how_it_is_seen() {
    both("look", |t, at| {
        t.open(&format!("{at}/look"));
        t.settle();
        t.pinch(100.0, 100.0, &[1.0]);
        t.titled("2 300 50 50 600 2");
        t.pinch(100.0, 100.0, &[-0.5]);
        t.titled("1 600 0 0 600 2");
    });
}

#[test]
fn a_page_can_keep_the_fingers() {
    both("map", |t, at| {
        t.open(&format!("{at}/map"));
        t.settle();
        t.b.pointer_moved(50.0, HEIGHT + 20.0);
        t.b.pinch(0.0, Phase::Began, Instant::now());
        t.b.pinch(0.2, Phase::Moved, Instant::now());
        t.titled("map 1true");
        t.settle();
        t.b.pinch(-0.2, Phase::Moved, Instant::now());
        t.titled("map 2false");
        t.b.pinch(0.0, Phase::Ended, Instant::now());
        t.settle();
        assert_eq!(t.b.look().scale, 1.0);

        t.open(&format!("{at}/still"));
        t.settle();
        t.b.pointer_moved(50.0, HEIGHT + 21.0);
        t.settle();
        t.pinch(50.0, 21.0, &[0.5]);
        t.settle();
        assert_eq!(t.b.look().scale, 1.0);
    });
}

#[test]
fn a_page_follows_beyond_its_end_and_comes_back() {
    both("pull", |t, at| {
        t.open(&format!("{at}/box"));
        t.until("the box", |t| t.red() == 5000);
        t.settle();
        let top = (HEIGHT as u32 * SIZE.0 + 10) as usize;
        assert_eq!(t.pixels[top] & 0x00ff_ffff, 0x00ff_0000);
        t.b.pointer_moved(300.0, HEIGHT + 100.0);
        t.slide(0.0, 0.0, Phase::Began);
        t.slide(1.0, -100.0, Phase::Moved);
        t.b.draw(&mut t.pixels, Instant::now());
        assert_ne!(t.pixels[top] & 0x00ff_ffff, 0x00ff_0000);
        assert_eq!((t.red(), t.b.scroll().0), (5000, (0.0, 0.0)));
        t.slide(0.0, 0.0, Phase::Ended);
        t.settle();
        assert_eq!(t.pixels[top] & 0x00ff_ffff, 0x00ff_0000);
    });
}

/// The picture of a page that still loads is in front of the old one, which hears nothing then.
#[test]
fn a_page_that_is_not_seen_is_not_pressed() {
    both("covered", |t, at| {
        t.open(&format!("{at}/slow"));
        t.until("the box", |t| t.red() == 5000);
        t.settle();
        t.open(&format!("{at}/hears"));
        t.settle();
        let press = |t: &mut Bench| {
            t.click(50.0, 25.0, Mods::default());
            t.b.key(&Key::Enter, Mods::default(), Instant::now());
            t.b.key_up(&Key::Enter, Mods::default());
            t.b.key(&Key::Text("a".into()), Mods::default(), Instant::now());
            t.b.composed("b", Instant::now());
        };
        t.b.pointer_moved(300.0, HEIGHT + 100.0);
        t.slide(0.0, 0.0, Phase::Began);
        for _ in 0..12 {
            t.slide(-30.0, 2.0, Phase::Moved);
        }
        press(t);
        t.slide(0.0, 0.0, Phase::Ended);
        let begun = Instant::now();
        while begun.elapsed() < Duration::from_millis(800) {
            press(t);
            t.step();
            assert!(t.b.url().ends_with("/hears") && t.b.title() == "-", "{} {}", t.b.url(), t.b.title());
        }
        assert_eq!(t.red(), 5000);
        t.until("the page before", |t| t.b.url().ends_with("/slow") && t.b.complete() && !t.b.loading());
        // And one that is seen does.
        t.open(&format!("{at}/hears"));
        t.settle();
        press(t);
        t.until("the keys", |t| t.b.title().starts_with("heard "));
    });
}

/// Lists and the menu that a page is asked for just before, and those who read the window.
#[test]
fn nothing_is_chosen_for_a_page_that_is_not_seen() {
    for asks in ["list", "menu", "reader"] {
        both(asks, |t, at| {
            t.open(&format!("{at}/slow"));
            t.until("the box", |t| t.red() == 5000);
            t.settle();
            t.open(&format!("{at}/lists"));
            t.b.read_aloud(true);
            let button = |t: &Bench| t.b.reading().and_then(|r| r.find("Button", "go")).map(|n| n.0);
            t.until("the button", |t| button(t).is_some());
            t.settle();
            let id = button(t).unwrap();
            match asks {
                "list" => t.click(50.0, 25.0, Mods::default()),
                "menu" => {
                    t.b.pointer_moved(50.0, HEIGHT + 200.0);
                    t.b.secondary(true, Mods::default(), Instant::now());
                    t.b.secondary(false, Mods::default(), Instant::now());
                }
                _ => {}
            }
            t.b.pointer_moved(300.0, HEIGHT + 200.0);
            t.slide(0.0, 0.0, Phase::Began);
            for _ in 0..12 {
                t.slide(-30.0, 2.0, Phase::Moved);
            }
            let begun = Instant::now();
            while begun.elapsed() < Duration::from_millis(800) {
                t.b.reader_wants(id, Touch::Press, Instant::now());
                t.b.key(&Key::Down, Mods::default(), Instant::now());
                t.b.key(&Key::Enter, Mods::default(), Instant::now());
                t.click(50.0, 80.0, Mods::default());
                t.step();
                assert!(t.b.menu().is_none() && t.b.title() == "-", "{asks}: {}", t.b.title());
            }
            // It is seen again.
            for _ in 0..12 {
                t.slide(30.0, 0.0, Phase::Moved);
            }
            t.slide(0.0, 0.0, Phase::Ended);
            t.settle();
            assert!(t.b.url().ends_with("/lists") && t.b.title() == "-", "{asks}: {}", t.b.title());
            t.b.reader_wants(id, Touch::Press, Instant::now());
            t.titled("heard click");
        });
    }
}

/// A button that is still held then is let go outside of the page, and presses nothing.
#[test]
fn what_is_held_ends_with_the_page() {
    both("held", |t, at| {
        t.open(&format!("{at}/box"));
        t.open(&format!("{at}/held"));
        t.settle();
        t.b.pointer_moved(50.0, HEIGHT + 25.0);
        t.b.pointer_pressed(Mods::default(), Instant::now());
        t.titled("mousemove mousedown 1");
        t.slide(0.0, 0.0, Phase::Began);
        for _ in 0..12 {
            t.slide(-30.0, 2.0, Phase::Moved);
        }
        let begun = Instant::now();
        while begun.elapsed() < Duration::from_millis(500) {
            t.b.pointer_moved(60.0 + begun.elapsed().as_millis() as f32 / 10.0, HEIGHT + 30.0);
            t.step();
        }
        t.b.pointer_released(false, Instant::now());
        // Back to where it was.
        for _ in 0..12 {
            t.slide(30.0, 0.0, Phase::Moved);
        }
        t.slide(0.0, 0.0, Phase::Ended);
        t.settle();
        let title = t.b.title().to_owned();
        assert!(t.b.url().ends_with("/held") && !title.contains("click") && !title[10..].contains("mousemove"), "{title}");
        // Nothing is held any more.
        t.b.pointer_moved(70.0, HEIGHT + 30.0);
        t.until("a free pointer", |t| t.b.title().ends_with("mousemove 0"));
    });
}

/// The pointer that rests is told what has come under it, but not of a page behind another.
#[test]
fn a_page_that_is_not_seen_has_no_pointer() {
    both("rests", |t, at| {
        t.open(&format!("{at}/box"));
        t.open(&format!("{at}/rows"));
        t.settle();
        t.b.pointer_moved(50.0, HEIGHT + 45.0);
        t.titled("over 1");
        t.slide(0.0, 0.0, Phase::Began);
        t.slide(0.0, 60.0, Phase::Moved);
        t.slide(0.0, 0.0, Phase::Ended);
        t.until("the other row", |t| t.b.title() == "over 2");
        t.settle();
        t.slide(0.0, 0.0, Phase::Began);
        t.slide(0.0, 60.0, Phase::Moved);
        t.slide(0.0, 0.0, Phase::Ended);
        assert!(t.b.scroll().0.1 > 100.0, "{:?}", t.b.scroll());
        t.slide(0.0, 0.0, Phase::Began);
        for _ in 0..12 {
            t.slide(-30.0, 0.0, Phase::Moved);
        }
        let begun = Instant::now();
        while begun.elapsed() < Duration::from_millis(500) {
            t.step();
        }
        assert_eq!(t.b.title(), "over 2");
    });
}

#[test]
fn two_fingers_go_back() {
    both("swipe", |t, at| {
        t.open(&format!("{at}/box"));
        t.until("the box", |t| t.red() == 5000);
        t.settle();
        t.open(&format!("{at}/next"));
        t.settle();
        assert_eq!(t.red(), 0);
        t.b.pointer_moved(300.0, HEIGHT + 100.0);
        t.slide(0.0, 0.0, Phase::Began);
        for _ in 0..12 {
            t.slide(-30.0, 2.0, Phase::Moved);
        }
        t.b.draw(&mut t.pixels, Instant::now());
        // The other page comes along as it was.
        assert_eq!(t.red(), 5000);
        assert!(t.b.url().ends_with("/next"));
        t.slide(0.0, 0.0, Phase::Ended);
        t.until("the page before", |t| t.b.url().ends_with("/box") && t.b.complete() && !t.b.loading());
        assert_eq!(t.red(), 5000);
        // There is none before that one.
        t.settle();
        t.slide(0.0, 0.0, Phase::Began);
        for _ in 0..12 {
            t.slide(-30.0, 0.0, Phase::Moved);
        }
        t.slide(0.0, 0.0, Phase::Ended);
        t.settle();
        assert!(t.b.url().ends_with("/box"));
    });
}

#[test]
fn a_new_gesture_at_the_zoom_edge_can_go_back() {
    both("edge", |t, at| {
        t.open(&format!("{at}/box"));
        t.open(&format!("{at}/next"));
        t.settle();
        t.pinch(300.0, 100.0, &[1.0]);
        t.settle();
        assert!(t.b.look().left > 0.0);
        for first in [true, false] {
            t.slide(0.0, 0.0, Phase::Began);
            for _ in 0..24 {
                t.slide(-30.0, 0.0, Phase::Moved);
            }
            t.slide(0.0, 0.0, Phase::Ended);
            t.settle();
            assert!(t.b.url().ends_with(if first { "/next" } else { "/box" }));
            assert_eq!(t.b.look().left, 0.0);
        }
        t.pinch(300.0, 100.0, &[1.0]);
        t.settle();
        t.b.scroll_pixels(600.0, 0.0, Instant::now());
        assert_eq!(t.b.look().left, 300.0);
        t.slide(0.0, 0.0, Phase::Began);
        for _ in 0..12 {
            t.slide(30.0, 0.0, Phase::Moved);
        }
        t.slide(0.0, 0.0, Phase::Ended);
        t.until("forward from the right edge", |t| t.b.url().ends_with("/next") && t.b.complete());
    });
}

#[test]
fn back_cancels_an_uncommitted_page() {
    both("cancel", |t, at| {
        t.open(&format!("{at}/slow"));
        t.open(&format!("{at}/next"));
        t.settle();
        t.b.navigate(&format!("{at}/slow"), Instant::now());
        t.b.pointer_moved(300.0, HEIGHT + 100.0);
        t.slide(0.0, 0.0, Phase::Began);
        for _ in 0..12 {
            t.slide(-30.0, 0.0, Phase::Moved);
        }
        t.slide(0.0, 0.0, Phase::Ended);
        t.until("navigation cancelled", |t| !t.b.loading());
        assert!(t.b.url().ends_with("/next"));
    });
}

/// A cancelled navigation precedes the three ways to act on a covered page.
/// Each gesture starts in a fresh window but shares the process with the previous ones.
#[test]
fn local_regression_covered_controls_recover_after_swiping_back() {
    {
        let mut t = Bench::new("local-cancel", false);
        let at = serve();
        t.open(&format!("{at}/slow"));
        t.open(&format!("{at}/next"));
        t.settle();
        t.b.navigate(&format!("{at}/slow"), Instant::now());
        t.b.pointer_moved(300.0, HEIGHT + 100.0);
        t.slide(0.0, 0.0, Phase::Began);
        for _ in 0..12 {
            t.slide(-30.0, 0.0, Phase::Moved);
        }
        t.slide(0.0, 0.0, Phase::Ended);
        t.until("navigation cancelled", |t| !t.b.loading());
        assert!(t.b.url().ends_with("/next"));
    }
    // Exercise the same order repeatedly to cover different timings of the page thread.
    for _ in 0..5 {
        for asks in ["list", "menu", "reader"] {
            let mut t = Bench::new(asks, false);
            let at = serve();
            t.open(&format!("{at}/slow"));
            t.until("the box", |t| t.red() == 5000);
            t.settle();
            t.open(&format!("{at}/lists"));
            t.b.read_aloud(true);
            let button = |t: &Bench| t.b.reading().and_then(|r| r.find("Button", "go")).map(|n| n.0);
            t.until("the button", |t| button(t).is_some());
            t.settle();
            let id = button(&t).unwrap();
            match asks {
                "list" => t.click(50.0, 25.0, Mods::default()),
                "menu" => {
                    t.b.pointer_moved(50.0, HEIGHT + 200.0);
                    t.b.secondary(true, Mods::default(), Instant::now());
                    t.b.secondary(false, Mods::default(), Instant::now());
                }
                _ => {}
            }
            t.b.pointer_moved(300.0, HEIGHT + 200.0);
            t.slide(0.0, 0.0, Phase::Began);
            for _ in 0..12 {
                t.slide(-30.0, 2.0, Phase::Moved);
            }
            let begun = Instant::now();
            while begun.elapsed() < Duration::from_millis(800) {
                t.b.reader_wants(id, Touch::Press, Instant::now());
                t.b.key(&Key::Down, Mods::default(), Instant::now());
                t.b.key(&Key::Enter, Mods::default(), Instant::now());
                t.click(50.0, 80.0, Mods::default());
                t.step();
                assert!(t.b.menu().is_none() && t.b.title() == "-", "{asks}: {}", t.b.title());
            }
            // It is seen again.
            for _ in 0..12 {
                t.slide(30.0, 0.0, Phase::Moved);
            }
            t.slide(0.0, 0.0, Phase::Ended);
            t.settle();
            assert!(t.b.url().ends_with("/lists") && t.b.title() == "-", "{asks}: {}", t.b.title());
            t.b.reader_wants(id, Touch::Press, Instant::now());
            t.titled("heard click");
        }
    }
}
