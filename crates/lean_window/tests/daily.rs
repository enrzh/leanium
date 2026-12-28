//! What is there again: closed tabs, the tabs of a window that was cut off, and pages that
//! were seen. All of it on a server of this machine, with profiles that go away again.

use std::io::{Read, Write};
use std::net::TcpListener;
use std::path::PathBuf;
use std::sync::mpsc::{channel, Receiver};
use std::sync::Arc;
use std::time::{Duration, Instant};

use lean_net::{OnLocked, Profile, ProfileOptions};
use lean_window::input::{parse_key, Key, Mods};
use lean_window::{Browser, Options};

struct Dir(PathBuf);

impl Dir {
    fn new(name: &str) -> Dir {
        let dir = std::env::temp_dir().join(format!("lean_window-daily-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        Dir(dir)
    }

    /// The profile, once the last browser has let go of it.
    fn profile(&self) -> Option<Profile> {
        let start = Instant::now();
        loop {
            let options = ProfileOptions { on_locked: OnLocked::Fail, ..ProfileOptions::default() };
            match Profile::open_with(&self.0, options) {
                Ok(p) => return Some(p),
                Err(e) => assert!(start.elapsed() < Duration::from_secs(20), "{e}"),
            }
            std::thread::sleep(Duration::from_millis(10));
        }
    }
}

impl Drop for Dir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// Answers any path with a page that has it as its title.
fn serve() -> String {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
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
            let body = format!("<!doctype html><title>page {path}</title><body style='margin:0;height:3000px'>x");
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
    fn new(profile: Option<Profile>) -> Bench {
        let (tx, wake) = channel();
        let waker = Arc::new(move || {
            let _ = tx.send(());
        });
        Bench { b: Browser::new(Options { profile, ..Options::default() }, (600, 400), 1.0, waker), wake, pixels: vec![0; 600 * 400] }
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

    fn tab(&mut self, url: &str) {
        self.b.open_tab(url, false, Instant::now());
        self.settle();
    }

    fn key(&mut self, name: &str) {
        let name = if cfg!(target_os = "macos") { name.to_owned() } else { name.replace("cmd", "ctrl") };
        let (key, mods) = parse_key(&name).unwrap();
        self.b.key(&key, mods, Instant::now());
    }

    fn write(&mut self, text: &str) {
        for c in text.chars() {
            self.b.key(&Key::Text(c.into()), Mods::default(), Instant::now());
        }
    }
}

#[test]
fn closed_tabs_come_back_one_by_one() {
    let site = serve();
    let mut t = Bench::new(None);
    t.open(&format!("{site}/a"));
    t.tab(&format!("{site}/b"));
    t.open(&format!("{site}/b2"));
    t.b.scroll_to(500.0, Instant::now());
    t.settle();
    t.tab(&format!("{site}/c"));
    t.tab("about:newtab");
    t.b.close_tab(3, Instant::now());
    t.b.close_tab(1, Instant::now());
    t.b.close_tab(1, Instant::now());
    t.settle();
    assert_eq!(t.b.tab_count().0, 1);

    t.key("cmd+shift+t");
    t.settle();
    assert_eq!(t.b.title(), "page /c", "an empty tab is not worth it");
    t.key("cmd+shift+t");
    t.settle();
    assert_eq!((t.b.title(), t.b.scroll().0 .1), ("page /b2", 500.0));
    let order: Vec<String> = t.b.saved().tabs.into_iter().map(|t| t.title).collect();
    assert_eq!(order, ["page /a", "page /b2", "page /c"], "at its old place");
    t.b.traverse(-1, Instant::now());
    t.settle();
    assert_eq!(t.b.title(), "page /b", "with its history");
    t.key("cmd+shift+t");
    assert_eq!(t.b.tab_count().0, 3);
    assert!(t.b.window_title().contains("no closed tab"), "{}", t.b.window_title());

    // What was deleted does not come back.
    t.b.close_tab(0, Instant::now());
    t.b.clear_data();
    t.key("cmd+shift+t");
    assert_eq!(t.b.tab_count().0, 2);
}

#[test]
fn tabs_come_back_after_an_end_that_nobody_wanted() {
    let (site, dir) = (serve(), Dir::new("cut"));
    let own = |name: &str| dir.0.join(format!("own-{name}"));
    let mut t = Bench::new(dir.profile());
    t.open(&format!("{site}/a"));
    t.tab(&format!("{site}/b"));
    // It is written without anybody doing something.
    let start = Instant::now();
    let two = |b: &[u8]| b.windows(2).any(|w| w == b"/a") && b.windows(2).any(|w| w == b"/b");
    while !std::fs::read(own("session")).is_ok_and(|b| two(&b)) {
        assert!(start.elapsed() < Duration::from_secs(10), "the list is not written");
        let at = t.b.next_wakeup(Instant::now()).expect("it wants to be woken");
        std::thread::sleep(at.saturating_duration_since(Instant::now()).min(Duration::from_millis(50)));
        t.step();
    }
    let (session, mark) = (std::fs::read(own("session")).unwrap(), std::fs::read(own("running")).unwrap());
    drop(t);
    assert!(!own("running").exists(), "this end was wanted");

    // The next window begins empty, and has them if asked.
    let mut t = Bench::new(dir.profile());
    assert_eq!(t.b.tab_count().0, 0);
    t.tab("about:newtab");
    t.key("cmd+shift+t");
    t.settle();
    assert_eq!((t.b.tab_count().0, t.b.title()), (2, "page /b"));
    drop(t);

    // As a power cut leaves it.
    std::fs::write(own("session"), session).unwrap();
    std::fs::write(own("running"), mark).unwrap();
    let mut t = Bench::new(dir.profile());
    t.settle();
    assert_eq!((t.b.tab_count().0, t.b.title()), (2, "page /b"));
}

#[test]
fn pages_that_were_seen_are_found_again() {
    let (site, dir) = (serve(), Dir::new("seen"));
    let mut t = Bench::new(dir.profile());
    t.open(&format!("{site}/first"));
    t.open(&format!("{site}/second"));
    drop(t);

    let mut t = Bench::new(dir.profile());
    t.tab("about:newtab");
    let host = site.trim_start_matches("http://").to_owned();
    // The rest of the host is written for the user, and Backspace takes it away.
    t.write("127");
    assert_eq!(t.b.address(), host);
    t.key("Backspace");
    assert_eq!(t.b.address(), "127");
    t.write(".");
    assert_eq!(t.b.address(), host);
    t.key("Enter");
    t.settle();
    assert_eq!(t.b.title(), "page /");
    // Any word of the title will do.
    t.key("cmd+l");
    t.write("second");
    t.key("Down");
    t.key("Enter");
    t.settle();
    assert_eq!(t.b.title(), "page /second");

    t.key("cmd+y");
    t.settle();
    assert_eq!((t.b.title(), t.b.url()), ("History", "about:history"));
    t.b.ask_contains("page /first");
    let start = Instant::now();
    let found = loop {
        t.step();
        if let Some(found) = t.b.take_contains() {
            break found;
        }
        assert!(start.elapsed() < Duration::from_secs(20));
    };
    assert!(found);
    // Without a word all of it goes, also from the disk.
    t.b.clear_data();
    drop(t);
    assert!(!dir.0.join("own-visits").exists());
    let mut t = Bench::new(dir.profile());
    t.tab("about:newtab");
    t.write("127");
    assert_eq!(t.b.address(), "127");
}

#[test]
fn a_tab_goes_with_the_pointer() {
    let site = serve();
    let mut t = Bench::new(None);
    t.open(&format!("{site}/a"));
    t.tab(&format!("{site}/b"));
    t.tab(&format!("{site}/c"));
    let order = |t: &Bench| -> Vec<String> { t.b.saved().tabs.into_iter().map(|t| t.title).collect() };
    // 600 px for three tabs of 186.
    t.b.pointer_moved(30.0, 10.0);
    t.b.pointer_pressed(Mods::default(), Instant::now());
    t.b.pointer_moved(36.0, 10.0);
    assert_eq!(order(&t), ["page /a", "page /b", "page /c"], "a hand is never quite still");
    t.b.pointer_moved(500.0, 10.0);
    assert_eq!(order(&t), ["page /b", "page /c", "page /a"]);
    t.b.pointer_moved(250.0, 60.0);
    t.b.pointer_released(false, Instant::now());
    t.b.pointer_moved(30.0, 10.0);
    assert_eq!(order(&t), ["page /b", "page /a", "page /c"]);
    t.settle();
    assert_eq!(t.b.title(), "page /a", "it stays in front");
    // The middle button closes the one under it.
    t.b.middle_pressed(Instant::now());
    assert_eq!(order(&t), ["page /a", "page /c"]);
    t.key("cmd+shift+]");
    t.settle();
    assert_eq!(t.b.title(), "page /c");
}

/// Something that never ends, asked for by the user.
#[test]
fn files_that_are_arriving_hold_the_window_once() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}/big", listener.local_addr().unwrap());
    std::thread::spawn(move || {
        let mut open = Vec::new();
        for mut stream in listener.incoming().flatten() {
            let _ = stream.read(&mut [0; 2048]);
            let head = "HTTP/1.1 200 OK\r\nContent-Type: application/octet-stream\r\nContent-Disposition: attachment; filename=big\r\nContent-Length: 1000000\r\n\r\nxx";
            let _ = stream.write_all(head.as_bytes());
            open.push(stream);
        }
    });
    let dir = Dir::new("files");
    std::fs::create_dir_all(&dir.0).unwrap();
    let mut t = Bench::new(None);
    let (tx, wake) = channel();
    let waker = Arc::new(move || {
        let _ = tx.send(());
    });
    t.b = Browser::new(Options { downloads: Some(dir.0.clone()), ..Options::default() }, (600, 400), 1.0, waker);
    t.wake = wake;
    t.b.open_tab(&url, false, Instant::now());
    let start = Instant::now();
    while t.b.downloads().running() == 0 {
        assert!(start.elapsed() < Duration::from_secs(20), "{:?}", t.b.downloads().rows());
        t.step();
    }
    let now = Instant::now();
    assert!(t.b.minds_quitting() && !t.b.may_close(now));
    assert!(t.b.window_title().contains("still arriving"), "{}", t.b.window_title());
    assert_eq!(t.b.downloads().running(), 1, "it goes on");
    assert!(t.b.may_close(now + Duration::from_secs(1)), "he has been told");
}

#[test]
fn last_hour_only_removes_recent_history() {
    let dir = Dir::new("last-hour");
    let profile = dir.profile().unwrap();
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs();
    let visits = format!("leanium-visits 1\n{}\t1\thttps://a.test/old\tOlder\n{now}\t1\thttps://a.test/new\tRecent\n", now - 7200);
    profile.write_own("visits", visits.as_bytes()).unwrap();
    let zoom = b"leanium-zoom 1\n150 a.test\n";
    profile.write_own("zoom", zoom).unwrap();
    let site = lean_style::Url::parse("https://a.test/").unwrap();
    assert!(profile.cookie_jar().set_from_script(&site, "keep=1"));
    let mut t = Bench::new(Some(profile.clone()));
    t.open("about:newtab");
    t.key("cmd+shift+Backspace");
    assert!(t.b.choose_menu("Delete data", Instant::now()));
    let left = String::from_utf8(profile.read_own("visits", 4096).unwrap()).unwrap();
    assert!(left.contains("/old") && !left.contains("/new"));
    assert_eq!(profile.read_own("zoom", 4096).unwrap(), zoom);
    assert_eq!(
        profile.cookie_jar().cookies_for_script(&site).as_deref(),
        Some("keep=1")
    );
}
