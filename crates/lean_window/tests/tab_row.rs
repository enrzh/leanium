//! Tabs that are pinned, silenced, and go from window to window, on a server of this machine.

use std::io::{Read, Write};
use std::net::TcpListener;
use std::sync::mpsc::{channel, Receiver};
use std::sync::Arc;
use std::time::{Duration, Instant};

use lean_window::input::{parse_key, Mods};
use lean_window::recover::Saved;
use lean_window::ui::Sound;
use lean_window::{Browser, Options, Wish};

/// Each page has its path as its title, and changes it when it is clicked.
fn serve() -> String {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    std::thread::spawn(move || {
        for mut stream in listener.incoming().flatten() {
            let mut head = [0; 4096];
            let n = stream.read(&mut head).unwrap_or(0);
            let head = String::from_utf8_lossy(&head[..n]).into_owned();
            let path = head.split(' ').nth(1).unwrap_or("").to_owned();
            let body = format!("<!doctype html><title>{path}</title><body onclick=\"document.title+='!'\"><p style='height:200px'>x");
            let _ = write!(stream, "HTTP/1.1 200 OK\r\nContent-Type: text/html\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len());
        }
    });
    url
}

struct Bench {
    b: Browser,
    pixels: Vec<u32>,
}

/// The windows of a program, which are woken together.
struct Desk {
    wake: Receiver<()>,
    all: Vec<Bench>,
}

impl Desk {
    fn new(site: &str, pages: &[&str]) -> Desk {
        let (tx, wake) = channel();
        let waker = Arc::new(move || {
            let _ = tx.send(());
        });
        let b = Browser::new(Options { windows: true, ..Options::default() }, (600, 400), 1.0, waker);
        let mut desk = Desk { wake, all: vec![Bench { b, pixels: vec![0; 600 * 400] }] };
        for page in pages {
            desk.all[0].b.open_tab(&format!("{site}{page}"), false, Instant::now());
            desk.settle();
        }
        desk
    }

    fn open(&mut self, wish: Wish) {
        let b = self.all[0].b.house().open(wish, (600, 400), 1.0);
        self.all.push(Bench { b, pixels: vec![0; 600 * 400] });
        self.settle();
    }

    fn step(&mut self) {
        let _ = self.wake.recv_timeout(Duration::from_millis(5));
        for t in &mut self.all {
            t.b.update(Instant::now());
            if t.b.needs_frame() {
                t.b.draw(&mut t.pixels, Instant::now());
            }
        }
    }

    fn until(&mut self, what: &str, done: impl Fn(&Desk) -> bool) {
        let start = Instant::now();
        while !done(self) {
            let tabs: Vec<String> = self.all.iter().map(|t| t.b.tabs_line()).collect();
            assert!(start.elapsed() < Duration::from_secs(20), "waiting for: {what} in {tabs:?}");
            self.step();
        }
    }

    fn settle(&mut self) {
        self.step();
        self.until("settled", |d| d.all.iter().all(|t| t.b.settled()));
    }

    fn tabs(&self, window: usize) -> Vec<String> {
        self.all[window].b.saved().tabs.into_iter().map(|t| t.title).collect()
    }

    fn choose(&mut self, window: usize, label: &str) {
        let name = if cfg!(target_os = "macos") { "cmd+alt+t" } else { "ctrl+alt+t" };
        let (key, mods) = parse_key(name).unwrap();
        self.all[window].b.key(&key, mods, Instant::now());
        assert!(self.all[window].b.choose_menu(label, Instant::now()), "{label} in {:?}", self.all[window].b.menu());
        self.step();
    }

    fn click(&mut self, window: usize, x: f32, y: f32) {
        let b = &mut self.all[window].b;
        b.pointer_moved(x, y);
        b.pointer_pressed(Mods::default(), Instant::now());
        b.pointer_released(false, Instant::now());
        self.step();
    }

    /// Takes the tab in front, which begins at `x`, and lets go of it far below the row.
    fn pull_out(&mut self, window: usize, x: f32) {
        let b = &mut self.all[window].b;
        b.pointer_moved(x + 20.0, 15.0);
        b.pointer_pressed(Mods::default(), Instant::now());
        b.pointer_moved(x + 60.0, 200.0);
    }
}

#[test]
fn pinned_tabs_stay_in_front_and_come_back() {
    let site = serve();
    let mut d = Desk::new(&site, &["/a", "/b", "/c"]);
    d.choose(0, "Pin Tab");
    assert_eq!((d.tabs(0), d.all[0].b.title()), (["/c", "/a", "/b"].map(String::from).to_vec(), "/c"));
    d.all[0].b.move_tab(2);
    assert_eq!(d.tabs(0)[0], "/c", "it stays among its kind");
    d.all[0].b.open_tab(&format!("{site}/d"), false, Instant::now());
    d.settle();
    d.all[0].b.move_tab(0);
    assert_eq!(d.tabs(0), ["/c", "/d", "/a", "/b"]);
    d.choose(0, "Close Other Tabs");
    assert_eq!(d.tabs(0), ["/c", "/d"]);

    let pinned = |s: &Saved| s.tabs.iter().map(|t| t.pinned).collect::<Vec<_>>();
    assert_eq!(pinned(&d.all[0].b.saved()), [true, false]);
    assert_eq!(pinned(&Saved::receive(&d.all[0].b.saved().to_bytes()[..])), [true, false]);
    d.all[0].b.select_tab(0, Instant::now());
    d.choose(0, "Unpin Tab");
    assert_eq!(pinned(&d.all[0].b.saved()), [false, false]);
}

#[test]
fn a_tab_that_is_heard_has_a_sign_and_can_be_silenced() {
    let site = serve();
    let mut d = Desk::new(&site, &["/a", "/b"]);
    assert_eq!(d.all[0].b.sounds(), [Sound::None, Sound::None]);
    let page = d.all[0].b.saved().tabs[0].pages[0];
    // As the loudspeaker does it.
    lean_sys::sound::note(page, Instant::now());
    d.step();
    assert_eq!(d.all[0].b.sounds(), [Sound::On, Sound::None]);
    assert!(d.all[0].b.next_wakeup(Instant::now()).is_some_and(|at| at < Instant::now() + Duration::from_secs(3)));

    // The sign is left of the cross.
    d.click(0, 4.0 + 220.0 - 33.0, 15.0);
    assert_eq!((d.all[0].b.sounds()[0], d.all[0].b.title()), (Sound::Muted, "/b"), "the tab does not come to the front");
    assert!(lean_sys::sound::is_muted(page));
    assert_eq!(d.all[0].b.sounds(), [Sound::Muted, Sound::Muted]);
    d.all[0].b.open_tab(&format!("{site}/third"), true, Instant::now());
    d.settle();
    assert_eq!(d.all[0].b.sounds(), [Sound::Muted; 3]);
    d.all[0].b.navigate("about:blank", Instant::now());
    d.settle();
    assert_eq!(d.all[0].b.sounds(), [Sound::Muted, Sound::None, Sound::Muted]);
    // The next page is silent, too.
    d.all[0].b.select_tab(0, Instant::now());
    d.all[0].b.navigate(&format!("{site}/c"), Instant::now());
    d.settle();
    let next = d.all[0].b.saved().tabs[0].pages[0];
    assert!(next != page && lean_sys::sound::is_muted(next) && !lean_sys::sound::is_muted(page));
    d.choose(0, "Unmute Site");
    assert!(!lean_sys::sound::is_muted(next));
    assert_eq!(d.all[0].b.sounds()[0], Sound::None);
}

#[test]
fn a_tab_gets_a_window_and_goes_back_with_all_that_it_has() {
    let site = serve();
    let mut d = Desk::new(&site, &["/a", "/b"]);
    d.click(0, 50.0, 200.0);
    d.until("the click", |d| d.all[0].b.title() == "/b!");
    let page = d.all[0].b.saved().tabs[1].pages[0];

    d.pull_out(0, 4.0 + 220.0);
    let (escape, mods) = parse_key("escape").unwrap();
    d.all[0].b.key(&escape, mods, Instant::now());
    d.all[0].b.pointer_released(false, Instant::now());
    assert!(d.all[0].b.take_thrown().is_none(), "Escape has it stay");

    d.pull_out(0, 4.0 + 220.0);
    d.all[0].b.pointer_released(false, Instant::now());
    let thrown = d.all[0].b.take_thrown().expect("a tab for another window");
    assert_eq!(thrown.at, Some((284.0, 200.0)));
    let wish = d.all[0].b.part_with(&thrown, None, Instant::now()).expect("a window");
    // It goes on meanwhile.
    d.step();
    d.open(wish);
    assert_eq!((d.tabs(0), d.tabs(1)), (vec!["/a".to_owned()], vec!["/b!".to_owned()]));
    assert_eq!(d.all[1].b.saved().tabs[0].pages[0], page, "it was not loaded anew");
    d.click(1, 50.0, 200.0);
    d.until("another click", |d| d.all[1].b.title() == "/b!!");

    d.choose(1, "Move Tab to Other Window");
    let thrown = d.all[1].b.take_thrown().expect("a tab for the other window");
    let [first, second] = &mut d.all[..] else { panic!("two windows") };
    assert!(second.b.hand_tab(&thrown, &mut first.b, Some(5.0), Instant::now()));
    assert!(second.b.wants_quit(), "that was its last one");
    let mut second = d.all.remove(1);
    second.b.close();
    d.settle();
    assert_eq!((d.tabs(0), d.all[0].b.title()), (["/b!!", "/a"].map(String::from).to_vec(), "/b!!"));
}

#[test]
fn no_tab_goes_from_a_private_window_or_to_one() {
    let site = serve();
    let mut d = Desk::new(&site, &["/a", "/b"]);
    d.open(Wish::fresh(true));
    d.all[1].b.open_tab(&format!("{site}/secret"), false, Instant::now());
    d.settle();
    for (from, to) in [(0, 1), (1, 0)] {
        d.pull_out(from, 4.0 + 220.0);
        d.all[from].b.pointer_released(false, Instant::now());
        let thrown = d.all[from].b.take_thrown().expect("a tab");
        let before = (d.tabs(0), d.tabs(1));
        let [a, b] = d.all.get_disjoint_mut([from, to]).unwrap();
        assert!(!a.b.may_give_to(&b.b) && !a.b.hand_tab(&thrown, &mut b.b, None, Instant::now()));
        assert_eq!((d.tabs(0), d.tabs(1)), before);
    }
    // One of its own it can have.
    d.pull_out(1, 4.0 + 220.0);
    d.all[1].b.pointer_released(false, Instant::now());
    let thrown = d.all[1].b.take_thrown().expect("a tab");
    let wish = d.all[1].b.part_with(&thrown, None, Instant::now()).expect("a window");
    assert!(wish.is_private());
}

#[test]
fn a_tab_is_not_lost_when_there_is_no_window_for_it() {
    let site = serve();
    let mut d = Desk::new(&site, &["/a", "/b"]);
    d.click(0, 50.0, 200.0);
    d.until("the click", |d| d.all[0].b.title() == "/b!");
    let page = d.all[0].b.saved().tabs[1].pages[0];
    d.choose(0, "Move Tab to New Window");
    let wish = d.all[0].b.take_wish().expect("a window");
    assert_eq!(d.tabs(0), ["/a"]);
    d.all[0].b.take_back(wish, Instant::now());
    d.settle();
    assert_eq!((d.tabs(0), d.all[0].b.title()), (["/a", "/b!"].map(String::from).to_vec(), "/b!"));
    assert_eq!(d.all[0].b.saved().tabs[1].pages[0], page, "it was not loaded anew");
    d.click(0, 50.0, 200.0);
    d.until("another click", |d| d.all[0].b.title() == "/b!!");

    // Nobody is there who could have it: it can be opened again.
    d.choose(0, "Move Tab to New Window");
    let wish = d.all[0].b.take_wish().expect("a window");
    d.all[0].b.house().keep_unopened(wish);
    assert_eq!(d.tabs(0), ["/a"]);
    d.all[0].b.reopen_tab(Instant::now());
    let wish = d.all[0].b.take_wish().expect("the window that was not opened");
    d.open(wish);
    assert_eq!(d.all[1].b.url(), format!("{site}/b"));
}
