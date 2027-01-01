//! The system changes between light and dark: all windows follow, and pages stay.

use std::sync::mpsc::{channel, Receiver};
use std::sync::Arc;
use std::time::{Duration, Instant};

use lean_window::input::{parse_key, Key};
#[path = "../src/offscreen.rs"]
mod offscreen;
#[path = "../src/script.rs"]
mod script;
use script::{parse, Runner, Step};
use lean_window::{Browser, Options};

const SIZE: (u32, u32) = (600, 400);
/// The row of the tabs in both looks, and that of a private window.
const STRIP: [u32; 2] = [0xdee1e6, 0x202124];
const PRIVATE: [u32; 2] = [0x3e2b5c, 0x4a3470];
/// Behind the text of the browser's own pages.
const OWN: [u32; 2] = [0xf7f7f8, 0x202124];

struct Bench {
    all: Vec<(Browser, Vec<u32>)>,
    wake: Receiver<()>,
}

impl Bench {
    fn new() -> Bench {
        let (tx, wake) = channel();
        let waker = Arc::new(move || {
            let _ = tx.send(());
        });
        let options = Options { windows: true, system_pressure: false, ..Options::default() };
        let mut t = Bench { all: Vec::new(), wake };
        t.add(Browser::new(options, SIZE, 1.0, waker));
        t
    }

    fn add(&mut self, b: Browser) {
        self.all.push((b, vec![0; (SIZE.0 * SIZE.1) as usize]));
    }

    /// Another window, as the shortcut opens it.
    fn window(&mut self, private: bool) {
        let name = if cfg!(target_os = "macos") { "cmd+n" } else { "ctrl+n" };
        let (key, mut mods) = parse_key(name).unwrap();
        mods.shift = private;
        let first = &mut self.all[0].0;
        first.key(&key, mods, Instant::now());
        let wish = first.take_wish().expect("a window is wished for");
        let new = first.house().open(wish, SIZE, 1.0);
        self.add(new);
    }

    fn draw(&mut self) {
        for (b, pixels) in &mut self.all {
            if b.needs_frame() {
                b.draw(pixels, Instant::now());
            }
        }
    }

    fn until(&mut self, what: &str, done: impl Fn(&Bench) -> bool) {
        let start = Instant::now();
        while !done(self) {
            assert!(start.elapsed() < Duration::from_secs(20), "waiting for: {what}");
            let _ = self.wake.recv_timeout(Duration::from_millis(5));
            self.all.iter_mut().for_each(|w| w.0.update(Instant::now()));
            self.draw();
        }
    }

    fn settle(&mut self) {
        self.until("settled", |t| t.all.iter().all(|w| w.0.settled() && !w.0.needs_frame()));
    }

    fn color(&self, window: usize, x: usize, y: usize) -> u32 {
        self.all[window].1[y * SIZE.0 as usize + x] & 0xff_ffff
    }

    /// At the end of the row of the tabs.
    fn strip(&self, window: usize) -> u32 {
        self.color(window, 590, 3)
    }

    /// What was written into the page is still there. It runs no scripts that could say so.
    fn is_kept(&mut self) {
        self.until("what was typed", |t| t.all[0].0.reading().is_some_and(|r| r.find("TextField", "typed").is_some()));
    }
}

#[test]
fn script_changes_the_scheme_of_an_open_page() {
    let mut t = Bench::new();
    t.all[0].0.open_tab("about:settings", false, Instant::now());
    t.settle();
    assert_eq!(t.color(0, 590, 390), OWN[0]);
    for (command, at) in [("scheme dark", 1), ("scheme light", 0)] {
        let mut runner = Runner::new(parse(command).unwrap());
        let step = runner
            .step(&mut t.all[0].0, Instant::now(), Duration::from_millis(16))
            .unwrap();
        assert_eq!(step, Step::Done);
        t.until(command, |t| t.color(0, 590, 390) == OWN[at]);
        assert_eq!(t.strip(0), STRIP[at]);
    }
}

#[test]
fn every_window_follows_the_system_and_no_page_is_loaded_again() {
    let mut t = Bench::new();
    t.all[0].0.open_tab("about:settings", false, Instant::now());
    t.window(false);
    t.window(true);
    t.settle();
    assert_eq!([t.strip(0), t.strip(1), t.strip(2)], [STRIP[0], STRIP[0], PRIVATE[0]]);
    assert_eq!(t.color(0, 590, 390), OWN[0]);
    t.all[0].0.read_aloud(true);
    for name in ["Tab", "t", "y", "p", "e", "d"] {
        let (key, mods) = parse_key(name).unwrap();
        t.all[0].0.key(&key, mods, Instant::now());
        t.settle();
    }
    t.is_kept();

    for (at, dark) in [(1, true), (0, false), (1, true)] {
        t.all.iter_mut().for_each(|w| w.0.set_dark_mode(dark));
        // With the next frame, before any page has said a word.
        assert!(t.all.iter().all(|w| w.0.needs_frame()));
        t.draw();
        assert_eq!([t.strip(0), t.strip(1), t.strip(2)], [STRIP[at], STRIP[at], PRIVATE[at]]);
        t.until("the page follows", |t| t.color(0, 590, 390) == OWN[at]);
        t.settle();
        t.is_kept();
        t.settle();
        // Hearing the same again is no work.
        t.all.iter_mut().for_each(|w| w.0.set_dark_mode(dark));
        assert!(t.all.iter().all(|w| !w.0.needs_frame()));
    }
}

#[test]
fn a_window_that_opens_later_is_dark_from_the_start() {
    let mut t = Bench::new();
    t.all[0].0.open_tab("about:newtab", false, Instant::now());
    t.all[0].0.set_dark_mode(true);
    t.settle();
    t.window(false);
    t.window(true);
    t.draw();
    assert_eq!([t.strip(1), t.strip(2)], [STRIP[1], PRIVATE[1]]);
    // Nothing white is seen while there is no page yet.
    assert_eq!([t.color(1, 300, 200), t.color(2, 300, 200)], [OWN[1]; 2]);
    // What lies over the page, too: the suggestions for what is typed.
    t.settle();
    let (key, mods) = parse_key(if cfg!(target_os = "macos") { "cmd+l" } else { "ctrl+l" }).unwrap();
    t.all[1].0.key(&key, mods, Instant::now());
    t.all[1].0.key(&Key::Text("x".into()), Default::default(), Instant::now());
    t.settle();
    assert!(!t.all[1].1.contains(&0xffff_ffff));
}
