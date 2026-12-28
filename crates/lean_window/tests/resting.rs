//! Tabs in the background whose pages are in processes of their own: they stop, their
//! processes end, and they come back.
#![cfg(target_os = "macos")]

use std::io::{Read, Write};
use std::net::TcpListener;
use std::sync::mpsc::{channel, Receiver};
use std::sync::Arc;
use std::time::{Duration, Instant};

use lean_window::input::{parse_key, Mods};
use lean_window::ui::HEIGHT;
use lean_window::{Browser, Options, TabState};

const SIZE: (u32, u32) = (600, 400);

const FORM: &str = "<title>form</title><style>*{margin:0;border:0}body>*{position:absolute;left:0;width:200px;height:40px}</style>
<input type=checkbox id=c style='top:0'><input id=i style='top:60px'><p style='top:1500px'>end</p><script>let n = 1</script>";

/// A server with this one page, whatever is asked for; `/other` is another.
fn serve() -> String {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    std::thread::spawn(move || {
        for mut stream in listener.incoming().flatten() {
            let (mut got, mut chunk) = (Vec::new(), [0u8; 2048]);
            while !got.windows(4).any(|w| w == b"\r\n\r\n") {
                match stream.read(&mut chunk) {
                    Ok(n) if n > 0 => got.extend_from_slice(&chunk[..n]),
                    _ => break,
                }
            }
            let other = String::from_utf8_lossy(&got).starts_with("GET /other ");
            let body = if other { "<title>other</title>other<script>0</script>" } else { FORM };
            let _ = write!(stream, "HTTP/1.1 200 OK\r\ncontent-type: text/html\r\ncontent-length: {}\r\nconnection: close\r\n\r\n<!doctype html>{body}", body.len() + 15);
        }
    });
    base
}

struct Bench {
    b: Browser,
    pixels: Vec<u32>,
    wake: Receiver<()>,
}

impl Bench {
    fn new(freeze_after: Duration) -> Bench {
        let (tx, wake) = channel();
        let waker = Arc::new(move || {
            let _ = tx.send(());
        });
        let options = Options {
            page_processes: true,
            page_program: Some(env!("CARGO_BIN_EXE_leanium-page").into()),
            system_pressure: false,
            freeze_after,
            ..Options::default()
        };
        Bench { b: Browser::new(options, SIZE, 1.0, waker), pixels: vec![0; (SIZE.0 * SIZE.1) as usize], wake }
    }

    fn step(&mut self) {
        let _ = self.wake.recv_timeout(Duration::from_millis(5));
        self.b.update(Instant::now());
        if self.b.needs_frame() {
            self.b.draw(&mut self.pixels, Instant::now());
        }
    }

    fn until(&mut self, what: &str, mut done: impl FnMut(&mut Browser) -> bool) {
        let start = Instant::now();
        while !done(&mut self.b) {
            assert!(start.elapsed() < Duration::from_secs(20), "waiting for: {what}; {:?}", self.states());
            self.step();
        }
    }

    fn open(&mut self, url: &str, tab: bool) {
        if tab { self.b.open_tab(url, false, Instant::now()) } else { self.b.navigate(url, Instant::now()) }
        self.step();
        self.until("the page", |b| b.complete() && !b.loading());
    }

    fn show(&mut self, tab: usize) {
        self.b.select_tab(tab, Instant::now());
        self.step();
        self.until("the tab", |b| b.complete() && !b.loading());
    }

    fn click(&mut self, x: f32, y: f32) {
        self.b.pointer_moved(x, y + HEIGHT);
        self.b.pointer_pressed(Mods::default(), Instant::now());
        self.b.pointer_released(false, Instant::now());
    }

    fn eval(&mut self, js: &str) -> String {
        self.b.eval(js);
        let start = Instant::now();
        loop {
            if let Some(r) = self.b.take_evaluated() {
                return r.unwrap_or_else(|e| panic!("{js}: {e}"));
            }
            assert!(start.elapsed() < Duration::from_secs(20), "waiting for: {js}");
            self.step();
        }
    }

    /// Waits until a script says so.
    fn says(&mut self, js: &str, want: &str) {
        let start = Instant::now();
        while self.eval(js) != want {
            assert!(start.elapsed() < Duration::from_secs(20), "waiting for {want}: {js}");
        }
    }

    fn states(&self) -> Vec<&'static str> {
        self.b.tab_memory().iter().map(|t| t.state.name()).collect()
    }

    fn retire(&mut self, to: TabState) {
        let mut asked = Instant::now();
        self.b.retire(to);
        self.until(to.name(), |b| {
            // Something may still have been under way.
            if asked.elapsed() > Duration::from_millis(200) {
                asked = Instant::now();
                b.retire(to);
            }
            b.tab_memory()[0].state == to
        });
    }
}

const LONG: Duration = Duration::from_secs(3600);

#[test]
fn a_tab_stops_ends_and_comes_back() {
    let at = serve();
    let mut t = Bench::new(LONG);
    t.open(&format!("{at}/"), false);
    t.click(20.0, 20.0);
    t.says("c.checked", "true");
    t.eval("n = 7");
    t.until("its figures", |b| b.page_processes().0 == 1);
    // More than any process holds that has shown something.
    assert!(t.b.page_processes().1 > 1 << 20);
    t.open(&format!("{at}/other"), true);
    // What runs goes on where it was.
    t.retire(TabState::Frozen);
    t.show(0);
    assert_eq!((t.eval("n"), t.eval("c.checked")), ("7".into(), "true".into()));
    t.show(1);
    t.until("both figures", |b| b.page_processes().0 == 2);
    t.retire(TabState::Frozen);
    t.retire(TabState::Discarded);
    // The process has gone with the page.
    t.until("the end of the discarded process", |b| b.page_processes().0 == 1);
    t.show(0);
    assert_eq!(t.eval("n"), "1");
    // What the user has chosen is there again.
    t.says("c.checked", "true");
}

#[test]
fn typed_text_keeps_its_process() {
    let at = serve();
    let mut t = Bench::new(LONG);
    t.open(&format!("{at}/"), false);
    t.click(20.0, 80.0);
    let (key, mods) = parse_key("a").unwrap();
    t.b.key(&key, mods, Instant::now());
    t.b.key_up(&key, mods);
    t.says("i.value", "a");
    t.open(&format!("{at}/other"), true);
    t.b.retire(TabState::Discarded);
    t.b.retire(TabState::Frozen);
    let start = Instant::now();
    while start.elapsed() < Duration::from_millis(500) {
        t.step();
    }
    assert_eq!(t.states(), ["hidden", "active"]);
    t.show(0);
    assert_eq!(t.eval("i.value"), "a");
}

/// Others may wait for it.
#[test]
fn a_tab_that_holds_a_lock_goes_on() {
    let at = serve();
    let mut t = Bench::new(Duration::from_millis(200));
    t.open(&format!("{at}/"), false);
    t.eval("var free; navigator.locks.request('x', () => new Promise((ok) => free = ok)); setTimeout(() => free(), 3000); 0");
    t.says("typeof free", "function");
    t.open(&format!("{at}/other"), true);
    // Forced retirement must not strand the other tab either.
    t.b.retire(TabState::Frozen);
    t.b.retire(TabState::Discarded);
    // Both times after which others stop are over.
    let start = Instant::now();
    while start.elapsed() < Duration::from_millis(1000) {
        t.step();
        assert_eq!(t.states(), ["hidden", "active"]);
    }
    t.eval("navigator.locks.request('x', () => { document.title = 'mine'; }); 0");
    t.until("the lock", |b| b.title() == "mine");
    t.until("the one behind stops", |b| b.tab_memory()[0].state == TabState::Frozen);
}

/// Also one that was never seen.
#[test]
fn a_tab_stops_by_itself() {
    let at = serve();
    let mut t = Bench::new(Duration::from_millis(200));
    t.open(&format!("{at}/"), false);
    t.b.open_tab(&format!("{at}/other"), true, Instant::now());
    t.until("the tab behind is frozen", |b| b.tab_memory().get(1).is_some_and(|t| t.state == TabState::Frozen));
    t.show(1);
    assert_eq!(t.b.title(), "other");
    assert_eq!(t.eval("document.visibilityState"), "visible");
    t.until("the one that was left is, too", |b| b.tab_memory()[0].state == TabState::Frozen);
    // And a second time.
    t.show(0);
    assert_eq!(t.eval("n"), "1");
    t.show(1);
    t.until("again", |b| b.tab_memory()[0].state == TabState::Frozen);
}

#[test]
fn a_cancelled_start_is_counted_until_its_helper_exits() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let mut t = Bench::new(LONG);
    t.b.navigate(&format!("http://{}/", listener.local_addr().unwrap()), Instant::now());
    // The TCP connection can open but no document headers will arrive.
    t.until("a helper before the first document", |b| b.page_processes().0 == 1);
    assert!(t.b.loading());
    let at = serve();
    t.open(&format!("{at}/other"), false);
    drop(listener);
    t.until("only the replacement remains", |b| b.page_processes().0 == 1 && b.title() == "other");
    t.open("about:newtab", false);
    t.until("the last helper is gone", |b| b.page_processes().0 == 0);
}

#[test]
fn a_never_selected_tab_ages_from_its_first_load() {
    let at = serve();
    let mut t = Bench::new(Duration::from_millis(200));
    t.open(&at, false);
    t.b.open_tab(&format!("{at}/other"), true, Instant::now());
    t.until("frozen behind the first tab", |b| b.tab_memory()[1].state == TabState::Frozen);
    t.b.update(Instant::now() + LONG + Duration::from_secs(60));
    t.until("discarded without being shown", |b| b.tab_memory()[1].state == TabState::Discarded);
    t.show(1);
    assert_eq!(t.b.title(), "other");
}
