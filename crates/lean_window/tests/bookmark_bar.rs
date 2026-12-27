//! The star, the bookmark bar and the list of bookmarks, on a server of this machine.

use std::io::{Read, Write};
use std::net::TcpListener;
use std::sync::mpsc::{channel, Receiver};
use std::sync::Arc;
use std::time::{Duration, Instant};

use lean_window::input::{parse_key, Mods};
use lean_window::ui::{HEIGHT, MARKS};
use lean_window::{Browser, Options};

/// Each page has its path as its title.
fn serve() -> String {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    std::thread::spawn(move || {
        for mut stream in listener.incoming().flatten() {
            let mut head = [0; 4096];
            let n = stream.read(&mut head).unwrap_or(0);
            let head = String::from_utf8_lossy(&head[..n]).into_owned();
            let path = head.split(' ').nth(1).unwrap_or("").trim_start_matches('/').to_owned();
            let body = format!("<!doctype html><title>{path}</title><p>x");
            let _ = write!(stream, "HTTP/1.1 200 OK\r\nContent-Type: text/html\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len());
        }
    });
    url
}

struct Bench {
    b: Browser,
    wake: Receiver<()>,
    pixels: Vec<u32>,
}

impl Bench {
    fn new(options: Options) -> Bench {
        let (tx, wake) = channel();
        let waker = Arc::new(move || {
            let _ = tx.send(());
        });
        Bench { b: Browser::new(options, (600, 400), 1.0, waker), wake, pixels: vec![0; 600 * 400] }
    }

    fn step(&mut self) {
        let _ = self.wake.recv_timeout(Duration::from_millis(5));
        self.b.update(Instant::now());
        if self.b.needs_frame() {
            self.b.draw(&mut self.pixels, Instant::now());
        }
    }

    fn until(&mut self, what: &str, done: impl Fn(&Browser) -> bool) {
        let start = Instant::now();
        while !done(&self.b) {
            assert!(start.elapsed() < Duration::from_secs(20), "waiting for: {what}; {} in {}", self.b.title(), self.b.tabs_line());
            self.step();
        }
    }

    fn settle(&mut self) {
        self.step();
        self.until("settled", Browser::settled);
    }

    fn open(&mut self, url: &str) {
        self.b.navigate(url, Instant::now());
        self.settle();
    }

    fn key(&mut self, name: &str) {
        let name = if cfg!(target_os = "macos") { name.to_owned() } else { name.replace("cmd", "ctrl") };
        let (key, mods) = parse_key(&name).unwrap();
        self.b.key(&key, mods, Instant::now());
    }

    fn click(&mut self, x: f32, y: f32) {
        self.b.pointer_moved(x, y);
        self.b.pointer_pressed(Mods::default(), Instant::now());
        self.b.pointer_released(false, Instant::now());
        self.step();
    }

    /// Clicks the link with this text on the page in front.
    fn link(&mut self, text: &str) {
        self.b.find_link(text);
        let start = Instant::now();
        let r = loop {
            if let Some(found) = self.b.take_found_link() {
                break found.unwrap_or_else(|| panic!("no link {text}"));
            }
            assert!(start.elapsed() < Duration::from_secs(20), "no answer");
            self.step();
        };
        let by = self.b.enlarged();
        let ((dx, dy), _) = self.b.scroll();
        self.click((r.x + 4.0 - dx) * by, (r.y + r.height / 2.0 - dy) * by + self.b.top());
    }

    fn marks_menu(&mut self) {
        self.b.pointer_moved(590.0, HEIGHT + 14.0);
        self.b.secondary(true, Mods::default(), Instant::now());
        self.b.secondary(false, Mods::default(), Instant::now());
    }

    fn menu(&self) -> Vec<String> {
        self.b.menu().expect("a menu").into_iter().map(|e| e.0).collect()
    }
}

/// The middle of the star.
const STAR: (f32, f32) = (600.0 - 8.0 - 14.0, HEIGHT - 20.0);

#[test]
fn the_star_keeps_a_page_and_lets_it_go() {
    let site = serve();
    let mut t = Bench::new(Options::default());
    t.open(&format!("{site}/one"));
    t.click(STAR.0, STAR.1);
    assert!(t.b.menu().is_none(), "it is kept at once");
    t.click(STAR.0, STAR.1);
    assert_eq!(t.menu(), ["Edit Bookmark", "Remove Bookmark", "All Bookmarks"]);
    // By keyboard.
    t.key("down");
    t.key("down");
    t.key("enter");
    t.step();
    t.click(STAR.0, STAR.1);
    assert!(t.b.menu().is_none(), "it was gone, and is kept again");
}

#[test]
fn the_bar_is_there_when_the_user_wants_it() {
    let site = serve();
    let mut t = Bench::new(Options::default());
    t.open(&format!("{site}/one"));
    t.key("cmd+d");
    let high = t.b.page_area().h;
    assert_eq!(t.b.top(), HEIGHT);
    t.key("cmd+d");
    assert_eq!(t.menu()[0], "Edit Bookmark");
    t.key("escape");
    t.key("cmd+shift+b");
    t.settle();
    assert_eq!((t.b.top(), t.b.page_area().h), (HEIGHT + MARKS, high - MARKS as i32));

    t.open(&format!("{site}/two"));
    t.click(20.0, HEIGHT + 14.0);
    t.settle();
    assert_eq!(t.b.title(), "one");

    // More than there is room for.
    for i in 0..30 {
        t.open(&format!("{site}/a-long-title-{i}"));
        t.key("cmd+d");
    }
    t.step();
    t.click(600.0 - 8.0 - 14.0, HEIGHT + 14.0);
    let rest = t.menu();
    assert!(rest.len() > 5 && rest.iter().all(|l| l != "one"), "{rest:?}");
    assert_eq!(rest.last().unwrap(), "All Bookmarks");
}

#[test]
fn bookmarks_are_put_in_order_by_dragging() {
    let site = serve();
    let mut t = Bench::new(Options::default());
    for page in ["one", "two", "three"] {
        t.open(&format!("{site}/{page}"));
        t.key("cmd+d");
    }
    t.key("cmd+shift+b");
    t.settle();
    let y = HEIGHT + 14.0;
    let drag = |t: &mut Bench, from: f32, to: (f32, f32), escape: bool| {
        t.b.pointer_moved(from, y);
        t.b.pointer_pressed(Mods::default(), Instant::now());
        t.b.pointer_moved((from + to.0) / 2.0, y);
        t.step();
        t.b.pointer_moved(to.0, to.1);
        t.step();
        if escape {
            t.key("escape");
        }
        t.b.pointer_released(false, Instant::now());
        t.step();
    };
    let order = |t: &mut Bench| {
        t.marks_menu();
        let all = t.menu()[..3].join(" ");
        t.key("escape");
        all
    };
    // The first one behind the last.
    drag(&mut t, 14.0, (300.0, y), false);
    assert_eq!(order(&mut t), "two three one");
    assert_eq!(t.b.title(), "three", "it is not opened");
    drag(&mut t, 14.0, (300.0, y), true);
    assert_eq!(order(&mut t), "two three one");
    drag(&mut t, 14.0, (300.0, 300.0), false);
    assert_eq!(order(&mut t), "two three one");
    // A click opens what is there now.
    t.click(14.0, y);
    t.settle();
    assert_eq!(t.b.title(), "two");
}

#[test]
fn a_bookmark_is_changed_and_removed_in_the_list() {
    let site = serve();
    let mut t = Bench::new(Options::default());
    t.open(&format!("{site}/one"));
    t.key("cmd+d");
    t.open("about:bookmarks");
    t.link("Edit");
    t.settle();
    assert_eq!(t.b.title(), "Edit bookmark");
    // The first field is that of the name, the third that of the folder.
    t.key("tab");
    t.key("end");
    t.key("x");
    t.key("tab");
    t.key("tab");
    t.key("w");
    t.key("enter");
    t.until("the list", |b| b.title() == "Bookmarks");
    t.settle();
    t.key("cmd+shift+b");
    t.settle();
    t.marks_menu();
    assert_eq!(t.menu()[0], "w \u{25b8}");
    assert!(t.b.choose_menu("w", Instant::now()));
    assert_eq!(t.menu()[0], "onex");
    t.key("escape");
    t.link("Remove");
    t.settle();
    t.marks_menu();
    assert_eq!(t.menu(), ["All Bookmarks", "Hide Bookmark Bar"]);
}

#[test]
fn a_page_cannot_change_bookmarks() {
    let site = serve();
    let mut t = Bench::new(Options::default());
    t.open(&format!("{site}/one"));
    t.key("cmd+d");
    // The address leads nowhere if it does not come from the list.
    t.b.navigate("https://settings.leanium.invalid/?remove-bookmark=x&bookmark-bar=on", Instant::now());
    t.step();
    assert_eq!(t.b.top(), HEIGHT);
}

#[test]
fn shortcuts_save_tabs_together_and_show_the_manager() {
    let site = serve();
    let mut t = Bench::new(Options::default());
    for name in ["one", "two", "three", "four"] {
        t.b.open_tab(&format!("{site}/{name}"), false, Instant::now());
        t.settle();
    }
    t.key("cmd+shift+d");
    t.key("cmd+shift+b");
    t.settle();
    t.click(20.0, HEIGHT + 14.0);
    assert_eq!(t.menu(), ["one", "two", "three", "four", "All Bookmarks"]);
    t.key("escape");
    t.key("cmd+shift+b");
    t.settle();
    assert_eq!(t.b.top(), HEIGHT);
    t.key("cmd+alt+b");
    t.until("manager", |b| b.title() == "Bookmarks");
}
