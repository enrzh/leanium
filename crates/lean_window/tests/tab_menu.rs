//! The menu of a tab, on a server of this machine.

use std::io::{Read, Write};
use std::net::TcpListener;
use std::sync::mpsc::{channel, Receiver};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use lean_window::input::{Key, Mods};
use lean_window::ui::{HEIGHT, ROW};
use lean_window::{Browser, Options};

/// Returns the address and the paths that were asked for.
fn serve() -> (String, Arc<Mutex<Vec<String>>>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let asked = Arc::new(Mutex::new(Vec::new()));
    let log = asked.clone();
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
            let body = format!("<!doctype html><title>{path}</title><p>x");
            log.lock().unwrap().push(path);
            let _ = write!(stream, "HTTP/1.1 200 OK\r\nContent-Type: text/html\r\nCache-Control: no-store\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len());
        }
    });
    (url, asked)
}

struct Bench {
    b: Browser,
    wake: Receiver<()>,
    pixels: Vec<u32>,
}

impl Bench {
    /// With these pages, each in a tab; the last one is in front.
    fn new(site: &str, pages: &[&str]) -> Bench {
        let (tx, wake) = channel();
        let waker = Arc::new(move || {
            let _ = tx.send(());
        });
        let mut t = Bench { b: Browser::new(Options::default(), (600, 400), 1.0, waker), wake, pixels: vec![0; 600 * 400] };
        for page in pages {
            t.b.open_tab(&format!("{site}{page}"), false, Instant::now());
            t.settle();
        }
        t
    }

    fn step(&mut self) {
        let _ = self.wake.recv_timeout(Duration::from_millis(5));
        self.b.update(Instant::now());
        if self.b.needs_frame() {
            self.b.draw(&mut self.pixels, Instant::now());
        }
    }

    fn settle(&mut self) {
        self.step();
        let start = Instant::now();
        while !self.b.settled() {
            assert!(start.elapsed() < Duration::from_secs(20), "waiting in {}", self.b.tabs_line());
            self.step();
        }
    }

    fn tabs(&self) -> Vec<String> {
        self.b.saved().tabs.into_iter().map(|t| t.title).collect()
    }

    /// Points at a tab.
    fn point(&mut self, tab: usize) {
        let wide = ((600.0 - 42.0) / self.b.tab_count().0 as f32).min(220.0);
        self.b.pointer_moved(4.0 + wide * tab as f32 + 30.0, 15.0);
    }

    /// Opens the menu of a tab. What cannot be chosen is in brackets.
    fn menu(&mut self, tab: usize) -> Vec<String> {
        self.point(tab);
        self.b.secondary(true, Mods::default(), Instant::now());
        self.b.secondary(false, Mods::default(), Instant::now());
        self.step();
        let all = self.b.menu().expect("a menu");
        all.into_iter().map(|(label, usable)| if usable { label } else { format!("({label})") }).collect()
    }

    fn choose(&mut self, tab: usize, label: &str) {
        self.menu(tab);
        assert!(self.b.choose_menu(label, Instant::now()), "{label}");
        assert!(self.b.menu().is_none());
        self.settle();
    }
}

#[test]
fn the_menu_of_a_tab_is_about_that_tab() {
    let (site, asked) = serve();
    let mut t = Bench::new(&site, &["/a", "/b", "/c"]);
    assert_eq!(
        t.menu(0),
        [
            "Reload",
            "Duplicate",
            "Pin Tab",
            "Mute Site",
            "Close Tab",
            "Close Other Tabs",
            "Close Tabs to the Right",
            "(Reopen Closed Tab)",
            "Add Tab to New Group"
        ]
    );
    assert_eq!(t.b.title(), "/c", "the one in front stays there");
    t.b.key(&Key::Escape, Mods::default(), Instant::now());
    assert!(t.b.menu().is_none());

    let count = |path: &str| asked.lock().unwrap().iter().filter(|p| *p == path).count();
    t.choose(0, "Reload");
    assert_eq!((count("/a"), count("/c"), t.b.title()), (2, 1, "/c"));

    // The tab may be elsewhere, or gone, by the time that something is chosen.
    t.menu(1);
    t.b.move_tab(0);
    assert_eq!(t.tabs(), ["/c", "/a", "/b"]);
    assert!(t.b.choose_menu("Close Tab", Instant::now()));
    assert_eq!(t.tabs(), ["/c", "/a"]);
    t.menu(1);
    t.b.close_tab(1, Instant::now());
    t.step();
    assert!(t.b.menu().is_none());
}

#[test]
fn tabs_are_doubled_closed_and_opened_again() {
    let (site, _) = serve();
    let mut t = Bench::new(&site, &["/a", "/b", "/c"]);
    t.b.select_tab(0, Instant::now());
    t.b.navigate(&format!("{site}/a2"), Instant::now());
    t.settle();
    t.b.select_tab(2, Instant::now());
    t.settle();

    // With the pointer: the second entry, below the bars.
    t.menu(0);
    t.b.pointer_moved(60.0, HEIGHT + 1.5 * ROW);
    t.b.pointer_pressed(Mods::default(), Instant::now());
    t.b.pointer_released(false, Instant::now());
    t.settle();
    assert_eq!((t.tabs(), t.b.title()), (["/a2", "/a2", "/b", "/c"].map(String::from).to_vec(), "/a2"));
    t.b.traverse(-1, Instant::now());
    t.settle();
    assert_eq!(t.tabs(), ["/a2", "/a", "/b", "/c"], "with a history of its own");

    t.b.select_tab(3, Instant::now());
    t.choose(1, "Close Tabs to the Right");
    assert_eq!((t.tabs(), t.b.title()), (["/a2", "/a"].map(String::from).to_vec(), "/a"));
    t.choose(0, "Reopen Closed Tab");
    t.choose(0, "Reopen Closed Tab");
    assert_eq!((t.tabs(), t.b.title()), (["/a2", "/a", "/b", "/c"].map(String::from).to_vec(), "/c"));

    t.choose(2, "Close Other Tabs");
    assert_eq!((t.tabs(), t.b.title()), (vec!["/b".to_owned()], "/b"));
    assert_eq!(
        t.menu(0)[5..],
        [
            "(Close Other Tabs)",
            "(Close Tabs to the Right)",
            "Reopen Closed Tab",
            "Add Tab to New Group"
        ]
    );
    assert!(!t.b.wants_quit());
    assert!(t.b.choose_menu("Close Tab", Instant::now()));
    assert!(t.b.wants_quit(), "the window goes with the last one");
}

#[cfg(target_os = "macos")]
#[test]
fn control_and_a_click_open_it_too() {
    let (site, _) = serve();
    let mut t = Bench::new(&site, &["/a", "/b"]);
    t.point(0);
    t.b.pointer_pressed(Mods { ctrl: true, ..Mods::default() }, Instant::now());
    t.b.pointer_released(false, Instant::now());
    t.step();
    assert!(t.b.menu().is_some_and(|m| m[1].0 == "Duplicate"));
    assert_eq!(t.b.title(), "/b");
}
