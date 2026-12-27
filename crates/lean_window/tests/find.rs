//! The search in a page: Cmd+F, or Ctrl+F elsewhere.

use std::io::{Read, Write};
use std::net::TcpListener;
use std::sync::mpsc::{channel, Receiver};
use std::sync::Arc;
use std::time::{Duration, Instant};

use lean_shell::session::Found;
use lean_window::input::{parse_key, Key, Mods};
use lean_window::ui::HEIGHT;
use lean_window::{Browser, Options};

const SIZE: (u32, u32) = (600, 400);

struct Bench {
    b: Browser,
    pixels: Vec<u32>,
    wake: Receiver<()>,
}

/// Serves pages by path; `OTHER` in them is another origin with the same ones.
fn serve(pages: Vec<(&'static str, String)>) -> String {
    let start = || {
        let l = TcpListener::bind("127.0.0.1:0").unwrap();
        let at = format!("http://{}", l.local_addr().unwrap());
        (l, at)
    };
    let ((one, here), (two, other)) = (start(), start());
    let pages = Arc::new(pages);
    for listener in [one, two] {
        let (pages, other) = (pages.clone(), other.clone());
        std::thread::spawn(move || {
            for mut stream in listener.incoming().flatten() {
                let mut buf = [0u8; 4096];
                let n = stream.read(&mut buf).unwrap_or(0);
                let head = String::from_utf8_lossy(&buf[..n]).into_owned();
                let path = head.split(' ').nth(1).unwrap_or("/");
                let body = pages.iter().find(|p| p.0 == path).map_or("", |p| p.1.as_str()).replace("OTHER", &other);
                let body = format!("<!doctype html><title>-</title><style>*{{margin:0;border:0}}</style>{body}");
                let _ = write!(stream, "HTTP/1.1 200 OK\r\ncontent-type: text/html\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}", body.len());
            }
        });
    }
    here
}

impl Bench {
    fn with(options: Options) -> Bench {
        let (tx, wake) = channel();
        let waker = Arc::new(move || {
            let _ = tx.send(());
        });
        Bench { b: Browser::new(options, SIZE, 1.0, waker), pixels: vec![0; (SIZE.0 * SIZE.1) as usize], wake }
    }

    fn at(url: &str) -> Bench {
        let mut t = Bench::with(Options::default());
        t.b.navigate(url, Instant::now());
        t.until("the page", |b| b.title() == "ready" && b.complete() && !b.loading());
        t
    }

    fn frame(&mut self) {
        self.b.update(Instant::now());
        if self.b.needs_frame() {
            self.b.draw(&mut self.pixels, Instant::now());
        }
    }

    fn until(&mut self, what: &str, done: impl Fn(&Browser) -> bool) {
        let start = Instant::now();
        while !done(&self.b) {
            assert!(start.elapsed() < Duration::from_secs(20), "waiting for: {what}; {:?} {:?}", self.b.title(), self.b.found());
            let _ = self.wake.recv_timeout(Duration::from_millis(5));
            self.frame();
        }
    }

    fn run(&mut self, ms: u64) {
        let end = Instant::now() + Duration::from_millis(ms);
        while Instant::now() < end {
            let _ = self.wake.recv_timeout(Duration::from_millis(5));
            self.frame();
        }
    }

    fn key(&mut self, name: &str) {
        let (k, m) = parse_key(name).unwrap();
        self.b.key(&k, m, Instant::now());
        self.b.key_up(&k, m);
    }

    fn click(&mut self, x: f32, y: f32) {
        self.b.pointer_moved(x, y);
        self.b.pointer_pressed(Mods::default(), Instant::now());
        self.b.pointer_released(false, Instant::now());
    }

    fn click_page(&mut self) {
        self.click(300.0, HEIGHT + 100.0);
    }

    fn eval(&mut self, js: &str) -> String {
        self.b.eval(js);
        let start = Instant::now();
        loop {
            if let Some(r) = self.b.take_evaluated() {
                return r.unwrap_or_else(|e| panic!("{js}: {e}"));
            }
            assert!(start.elapsed() < Duration::from_secs(20), "waiting for: {js}");
            let _ = self.wake.recv_timeout(Duration::from_millis(5));
            self.frame();
        }
    }

    /// A shortcut with the modifier of this system.
    fn primary(&mut self, key: &str, shift: bool) {
        let mods = Mods { meta: cfg!(target_os = "macos"), ctrl: !cfg!(target_os = "macos"), shift, ..Mods::default() };
        self.b.key(&Key::Text(key.into()), mods, Instant::now());
        self.b.key_up(&Key::Text(key.into()), mods);
    }

    fn type_text(&mut self, text: &str) {
        for c in text.chars() {
            self.b.key(&Key::Text(c.to_string()), Mods::default(), Instant::now());
        }
    }

    fn finds(&mut self, count: usize, at: Option<usize>) {
        self.until(&format!("{count} {at:?}"), |b| b.found() == Some(Found { count, more: false, at }));
    }

    /// Pixels of the page that are neither white nor grey.
    fn colored(&mut self) -> usize {
        self.b.draw(&mut self.pixels, Instant::now());
        let grey = |p: &u32| {
            let [_, r, g, b] = p.to_be_bytes();
            r.abs_diff(g) < 8 && g.abs_diff(b) < 8
        };
        self.pixels[(SIZE.0 * HEIGHT as u32) as usize..].iter().filter(|p| !grey(p)).count()
    }
}

const PAGE: &str = "<style>p { font: 20px/30px sans-serif; margin-bottom: 700px }</style>
    <p>One needle</p><p>nee<b>dle</b> two</p><details><summary>more</summary><p>needle</p></details>
    <script>
        const heard = [];
        for (const type of ['keydown', 'keyup', 'input', 'blur', 'focus', 'beforematch', 'toggle']) addEventListener(type, (e) => heard.push(type), true);
        document.title = 'ready';
    </script>";

fn page() -> String {
    serve(vec![("/", PAGE.into()), ("/other", "<p>needle</p><script>document.title = 'other'</script>".into())]) + "/"
}

#[test]
fn the_user_finds_text() {
    let mut t = Bench::at(&page());
    let plain = t.colored();
    assert_eq!(t.b.found(), None);
    t.eval("heard.length = 0; 1");
    t.primary("f", false);
    assert_eq!(t.b.found(), Some(Found::default()));
    t.type_text("needle");
    t.finds(3, None);
    t.until("marks", |b| !b.needs_frame());
    t.run(100);
    assert!(t.colored() > plain + 500, "{plain} {}", t.colored());
    assert_eq!(t.b.scroll().0.1, 0.0);
    assert_eq!(t.eval("heard.join()"), "");
    t.key("Enter");
    t.finds(3, Some(0));
    t.key("Enter");
    t.finds(3, Some(1));
    t.until("the second one", |b| b.scroll().0.1 > 300.0);
    t.key("Enter");
    t.finds(3, Some(2));
    t.until("the third one", |b| b.scroll().0.1 > 900.0);
    assert_eq!(t.eval("document.querySelector('details').open"), "true");
    t.b.key(&Key::Enter, Mods { shift: true, ..Mods::default() }, Instant::now());
    t.finds(3, Some(1));
    // From the page too.
    t.click_page();
    t.primary("g", false);
    t.finds(3, Some(2));
    t.primary("f", false);
    t.key("Escape");
    assert_eq!(t.b.found(), None);
    t.eval("scrollTo(0, 0); 1");
    t.run(300);
    assert_eq!(t.colored(), plain);
    // What was looked for is there again.
    t.primary("f", false);
    t.finds(3, None);
    t.type_text("two");
    t.finds(1, None);
}

/// The search is over with its page.
#[test]
fn a_search_ends_with_its_page() {
    let url = page();
    let mut t = Bench::at(&url);
    t.primary("f", false);
    t.type_text("needle");
    t.finds(3, None);
    t.eval("location.href = '/other'; 1");
    t.until("the other page", |b| b.title() == "other");
    t.until("no search", |b| b.found().is_none());
    t.primary("f", false);
    t.finds(1, None);
    t.primary("t", false);
    t.run(50);
    assert_eq!(t.b.found(), None);
}

/// The page keeps its keys once the user is back in it, and the search stays.
#[test]
fn keys_go_where_the_user_is() {
    let mut t = Bench::at(&page());
    t.primary("f", false);
    t.type_text("two");
    t.finds(1, None);
    t.click_page();
    t.eval("heard.length = 0; 1");
    t.key("x");
    assert_eq!(t.eval("heard.join()"), "keydown,keyup");
    assert_eq!(t.b.found().map(|f| f.count), Some(1));
    // The cross in the field ends it.
    t.click(SIZE.0 as f32 - 20.0, HEIGHT - 20.0);
    assert_eq!(t.b.found(), None);
}

/// The page hears of no release whose press it did not get, and of that of the key
/// that it did get, whatever that is by then.
#[test]
fn releases_go_where_the_press_went() {
    let mut t = Bench::at(&page());
    t.click_page();
    t.eval("heard.length = 0; addEventListener('keyup', (e) => heard.push(e.key)); 1");
    t.primary("f", false);
    t.key("n");
    // The search ends at the press.
    t.key("Escape");
    assert_eq!(t.b.found(), None);
    let text = |t: &str| Key::Text(t.into());
    t.b.key_up(&text("q"), Mods::default());
    assert_eq!(t.eval("heard.filter(h => h !== 'focus' && h !== 'blur').join()"), "");
    // Shift is up before the key is.
    let shift = Mods { shift: true, ..Mods::default() };
    t.b.key(&text("!"), shift, Instant::now());
    t.b.release(&text("!"), &text("1"), Mods::default());
    t.b.release(&text("!"), &text("1"), Mods::default());
    assert_eq!(t.eval("heard.filter(h => h !== 'focus' && h !== 'blur').join()"), "keydown,keyup,1");
}

/// What is mistyped in a test stays on this machine.
#[test]
fn nothing_is_searched_elsewhere_by_default() {
    assert!(Options::default().search_url.starts_with("http://127.0.0.1:"));
}

#[test]
fn selection_then_next_resumes_after_escape() {
    let url = serve(vec![(
        "/",
        "<input value=needle><p>needle needle needle</p><script>document.title='ready'</script>"
            .into(),
    )]);
    let mut t = Bench::at(&(url + "/"));
    t.click(10.0, HEIGHT + 8.0);
    t.primary("a", false);
    t.primary("e", false);
    t.primary("g", false);
    t.finds(3, Some(0));
    t.key("Escape");
    t.primary("g", false);
    t.finds(3, Some(1));
    t.key("Escape");
    t.primary("g", true);
    t.finds(3, Some(0));
}
