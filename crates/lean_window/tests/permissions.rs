//! What a page may do only if the user says so, with and without page processes. The
//! clipboard and the notifications are those of the test, not of the user.
#![cfg(target_os = "macos")]

use std::io::{Read, Write};
use std::net::TcpListener;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{channel, Receiver};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use lean_net::{OnLocked, Profile, ProfileOptions};
use lean_window::input::{parse_key, Mods};
use lean_window::ui::HEIGHT;
use lean_window::{Browser, Notifier, Options, Pasteboard};

const SIZE: (u32, u32) = (700, 300);

const PAGE: &str = "<!doctype html><title>-</title><style>*{margin:0;border:0}button{display:block;width:200px;height:50px}</style>
<button id=c>clipboard</button><button id=n>notifications</button><button id=s>show</button><button id=t>late</button>
<script>
let count = 0;
const say = (what) => document.title = `${++count} ${what}`;
const read = () => navigator.clipboard.readText().then(say, (e) => say(e.name));
c.onclick = read;
n.onclick = () => Notification.requestPermission().then(say);
s.onclick = () => { const it = new Notification('title', { body: 'text' }); it.onshow = it.onerror = (e) => say(e.type); };
if (location.pathname === '/early') read();
</script>";

/// Where the buttons are.
const CLIPBOARD: f32 = 25.0;
const NOTIFICATIONS: f32 = 75.0;
const SHOW: f32 = 125.0;

fn serve() -> String {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let at = format!("http://{}", listener.local_addr().unwrap());
    std::thread::spawn(move || {
        for mut stream in listener.incoming().flatten() {
            let (mut got, mut chunk) = (Vec::new(), [0u8; 2048]);
            while !got.windows(4).any(|w| w == b"\r\n\r\n") {
                match stream.read(&mut chunk) {
                    Ok(n) if n > 0 => got.extend_from_slice(&chunk[..n]),
                    _ => break,
                }
            }
            let _ = write!(stream, "HTTP/1.1 200 OK\r\ncontent-type: text/html\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{PAGE}", PAGE.len());
        }
    });
    at
}

struct Bench {
    b: Browser,
    pixels: Vec<u32>,
    wake: Receiver<()>,
    shown: Arc<Mutex<Vec<String>>>,
}

impl Bench {
    fn new(page_processes: bool, profile: Option<Profile>) -> Bench {
        let (tx, wake) = channel();
        let waker = Arc::new(move || {
            let _ = tx.send(());
        });
        let shown = Arc::new(Mutex::new(Vec::new()));
        let theirs = shown.clone();
        let show = move |origin: &str, title: &str, body: &str| theirs.lock().unwrap().push(format!("{origin} {title} {body}"));
        let options = Options {
            page_processes,
            page_program: page_processes.then(|| env!("CARGO_BIN_EXE_leanium-page").into()),
            pasteboard: Some(Pasteboard { text: Arc::new(|| "copied".into()), put_picture: Arc::new(|_| false) }),
            notifier: Some(Notifier(Arc::new(show))),
            profile,
            ..Options::default()
        };
        Bench { b: Browser::new(options, SIZE, 1.0, waker), pixels: vec![0; (SIZE.0 * SIZE.1) as usize], wake, shown }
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
            assert!(start.elapsed() < Duration::from_secs(20), "waiting for: {what}; {:?}, {:?}", self.b.title(), self.b.permission_question());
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

    fn press(&mut self, x: f32, y: f32) {
        self.b.pointer_moved(x, y);
        self.b.pointer_pressed(Mods::default(), Instant::now());
        self.b.pointer_released(false, Instant::now());
    }

    /// Clicks a button of the page.
    fn click(&mut self, y: f32) {
        self.press(20.0, y + HEIGHT);
    }

    fn asked(&mut self, question: &str) {
        self.until(question, |t| t.b.permission_question().as_deref() == Some(question));
    }

    /// Clicks in the bar of the window until that counts: what has just come up does not.
    fn answer(&mut self, allow: bool) {
        let start = Instant::now();
        while self.b.permission_question().is_some() {
            assert!(start.elapsed() < Duration::from_secs(20));
            // In the middle of the button.
            self.press(SIZE.0 as f32 - if allow { 111.0 } else { 43.0 }, HEIGHT - 20.0);
            self.step();
        }
        assert!(start.elapsed() > Duration::from_millis(300), "it was answered before anyone could read it");
    }
}

#[test]
fn a_page_reads_the_clipboard_only_if_the_user_lets_it() {
    for page_processes in [false, true] {
        let at = serve();
        let mut t = Bench::new(page_processes, None);
        t.open(&format!("{at}/early"));
        t.titled("1 NotAllowedError");
        assert_eq!(t.b.permission_question(), None);
        t.click(CLIPBOARD);
        t.asked(&format!("{at} wants to read the clipboard"));
        t.answer(true);
        t.titled("2 copied");
        // Not again, but only after a click.
        t.click(CLIPBOARD);
        t.titled("3 copied");
        assert_eq!(t.b.permission_question(), None);
        // Another origin is another matter.
        let other = serve();
        t.open(&format!("{other}/"));
        t.click(CLIPBOARD);
        t.asked(&format!("{other} wants to read the clipboard"));
        t.answer(false);
        t.titled("1 NotAllowedError");
        t.click(CLIPBOARD);
        t.titled("2 NotAllowedError");
        assert_eq!(t.b.permission_question(), None);
    }
}

#[test]
fn a_question_goes_with_its_page() {
    let at = serve();
    let mut t = Bench::new(false, None);
    t.open(&format!("{at}/"));
    t.click(CLIPBOARD);
    t.asked(&format!("{at} wants to read the clipboard"));
    t.open(&format!("{at}/other"));
    assert_eq!(t.b.permission_question(), None);
    assert!(!t.b.answer_permission(true));
}

#[test]
fn notifications_are_shown_with_their_origin() {
    for page_processes in [false, true] {
        let at = serve();
        let mut t = Bench::new(page_processes, None);
        t.open(&format!("{at}/"));
        t.click(SHOW);
        t.titled("1 error");
        t.click(NOTIFICATIONS);
        t.asked(&format!("{at} wants to show notifications"));
        t.answer(true);
        t.titled("2 granted");
        t.click(SHOW);
        t.titled("3 show");
        assert_eq!(*t.shown.lock().unwrap(), [format!("{at} title text")]);
        // The next page of the origin knows already.
        t.open(&format!("{at}/other"));
        t.click(SHOW);
        t.titled("1 show");
        // Enough is enough.
        for i in 2..=11 {
            t.click(SHOW);
            t.titled(&format!("{i} {}", if i <= 9 { "show" } else { "error" }));
        }
    }
}

fn profile(dir: &Path) -> Option<Profile> {
    // It is free again once the last page of the old browser is gone.
    let options = ProfileOptions { on_locked: OnLocked::Fail, ..ProfileOptions::default() };
    let opened = (0..500).find_map(|_| {
        let opened = Profile::open_with(dir, options.clone()).ok();
        opened.or_else(|| {
            std::thread::sleep(Duration::from_millis(10));
            None
        })
    });
    Some(opened.expect("the profile"))
}

#[test]
fn an_answer_is_kept_until_it_is_taken_back() {
    let dir: PathBuf = std::env::temp_dir().join(format!("lean_window-permissions-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let at = serve();
    let mut t = Bench::new(false, profile(&dir));
    t.open(&format!("{at}/"));
    t.click(CLIPBOARD);
    t.asked(&format!("{at} wants to read the clipboard"));
    assert!(t.b.answer_permission(false));
    t.titled("1 NotAllowedError");
    drop(t);
    let mut t = Bench::new(false, profile(&dir));
    t.open(&format!("{at}/"));
    t.click(CLIPBOARD);
    t.titled("1 NotAllowedError");
    // The settings take it back: their last control is the button for that.
    t.open("about:settings");
    for key in ["Tab", "Tab", "Tab", "Tab", "Tab", "Enter"] {
        let (k, m) = parse_key(key).unwrap();
        t.b.key(&k, m, Instant::now());
        t.b.key_up(&k, m);
        t.step();
    }
    t.until("the settings again", |t| t.b.loading());
    t.until("the settings", |t| t.b.complete() && !t.b.loading());
    t.open(&format!("{at}/"));
    t.click(CLIPBOARD);
    t.asked(&format!("{at} wants to read the clipboard"));
    assert!(t.b.answer_permission(true));
    t.titled("1 copied");
    drop(t);
    // A private window neither has it nor keeps one.
    let mut t = Bench::new(false, None);
    t.open(&format!("{at}/"));
    t.click(CLIPBOARD);
    t.asked(&format!("{at} wants to read the clipboard"));
    drop(t);
    let _ = std::fs::remove_dir_all(&dir);
}
