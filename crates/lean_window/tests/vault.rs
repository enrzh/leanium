//! `about:passwords`, with and without page processes. The profiles are made for this and
//! their key is made up, as all names and passwords are. Nothing here touches the keychain,
//! the clipboard or a dialog of the system.
#![cfg(target_os = "macos")]

use std::io::{Read, Write};
use std::net::TcpListener;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{channel, Receiver};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use lean_ipc::access::Touch;
use lean_net::{Profile, ProfileOptions};
use lean_window::input::{parse_key, Key, Mods};
use lean_window::ui::HEIGHT;
use lean_window::{Authenticator, Browser, Chooser, Options, Pasteboard, Saver};

const SIZE: (u32, u32) = (800, 600);
const SECRET: &str = "made-up-7c1";

/// Leads to the list in all the ways that a page has, one for each path.
fn serve() -> String {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let at = format!("http://{}", listener.local_addr().unwrap());
    std::thread::spawn(move || {
        for mut stream in listener.incoming().flatten() {
            let mut chunk = [0u8; 4096];
            let n = stream.read(&mut chunk).unwrap_or(0);
            let path = String::from_utf8_lossy(&chunk[..n]).split(' ').nth(1).unwrap_or("").to_owned();
            let act = match path.as_str() {
                "/location" => "location.href = 'about:passwords'",
                "/open" => "window.open('about:passwords')",
                "/link" => "link.click()",
                "/frame" => "const f = document.createElement('iframe'); f.src = 'about:passwords'; document.body.append(f)",
                _ => "",
            };
            let body = format!(
                "<!doctype html><title>page</title><style>*{{margin:0}}a{{display:block;height:400px}}</style><body>
                <a id=link href='about:passwords'>x</a><script>let once = 0; addEventListener('mousedown', () => {{ if (!once++) {{ {act} }} }})</script>"
            );
            let _ = write!(stream, "HTTP/1.1 200 OK\r\ncontent-type: text/html\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}", body.len());
        }
    });
    at
}

struct Bench {
    b: Browser,
    pixels: Vec<u32>,
    wake: Receiver<()>,
    dir: PathBuf,
    board: Arc<Mutex<String>>,
    /// What the system says when it is asked who the user is.
    is_he: Arc<AtomicBool>,
}

impl Drop for Bench {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

impl Bench {
    fn new(name: &str, page_processes: bool) -> Bench {
        let dir = std::env::temp_dir().join(format!("lean_window-vault-{name}-{page_processes}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let (tx, wake) = channel();
        let waker = Arc::new(move || {
            let _ = tx.send(());
        });
        let (board, is_he) = (Arc::new(Mutex::new(String::new())), Arc::new(AtomicBool::new(false)));
        let (from, to, he) = (board.clone(), board.clone(), is_he.clone());
        let (file, out) = (dir.clone(), dir.clone());
        let options = Options {
            page_processes,
            page_program: page_processes.then(|| env!("CARGO_BIN_EXE_leanium-page").into()),
            profile: Some(Profile::open_with_key(&dir, ProfileOptions::default(), [3; 32]).unwrap()),
            authenticator: Some(Authenticator(Arc::new(move |_| he.load(Ordering::Relaxed)))),
            pasteboard: Some(Pasteboard {
                formats: None,
                put_formats: None,
                text: Arc::new(move || from.lock().unwrap().clone()),
                put_text: Arc::new(|_| false),
                put_picture: Arc::new(|_| false),
                put_secret: Arc::new(move |text| {
                    *to.lock().unwrap() = text.to_owned();
                    true
                }),
            }),
            chooser: Some(Chooser(Arc::new(move |_| vec![file.join("in")]))),
            saver: Some(Saver(Arc::new(move |_| Some(out.join("out.csv"))))),
            ..Options::default()
        };
        let mut b = Browser::new(options, SIZE, 1.0, waker);
        b.read_aloud(true);
        Bench { b, pixels: vec![0; (SIZE.0 * SIZE.1) as usize], wake, dir, board, is_he }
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
            assert!(start.elapsed() < Duration::from_secs(20), "waiting for: {what}; {:?}", self.b.url());
            self.step();
        }
    }

    fn open(&mut self, url: &str) {
        self.b.navigate(url, Instant::now());
        self.step();
        self.until("the page", |t| t.b.complete() && !t.b.loading() && t.b.url() == url);
    }

    fn has(&self, role: &str, text: &str) -> bool {
        self.b.reading().is_some_and(|r| r.find(role, text).is_some())
    }

    /// Presses a part, as somebody does who has the window read to him.
    fn press(&mut self, role: &str, text: &str) {
        self.until(text, |t| t.has(role, text));
        let id = self.b.reading().and_then(|r| r.find(role, text)).map(|p| p.0).unwrap();
        self.b.reader_wants(id, Touch::Press, Instant::now());
        self.quiet();
    }

    fn quiet(&mut self) {
        let start = Instant::now();
        while start.elapsed() < Duration::from_millis(300) {
            self.step();
        }
        // Nobody is told a password.
        assert!(!format!("{:?}", self.b.reading()).contains(SECRET));
    }

    fn key(&mut self, name: &str) {
        let (k, m) = parse_key(name).unwrap();
        self.b.key(&k, m, Instant::now());
        self.b.key_up(&k, m);
    }

    fn typed(&mut self, text: &str) {
        for c in text.chars() {
            self.b.key(&Key::Text(c.to_string()), Mods::default(), Instant::now());
        }
    }

    fn add(&mut self, site: &str, name: &str, password: &str) {
        self.press("Button", "Add a password");
        self.typed(site);
        self.key("Tab");
        self.typed(name);
        self.key("Tab");
        self.typed(password);
        self.key("Enter");
        self.quiet();
    }
}

#[test]
fn no_page_gets_to_the_list() {
    for page_processes in [false, true] {
        let (mut t, at) = (Bench::new("pages", page_processes), serve());
        t.open("about:passwords");
        t.until("the list", |t| t.has("Region", "Passwords"));
        t.add("a.test", "somebody", SECRET);
        t.until("the login", |t| t.has("Button", "Delete somebody at https://a.test"));
        for path in ["location", "open", "link", "frame"] {
            t.open(&format!("{at}/{path}"));
            t.b.pointer_moved(20.0, HEIGHT + 20.0);
            t.b.pointer_pressed(Mods::default(), Instant::now());
            t.b.pointer_released(false, Instant::now());
            t.quiet();
            t.quiet();
            assert!(!t.has("*", "somebody") && !t.has("Region", "Passwords"), "{path} {}", t.b.url());
        }
        t.open("about:passwords");
        t.until("the list", |t| t.has("*", "somebody"));
        // The page below is empty.
        assert!(!t.b.reading().unwrap().all().any(|(id, _)| id >= 1 << 32));
    }
}

#[test]
fn a_login_is_added_changed_copied_and_deleted() {
    let mut t = Bench::new("edit", false);
    t.open("about:passwords");
    t.add("a.test", "me", SECRET);
    t.add("https://b.test/login", "me", SECRET);
    t.until("both", |t| t.has("Button", "Copy me at https://a.test, weak, used more than once") || t.has("Button", "Copy me at https://a.test, used more than once"));
    // One with this name is there.
    t.add("a.test", "me", "another");
    t.until("the reason", |t| t.has("Text", "There is already one with this name"));
    t.key("Escape");
    t.quiet();

    // Only the user gets one.
    t.press("Button", "Copy me at https://a.test");
    assert_eq!(*t.board.lock().unwrap(), "");
    t.press("Button", "Show me at https://a.test");
    assert!(!t.has("Button", "Hide me at https://a.test"));
    t.is_he.store(true, Ordering::Relaxed);
    t.press("Button", "Copy me at https://a.test");
    t.until("the copy", |t| *t.board.lock().unwrap() == SECRET);
    t.press("Button", "Show me at https://a.test");
    t.until("the password", |t| t.has("Button", "Hide me at https://a.test"));
    // Not behind another window.
    t.b.set_in_front(false);
    t.until("it to go", |t| t.has("Button", "Show me at https://a.test"));
    t.b.set_in_front(true);

    // Without a new password it keeps its own.
    t.press("Button", "Change me at https://b.test");
    t.press("TextField", "User name");
    t.typed("2");
    t.key("Enter");
    t.until("the new name", |t| t.has("Button", "Copy me2 at https://b.test"));
    t.board.lock().unwrap().clear();
    t.press("Button", "Copy me2 at https://b.test");
    t.until("the copy", |t| *t.board.lock().unwrap() == SECRET);

    t.press("SearchField", "Search");
    t.typed("b.test");
    t.until("only that", |t| !t.has("*", "https://a.test") && t.has("*", "https://b.test"));
    t.key("Escape");
    t.press("Button", "Delete me at https://a.test");
    // The keyboard is at the button that does nothing.
    t.key("Enter");
    t.until("the list", |t| t.has("Button", "Delete me at https://a.test"));
    t.press("Button", "Delete me at https://a.test");
    t.press("Button", "Delete");
    t.until("it to go", |t| t.has("Region", "Passwords") && !t.has("*", "https://a.test"));
    let raw = std::fs::read(t.dir.join("secret-passwords")).unwrap();
    assert!(!raw.windows(SECRET.len()).any(|w| w == SECRET.as_bytes()));
}

#[test]
fn a_click_and_the_wheel_stay_in_the_window() {
    let mut t = Bench::new("clicks", false);
    t.open("about:passwords");
    t.until("the list", |t| t.has("Button", "Add a password"));
    let area = t.b.reading().and_then(|r| r.find("Button", "Add a password")).map(|p| p.1.area).unwrap();
    t.b.pointer_moved(area[0] + 5.0, area[1] + 5.0);
    t.b.scroll_pixels(0.0, 50.0, Instant::now());
    t.b.pointer_pressed(Mods::default(), Instant::now());
    t.b.pointer_released(false, Instant::now());
    t.until("the card", |t| t.has("Dialog", "Add a password"));
    assert!(t.b.takes_text());
    t.b.composed("a.test", Instant::now());
    t.until("the site", |t| t.has("TextField", "a.test"));
    // It goes with its tab.
    t.b.open_tab("about:blank", false, Instant::now());
    t.quiet();
    assert!(!t.has("Dialog", "Add a password") && !t.b.takes_text());
}

#[test]
fn logins_come_from_a_file_and_go_into_one() {
    let mut t = Bench::new("files", false);
    t.open("about:passwords");
    t.add("a.test", "me", SECRET);
    t.add("b.test", "me", SECRET);
    let file = format!(
        "name,url,username,password,note\nx,https://a.test/in,me,{SECRET},\nx,https://b.test/,me,another-{SECRET},\nx,http://c.test/,you,\"q\"\"{SECRET}\",\nx,android://x@y/,me,{SECRET},\n"
    );
    std::fs::write(t.dir.join("in"), file).unwrap();
    for replaces in [false, true] {
        t.press("Button", "Import");
        t.until("the preview", |t| t.has("Dialog", "Import passwords"));
        let new = if replaces { "2 saved already" } else { "1 new" };
        for line in ["3 in the file", new, "1 with another password", "1 left out", "delete it afterwards"] {
            assert!(t.has("Text", line), "{line}");
        }
        if replaces {
            t.press("CheckBox", "Replace");
        }
        t.press("Button", "Import");
        t.until("the list", |t| t.has("Button", "Copy you at https://c.test"));
    }
    t.is_he.store(true, Ordering::Relaxed);
    t.press("Button", "Copy me at https://b.test");
    t.until("the copy", |t| *t.board.lock().unwrap() == format!("another-{SECRET}"));

    // The file only comes after the warning and the question of the system.
    t.is_he.store(false, Ordering::Relaxed);
    let out = t.dir.join("out.csv");
    t.press("Button", "Export");
    t.until("the warning", |t| t.has("Dialog", "Export all passwords?"));
    t.press("Button", "Export");
    t.quiet();
    assert!(!out.exists());
    t.is_he.store(true, Ordering::Relaxed);
    t.press("Button", "Export");
    t.press("Button", "Export");
    t.until("the file", |_| out.exists());
    let text = std::fs::read_to_string(&out).unwrap();
    assert!(text.contains(&format!("\"c.test\",\"https://c.test/\",\"you\",\"q\"\"{SECRET}\"")) && text.lines().count() == 4);
}

#[test]
fn a_file_that_is_something_else_changes_nothing() {
    let mut t = Bench::new("odd", false);
    t.open("about:passwords");
    std::fs::write(t.dir.join("in"), [0xff, 0xfe, 0, 1]).unwrap();
    t.press("Button", "Import");
    assert!(t.has("Region", "Passwords") && !t.dir.join("secret-passwords").exists());
    assert!(!t.has("Button", "Export"));
}

/// The list gets shorter than how far it was scrolled: what is left comes into sight.
#[test]
fn a_shorter_list_stays_in_sight() {
    let mut t = Bench::new("shorter", false);
    t.open("about:passwords");
    let rows: String = (0..40).map(|i| format!("https://h{i}.test/,me,{SECRET}{i}\n")).collect();
    std::fs::write(t.dir.join("in"), format!("url,username,password\n{rows}")).unwrap();
    t.press("Button", "Import");
    t.until("the preview", |t| t.has("Dialog", "Import passwords"));
    t.press("Button", "Import");
    t.until("the list", |t| t.has("Button", "Copy me at https://h39.test"));
    let top = |t: &Bench| t.b.reading().and_then(|r| r.find("SearchField", "Search")).map(|p| p.1.area[1]).unwrap();
    t.b.pointer_moved(400.0, HEIGHT + 100.0);
    t.b.scroll_pixels(0.0, 10_000.0, Instant::now());
    t.quiet();
    let far = top(&t);
    assert!(far < 0.0, "{far}");
    // A higher window has room for more.
    t.b.resize((SIZE.0, SIZE.1 + 200), 1.0, Instant::now());
    t.pixels = vec![0; (SIZE.0 * (SIZE.1 + 200)) as usize];
    t.quiet();
    assert_eq!(top(&t), far + 200.0);
    t.press("Button", "Delete all");
    t.press("Button", "Delete all");
    t.until("the empty list", |t| !t.has("Button", "Copy me"));
    t.quiet();
    assert!(top(&t) >= HEIGHT, "{}", top(&t));
}
