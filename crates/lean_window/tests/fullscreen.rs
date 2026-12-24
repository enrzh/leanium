//! What the browser does about pages that want to fill the screen: when it lets
//! them, what it shows, and that the user gets out.

use std::io::{Read, Write};
use std::net::TcpListener;
use std::path::PathBuf;
use std::sync::mpsc::{channel, Receiver};
use std::sync::Arc;
use std::time::{Duration, Instant};

use lean_shell::session::FullscreenName;
use lean_window::Chooser;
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
            assert!(start.elapsed() < Duration::from_secs(20), "waiting for: {what}; {:?} {:?}", self.b.title(), self.b.fullscreen());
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

    fn fill(&mut self) {
        self.click_page();
        self.until("fullscreen", |b| b.fullscreen().is_some());
        self.until("the page knows", |b| b.title().ends_with("fills"));
    }

    /// The browser is out of it, and so is the page.
    fn is_out(&mut self) {
        assert_eq!(self.b.fullscreen(), None);
        self.until("the page knows", |b| b.title().ends_with("left"));
        self.run(100);
        assert_eq!(self.b.fullscreen(), None);
    }
}

/// The page, and a frame of somebody else in it.
fn names(name: Option<&FullscreenName>) -> String {
    name.map(|n| n.frame.as_ref().map_or(n.page.clone(), |f| format!("{}+{f}", n.page))).unwrap_or_default()
}

/// Fills the screen at a click, and says how it is in its title.
const PAGE: &str = "<div id=a style='height:300px;background:#0a0'>a</div><script>
    const keys = [];
    let refused = 0;
    onmousedown = () => a.requestFullscreen().catch(() => refused++);
    document.onfullscreenchange = () => document.title = document.fullscreenElement ? 'fills' : 'left';
    onkeydown = onkeyup = (e) => { keys.push(e.type + e.key); e.preventDefault() };
    document.title = 'ready';
</script>";

fn page() -> String {
    serve(vec![("/", PAGE.into()), ("/two", "<script>document.title = 'ready'</script>".into())])
}

#[test]
fn the_name_is_shown_and_escape_leaves() {
    let origin = page();
    let mut t = Bench::at(&origin);
    // Below the title of the tab, which changes.
    let before = t.pixels[600 * 40..600 * 74].to_vec();
    t.fill();
    assert_eq!(names(t.b.fullscreen()), origin.strip_prefix("http://").unwrap());
    t.run(50);
    assert!(t.pixels[600 * 40..600 * 74] != before[..], "the bar says so");
    assert_eq!(t.pixels[600 * 73 + 5] & 0xff_ffff, 0x202124, "nothing else of it can be seen");

    // The page cannot keep it, neither the key itself nor when it is held.
    let (k, m) = parse_key("Escape").unwrap();
    for _ in 0..5 {
        t.b.key(&k, m, Instant::now());
        assert_eq!(t.b.fullscreen(), None);
    }
    t.b.key_up(&k, m);
    t.is_out();
    assert_eq!(t.eval("keys.join()"), "", "and does not hear of it");
    // After that, the key is one like any other.
    t.key("Escape");
    assert_eq!(t.eval("keys.join()"), "keydownEscape,keyupEscape");
    t.run(50);
    assert!(t.pixels[600 * 40..600 * 74] == before[..], "the bar is back");
}

#[test]
fn a_busy_page_cannot_keep_the_user() {
    let mut t = Bench::at(&page());
    t.fill();
    t.b.eval("const end = Date.now() + 1500; while (Date.now() < end); 1");
    t.run(100);
    let at = Instant::now();
    t.key("Escape");
    assert_eq!(t.b.fullscreen(), None);
    assert!(at.elapsed() < Duration::from_millis(500), "nobody waits for the page");
    t.is_out();
}

/// A page that asks again whenever it can.
#[test]
fn it_takes_a_new_click_each_time() {
    let mut t = Bench::at(&page());
    t.eval("document.addEventListener('fullscreenchange', () => a.requestFullscreen().catch(() => refused++)); setInterval(() => a.requestFullscreen().catch(() => refused++), 20); refused = 0");
    t.run(200);
    assert_eq!(t.b.fullscreen(), None);
    t.fill();
    // One more click, which nothing has used, before the user leaves.
    t.eval("onmousedown = null");
    t.key("Escape");
    t.is_out();
    t.run(300);
    assert_eq!(t.b.fullscreen(), None);
    assert!(t.eval("refused").parse::<u32>().unwrap() > 10);
    // A click that came before Escape does not count after it.
    let mut t = Bench::at(&page());
    t.fill();
    t.eval("onmousedown = null");
    t.click_page();
    t.key("Escape");
    t.is_out();
    t.eval("a.requestFullscreen().catch(() => refused++); 1");
    t.run(200);
    assert_eq!((t.eval("document.fullscreenElement === null").as_str(), names(t.b.fullscreen()).as_str()), ("true", ""));
}

#[test]
fn one_click_is_not_for_a_tab_as_well() {
    let mut t = Bench::at(&page());
    t.eval("onclick = () => { const l = document.createElement('a'); l.href = '/two'; l.target = '_blank'; document.body.append(l); l.click() }; 1");
    t.click_page();
    t.until("fullscreen", |b| b.fullscreen().is_some());
    t.run(200);
    assert_eq!(t.b.tab_count().0, 1);
    // Without the other it may.
    t.key("Escape");
    t.eval("onmousedown = null; 1");
    t.click_page();
    t.until("a tab", |b| b.tab_count().0 == 2);
}

/// The same click reaches the page and the frame in it, on threads of their own.
#[test]
fn a_frame_and_its_page_share_a_click() {
    let inner = "<body id=b style='height:100vh'><script>onmousedown = () => b.requestFullscreen().then(() => top.postMessage('in', '*'), () => top.postMessage('no', '*'))</script>";
    let outer = "<iframe src=OTHER/in allow=fullscreen style='width:600px;height:200px;display:block'></iframe><script>
        const heard = [];
        onmessage = (e) => {
            heard.push(e.data);
            // The frame has had its turn.
            open('/two');
            const l = document.createElement('a'); l.href = '/two'; l.target = '_blank'; document.body.append(l); l.click();
        };
        onload = () => document.title = 'ready'</script>";
    let mut t = Bench::at(&serve(vec![("/", outer.into()), ("/in", inner.into()), ("/two", "x".into())]));
    let here = t.b.url().to_owned();
    t.click_page();
    t.until("fullscreen", |b| b.fullscreen().is_some());
    let name = names(t.b.fullscreen());
    let (page, frame) = name.split_once('+').unwrap();
    assert!(here.contains(page) && !here.contains(frame), "{name}");
    t.run(300);
    assert_eq!((t.eval("heard.join()").as_str(), t.b.tab_count().0), ("in", 1));
    assert_eq!(t.eval("document.fullscreenElement.localName"), "iframe");
    t.key("Escape");
    t.run(200);
    assert_eq!(t.eval("document.fullscreenElement === null"), "true");
}

/// The page fills the screen, a frame in it takes over and leaves again.
#[test]
fn the_bar_names_who_is_on_top() {
    let inner = "<body id=b style='height:100vh'><script>onmousedown = () => document.fullscreenElement ? document.exitFullscreen() : b.requestFullscreen()</script>";
    let outer = "<body id=a><iframe src=OTHER/in allow=fullscreen style='width:600px;height:200px;display:block'></iframe><script>
        onmousedown = () => a.requestFullscreen();
        document.onfullscreenchange = () => document.title = document.fullscreenElement?.localName ?? 'left';
        onload = () => document.title = 'ready'</script>";
    let origin = serve(vec![("/", outer.into()), ("/in", inner.into())]);
    let host = origin.strip_prefix("http://").unwrap().to_owned();
    let mut t = Bench::at(&origin);
    t.click(300.0, HEIGHT + 300.0);
    t.until("the page", |b| b.title() == "body");
    assert_eq!(names(t.b.fullscreen()), host);
    t.click_page();
    t.until("the frame", |b| b.title() == "iframe");
    assert!(names(t.b.fullscreen()).starts_with(&format!("{host}+")));
    t.click_page();
    t.until("the page again", |b| b.title() == "body" && names(b.fullscreen()) == host);
}

/// Keys that repeat while they are held are no clicks, before Escape or after.
#[test]
fn a_held_key_does_not_begin_again() {
    let mut t = Bench::at(&page());
    t.eval("onkeydown = () => a.requestFullscreen().catch(() => refused++); onmousedown = null; 1");
    let (k, m) = parse_key("x").unwrap();
    t.b.key(&k, m, Instant::now());
    t.until("fullscreen", |b| b.fullscreen().is_some());
    t.key("Escape");
    for _ in 0..20 {
        t.b.key_again(&k, m, Instant::now());
        t.run(10);
        assert_eq!(t.b.fullscreen(), None);
    }
    t.b.key_up(&k, m);
    t.b.key(&k, m, Instant::now());
    t.until("a new one", |b| b.fullscreen().is_some());
}

/// The page does not hear of Escape, whatever else is pressed while it is down.
#[test]
fn no_part_of_escape_reaches_the_page() {
    let mut t = Bench::at(&page());
    t.fill();
    let (esc, m) = parse_key("Escape").unwrap();
    t.b.key(&esc, m, Instant::now());
    t.key("x");
    t.b.key_up(&esc, m);
    t.is_out();
    assert_eq!(t.eval("keys.join()"), "keydownx,keyupx");
}

#[test]
fn whatever_else_the_user_does_leaves() {
    let origin = page();
    // Goes elsewhere: at once, not when the page is there.
    let mut t = Bench::at(&origin);
    t.fill();
    t.b.navigate(&format!("{origin}/two"), Instant::now());
    assert_eq!(t.b.fullscreen(), None);
    // Back within the document, as with a button of the mouse.
    let mut t = Bench::at(&origin);
    t.eval("history.pushState(1, ''); 1");
    t.fill();
    t.b.traverse(-1, Instant::now());
    t.is_out();
    // The address, and a click into the bar, which does nothing else.
    let mut t = Bench::at(&origin);
    t.fill();
    t.key("Primary+l");
    t.is_out();
    t.key("Escape");
    t.fill();
    t.click(590.0, 10.0);
    t.is_out();
    t.fill();
    t.click(20.0, 50.0);
    t.is_out();
    assert_eq!(t.b.tab_count().0, 1);
    // Another tab, and back again.
    t.fill();
    t.b.open_tab(&format!("{origin}/two"), false, Instant::now());
    assert_eq!(t.b.fullscreen(), None);
    t.run(300);
    t.b.select_tab(0, Instant::now());
    t.is_out();
    // Its tab is closed.
    t.fill();
    t.b.close_tab(0, Instant::now());
    assert_eq!(t.b.fullscreen(), None);
}

#[test]
fn the_page_leaves_by_itself() {
    let origin = page();
    for (js, title) in [("document.exitFullscreen()", "left"), ("a.remove()", ""), ("location = '/two'", "ready")] {
        let mut t = Bench::at(&origin);
        t.fill();
        t.eval(&format!("{js}; 1"));
        t.until(js, |b| b.fullscreen().is_none());
        if !title.is_empty() {
            t.until(js, |b| b.title() == title);
        }
    }
}

#[test]
fn a_dialog_of_the_system_ends_it() {
    let origin = serve(vec![("/", format!("{PAGE}<input type=file id=u>"))]);
    let chooser = Chooser(Arc::new(|_| {
        std::thread::sleep(Duration::from_millis(400));
        Vec::<PathBuf>::new()
    }));
    let mut t = Bench::with(Options { chooser: Some(chooser.clone()), ..Options::default() });
    t.b.navigate(&origin, Instant::now());
    t.until("the page", |b| b.title() == "ready" && b.complete());
    t.fill();
    t.eval("onmousedown = null; onclick = () => u.click(); 1");
    t.click_page();
    t.until("the dialog", |b| b.fullscreen().is_none());
    // Not while it is open.
    t.eval("onclick = null; onmousedown = () => a.requestFullscreen().catch(() => refused++); refused = 0");
    t.click_page();
    t.until("refused", |b| b.title() == "left");
    t.run(100);
    assert_eq!((t.eval("refused").as_str(), names(t.b.fullscreen()).as_str()), ("1", ""));

    // The click was for the dialog, so it does not count when that is closed.
    let mut t = Bench::with(Options { chooser: Some(chooser), ..Options::default() });
    t.b.navigate(&origin, Instant::now());
    t.until("the page", |b| b.title() == "ready" && b.complete());
    t.eval("onmousedown = null; onclick = (e) => { if (e.target === u) return; u.click(); setTimeout(() => a.requestFullscreen().catch(() => refused++), 800) }; 1");
    t.click_page();
    t.run(1300);
    assert_eq!((t.eval("refused").as_str(), names(t.b.fullscreen()).as_str()), ("1", ""));
}

#[test]
fn only_the_page_in_front_of_the_user() {
    let origin = page();
    // Clicked, but the user has gone elsewhere since.
    let mut t = Bench::at(&origin);
    t.eval("onmousedown = () => setTimeout(() => a.requestFullscreen().catch(() => refused++), 300); 1");
    t.click_page();
    t.b.open_tab(&format!("{origin}/two"), false, Instant::now());
    t.run(700);
    assert_eq!(t.b.fullscreen(), None);
    t.b.select_tab(0, Instant::now());
    t.run(300);
    assert_eq!((t.eval("document.fullscreenElement === null").as_str(), names(t.b.fullscreen()).as_str()), ("true", ""));
    let mut t = Bench::at(&origin);
    t.eval("onmousedown = () => setTimeout(() => a.requestFullscreen().catch(() => refused++), 300); 1");
    t.click_page();
    t.b.set_in_front(false);
    t.b.set_in_front(true);
    t.run(500);
    assert_eq!((t.eval("refused").as_str(), names(t.b.fullscreen()).as_str()), ("1", ""));
    // The window is behind others, or the user types an address.
    for typed in [false, true] {
        let mut t = Bench::at(&origin);
        t.eval("onmousedown = () => setTimeout(() => a.requestFullscreen().catch(() => refused++), 200); 1");
        t.click_page();
        if typed { t.key("Primary+l") } else { t.b.set_in_front(false) }
        t.run(500);
        assert_eq!((t.eval("refused").as_str(), names(t.b.fullscreen()).as_str()), ("1", ""), "{typed}");
    }
}

/// The page puts its own text in the place of the frame that fills the screen.
#[test]
fn an_emptied_frame_is_over() {
    let inner = "<body id=b style='height:100vh'><script>onmousedown = () => b.requestFullscreen()</script>";
    let outer = "<iframe id=f src=OTHER/in allow=fullscreen style='width:600px;height:200px;display:block'></iframe><script>onload = () => document.title = 'ready'</script>";
    for how in ["f.src = 'about:blank'", "f.removeAttribute('src')"] {
        let origin = serve(vec![("/", outer.into()), ("/in", inner.into())]);
        let here = origin.strip_prefix("http://").unwrap().to_owned();
        let mut t = Bench::at(&origin);
        t.click_page();
        t.until("fullscreen", |b| b.fullscreen().is_some());
        let name = names(t.b.fullscreen());
        assert!(name.starts_with(&format!("{here}+")), "{name}");
        t.eval(&format!("{how}; 1"));
        t.run(300);
        t.eval("try { f.contentDocument.body.innerHTML = '<div style=\"height:100vh;background:#f00\">password?</div>' } catch {} 1");
        t.run(500);
        assert_eq!(t.b.fullscreen(), None, "{how}: the bar names {name}");
    }
}

/// The page covers the frame, which nobody can keep it from.
#[test]
fn the_page_is_named_even_if_a_frame_asks() {
    let inner = "<body id=b style='height:100vh'><script>onmousedown = () => b.requestFullscreen()</script>";
    let outer = "<iframe id=f src=OTHER/in allow=fullscreen style='width:600px;height:200px;display:block'></iframe><div id=c popover=manual style='position:fixed;inset:0;width:100vw;height:100vh;background:#f00'>password?</div><script>onload = () => document.title = 'ready'</script>";
    let origin = serve(vec![("/", outer.into()), ("/in", inner.into())]);
    let here = origin.strip_prefix("http://").unwrap().to_owned();
    let mut t = Bench::at(&origin);
    t.click_page();
    t.until("fullscreen", |b| b.fullscreen().is_some());
    t.run(200);
    t.eval("c.showPopover(); 1");
    t.run(500);
    let seen = t.pixels[600 * 300 + 300] & 0xff_ffff;
    assert_eq!(seen, 0xff0000);
    assert!(names(t.b.fullscreen()).starts_with(&format!("{here}+")));
}

/// The composing of text is a click only while text is put in.
#[test]
fn the_end_of_a_composition_is_no_click() {
    let field = "document.body.insertAdjacentHTML('beforeend', '<input id=i style=position:absolute;top:0;left:0;width:600px;height:200px>'); onmousedown = null; 1";
    let ask = "for (const n of ['input', 'compositionend']) i.addEventListener(n, () => a.requestFullscreen().catch(() => refused++)); 1";
    let ready = || {
        let mut t = Bench::at(&page());
        t.eval(field);
        t.click_page();
        t.run(100);
        // The click is used up.
        t.eval("a.requestFullscreen().then(() => document.exitFullscreen()); 1");
        t.run(300);
        assert_eq!(t.b.fullscreen(), None);
        t
    };
    let full = |t: &mut Bench| {
        t.eval(ask);
        t.b.compose("n", None, Instant::now());
        t.until("fullscreen", |b| b.fullscreen().is_some());
    };
    // Escape that the input method leaves to us, and what it says later.
    let mut t = ready();
    full(&mut t);
    t.key("Escape");
    assert_eq!(t.b.fullscreen(), None);
    t.b.compose("", None, Instant::now());
    t.run(200);
    assert_eq!(t.b.fullscreen(), None);
    // One that it keeps: all that comes is an empty text, and the key going up.
    let mut t = ready();
    full(&mut t);
    t.b.compose("", None, Instant::now());
    t.run(100);
    t.b.key_up(&Key::Escape, Mods::default());
    assert_eq!(t.b.fullscreen(), None);
    t.run(200);
    assert_eq!(t.eval("i.value"), "");
    assert_eq!(t.b.fullscreen(), None);
    // The end alone, empty or with the text that was there.
    for end in ["", "n"] {
        let mut t = ready();
        t.b.compose("n", None, Instant::now());
        t.run(100);
        t.eval("a.requestFullscreen().then(() => document.exitFullscreen()); 1");
        t.run(300);
        assert_eq!(t.b.fullscreen(), None);
        t.eval(ask);
        t.b.compose("", None, Instant::now());
        if !end.is_empty() {
            t.b.composed(end, Instant::now());
        }
        t.run(300);
        assert_eq!(t.b.fullscreen(), None, "{end:?}");
        assert_ne!(t.eval("refused"), "0");
        // New text counts.
        t.b.composed("o", Instant::now());
        t.until("fullscreen", |b| b.fullscreen().is_some());
    }
}

/// What an input method gives back at Escape is not put in by the user.
#[test]
fn text_that_comes_back_is_no_click() {
    for seen in [true, false] {
        let mut t = Bench::at(&page());
        t.eval("document.body.insertAdjacentHTML('beforeend', '<input id=i style=position:absolute;top:0;left:0;width:600px;height:200px>'); onmousedown = null; setInterval(() => a.requestFullscreen().catch(() => refused++), 10); 1");
        t.click_page();
        t.until("fullscreen", |b| b.fullscreen().is_some());
        for text in ["ka", "kana", "KANJI"] {
            t.b.compose(text, None, Instant::now());
            t.run(50);
        }
        if seen {
            t.b.escape_seen();
            t.b.compose("kana", None, Instant::now());
            // Not even one that was not there before.
            t.b.compose("kan", None, Instant::now());
        } else {
            t.key("Escape");
            t.b.compose("kana", None, Instant::now());
        }
        t.run(300);
        assert_eq!(t.b.fullscreen(), None, "{seen}");
        assert_eq!(t.eval("i.value"), if seen { "kan" } else { "kana" });
    }
}

/// The browser hears of Escape before the window does. Whatever of the key comes
/// after that is for nobody.
#[test]
fn escape_that_was_seen_before() {
    for comes in ["both", "release", "nothing"] {
        let mut t = Bench::at(&page());
        t.b.escape_seen();
        assert_eq!(t.eval("keys.join()"), "", "it means nothing without fullscreen");
        t.fill();
        t.b.escape_seen();
        assert_eq!(t.b.fullscreen(), None);
        let (k, m) = parse_key("Escape").unwrap();
        if comes == "both" {
            t.b.key(&k, m, Instant::now());
            t.b.key_again(&k, m, Instant::now());
        }
        if comes != "nothing" {
            t.b.key_up(&k, m);
        }
        t.is_out();
        assert_eq!(t.eval("keys.join()"), "", "{comes}");
        // The next one is the page's again.
        if comes != "nothing" {
            t.key("Escape");
        } else {
            // An input method has kept all of it.
            t.run(600);
            t.b.key(&k, m, Instant::now());
            t.b.key_up(&k, m);
        }
        t.run(50);
        assert_eq!(t.eval("keys.join()"), "keydownEscape,keyupEscape", "{comes}");
        // And again.
        t.fill();
        t.b.escape_seen();
        t.is_out();
    }
}
