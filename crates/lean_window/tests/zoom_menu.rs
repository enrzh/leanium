//! The size of pages and the context menu, with and without page processes. Nothing
//! here copies anything: the clipboard is that of the user. See `lean_shell`'s
//! `tests/session.rs` for that.
#![cfg(target_os = "macos")]

use std::io::{Read, Write};
use std::net::TcpListener;
use std::path::PathBuf;
use std::sync::mpsc::{channel, Receiver};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use lean_net::{OnLocked, Profile, ProfileOptions};
use lean_window::input::{parse_key, Mods};
use lean_window::ui::{HEIGHT, ROW};
use lean_window::{Browser, Options, Pasteboard};

const SIZE: (u32, u32) = (600, 400);

type Asked = Arc<Mutex<Vec<String>>>;

const STYLE: &str = "<!doctype html><style>*{margin:0;border:0}a,p,img,input,iframe{display:block;height:40px;width:300px}</style>";

fn page(path: &str) -> &'static str {
    match path {
        "/zoom" => {
            "<title>-</title><div id=d style='width:100px;height:50px;background:#f00'></div><div style='height:3000px'></div>
             <script>
             const say = () => document.title = [innerWidth, devicePixelRatio, matchMedia('(max-width: 400px)').matches].join(' ');
             onresize = say; onload = say; d.onclick = (e) => document.title = 'hit ' + Math.round(e.clientX) + ' ' + Math.round(e.clientY);
             </script>"
        }
        "/frame" => {
            "<title>-</title><iframe src='/inner' style='width:200px;height:100px'></iframe>
             <script>onmessage = (e) => document.title = e.data;</script>"
        }
        "/inner" => {
            "<a href='/next'>in the frame</a><script>const say = () => parent.postMessage(innerWidth + ' ' + devicePixelRatio, '*');
             onresize = say; onload = say;</script>"
        }
        "/menu" => {
            "<title>menu</title><a href='/next?a b'>link</a><img src='/i.svg'><input id=f value=words>
             <p id=no>no menu</p><p>nothing</p>
             <script>no.oncontextmenu = (e) => { document.title = 'prevented'; e.preventDefault(); };</script>"
        }
        "/next" | "/next?a%20b" => "<title>next</title>next",
        _ => "",
    }
}

fn serve() -> (String, Asked) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let at = format!("http://{}", listener.local_addr().unwrap());
    let asked = Asked::default();
    let theirs = asked.clone();
    std::thread::spawn(move || {
        for mut stream in listener.incoming().flatten() {
            let (mut got, mut chunk) = (Vec::new(), [0u8; 2048]);
            while !got.windows(4).any(|w| w == b"\r\n\r\n") {
                match stream.read(&mut chunk) {
                    Ok(n) if n > 0 => got.extend_from_slice(&chunk[..n]),
                    _ => break,
                }
            }
            let path = String::from_utf8_lossy(&got).split(' ').nth(1).unwrap_or("").to_owned();
            let (kind, body) = match path.as_str() {
                "/i.svg" => ("image/svg+xml", "<svg xmlns='http://www.w3.org/2000/svg' width='300' height='40'><rect width='300' height='40' fill='blue'/></svg>".to_owned()),
                path => ("text/html; charset=utf-8", format!("{STYLE}{}", page(path))),
            };
            theirs.lock().unwrap().push(path);
            let _ = write!(stream, "HTTP/1.1 200 OK\r\ncontent-type: {kind}\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}", body.len());
        }
    });
    (at, asked)
}

struct Bench {
    b: Browser,
    pixels: Vec<u32>,
    wake: Receiver<()>,
    dir: PathBuf,
}

impl Drop for Bench {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

impl Bench {
    fn new(name: &str, page_processes: bool, options: Options) -> Bench {
        let dir = std::env::temp_dir().join(format!("lean_window-zoom-menu-{name}-{page_processes}-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let (tx, wake) = channel();
        let waker = Arc::new(move || {
            let _ = tx.send(());
        });
        let page_program = page_processes.then(|| env!("CARGO_BIN_EXE_leanium-page").into());
        let options = Options { page_processes, page_program, downloads: Some(dir.clone()), ..options };
        Bench { b: Browser::new(options, SIZE, 1.0, waker), pixels: vec![0; (SIZE.0 * SIZE.1) as usize], wake, dir }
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
            assert!(start.elapsed() < Duration::from_secs(20), "waiting for: {what}; {:?}, menu {:?}", self.b.title(), self.b.menu());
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

    fn key(&mut self, name: &str) {
        let (k, m) = parse_key(name).unwrap();
        self.b.key(&k, m, Instant::now());
        self.b.key_up(&k, m);
    }

    /// Clicks at a point of the window below the bars.
    fn click(&mut self, x: f32, y: f32, mods: Mods) {
        self.b.pointer_moved(x, y + HEIGHT);
        self.b.pointer_pressed(mods, Instant::now());
        self.b.pointer_released(false, Instant::now());
    }

    fn right_click(&mut self, x: f32, y: f32, mods: Mods) {
        self.b.pointer_moved(x, y + HEIGHT);
        self.b.secondary(true, mods, Instant::now());
        self.b.secondary(false, mods, Instant::now());
    }

    /// The menu that opens there. What cannot be chosen is in brackets.
    fn menu(&mut self, x: f32, y: f32) -> Vec<String> {
        self.right_click(x, y, Mods::default());
        self.opened()
    }

    fn opened(&mut self) -> Vec<String> {
        self.until("a menu", |t| t.b.menu().is_some());
        let all = self.b.menu().unwrap();
        all.into_iter().map(|(label, usable)| if usable { label } else { format!("({label})") }).collect()
    }

    fn red(&self) -> usize {
        let from = (HEIGHT as u32 * SIZE.0) as usize;
        self.pixels[from..].iter().filter(|p| **p & 0x00ff_ffff == 0x00ff_0000).count()
    }
}

/// Runs it both ways.
fn both(name: &str, f: impl Fn(&mut Bench, &str, &Asked)) {
    for page_processes in [false, true] {
        let (at, asked) = serve();
        f(&mut Bench::new(name, page_processes, Options::default()), &at, &asked);
    }
}

#[test]
fn a_page_is_laid_out_for_its_size() {
    both("zoom", |t, at, _| {
        t.open(&format!("{at}/zoom"));
        t.titled("600 1 false");
        t.until("the box", |t| t.red() == 5000);
        for _ in 0..5 {
            t.key("cmd++");
        }
        assert_eq!(t.b.zoom(), 200);
        t.titled("300 2 true");
        t.until("a larger box", |t| t.red() == 20_000);
        // A point of the window is another one of the page.
        t.click(150.0, 80.0, Mods::default());
        t.titled("hit 75 40");
        t.key("cmd+0");
        t.titled("600 1 false");
        t.until("the box as before", |t| t.red() == 5000 && t.b.settled());
        t.key("cmd+-");
        assert_eq!(t.b.zoom(), 90);
        // More than 8 device pixels for each of the page.
        t.b.resize(SIZE, 2.0, Instant::now());
        t.key("cmd+0");
        for _ in 0..12 {
            t.key("cmd+=");
        }
        assert_eq!(t.b.zoom(), 500);
        t.titled("60 10 true");
        t.until("rest", |t| t.b.settled());
    });
}

#[test]
fn frames_follow() {
    both("frames", |t, at, _| {
        t.open(&format!("{at}/frame"));
        t.titled("200 1");
        for _ in 0..4 {
            t.key("cmd++");
        }
        t.titled("200 1.75");
    });
}

#[test]
fn a_size_is_that_of_a_site_and_is_kept() {
    let dir = std::env::temp_dir().join(format!("lean_window-zoom-kept-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let (at, _) = serve();
    let kept = |keep: bool| {
        // It is free again once the last page of the old browser is gone.
        let options = ProfileOptions { on_locked: OnLocked::Fail, ..ProfileOptions::default() };
        let free = || (0..500).find_map(|_| {
            let opened = Profile::open_with(&dir, options.clone()).ok();
            opened.or_else(|| { std::thread::sleep(Duration::from_millis(10)); None })
        });
        Bench::new("kept", false, Options { profile: keep.then(|| free().unwrap()), ..Options::default() })
    };
    let mut t = kept(true);
    t.open(&format!("{at}/zoom"));
    t.key("cmd++");
    t.titled(&format!("{} 1.1 false", (600.0f32 / 1.1).round()));
    // Another tab of the site, and another site.
    t.b.open_tab(&format!("{at}/next"), false, Instant::now());
    t.titled("next");
    assert_eq!(t.b.zoom(), 110);
    t.open("about:newtab");
    assert_eq!(t.b.zoom(), 100);
    drop(t);
    let mut t = kept(true);
    t.open(&format!("{at}/next"));
    assert_eq!(t.b.zoom(), 110);
    drop(t);
    let mut private = kept(false);
    private.open(&format!("{at}/next"));
    assert_eq!(private.b.zoom(), 100);
    drop(private);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn the_menu_is_about_what_is_there() {
    both("menu", |t, at, _| {
        t.open(&format!("{at}/menu"));
        // The address is as the browser reads it.
        let link = [format!("({at}/next?a%20b)"), "Open Link in New Tab".into(), "Copy Link Address".into(), "Save Link".into()];
        assert_eq!(t.menu(5.0, 20.0), link);
        t.key("Escape");
        assert_eq!(t.b.menu(), None);
        assert_eq!(t.menu(50.0, 60.0), ["Open Image in New Tab", "Copy Image", "Copy Image Address", "Save Image"]);
        // Another press takes its place.
        let field = t.menu(5.0, 100.0);
        assert_eq!(field, ["Undo", "Redo", "(Cut)", "(Copy)", "Paste", "Select All"]);
        assert!(t.b.choose_menu("Select All", Instant::now()));
        t.until("the menu of the words", |t| {
            t.right_click(5.0, 100.0, Mods::default());
            let start = Instant::now();
            while t.b.menu().is_none() && start.elapsed() < Duration::from_secs(5) {
                t.step();
            }
            t.b.menu().is_some_and(|m| m.iter().any(|e| e.0 == "Search for \u{201c}words\u{201d}"))
        });
        // A click elsewhere closes it and does nothing else.
        t.click(550.0, 380.0, Mods::default());
        assert_eq!(t.b.menu(), None);
        assert_eq!(t.menu(5.0, 180.0), ["(Back)", "(Forward)", "Reload", "Save as PDF", "Enable print backgrounds", "Set print scale to 75%"]);
    });
}

#[test]
fn a_page_can_prevent_the_menu_but_not_with_shift() {
    both("prevented", |t, at, _| {
        t.open(&format!("{at}/menu"));
        t.right_click(5.0, 140.0, Mods::default());
        t.titled("prevented");
        for _ in 0..40 {
            t.step();
        }
        assert_eq!(t.b.menu(), None);
        t.right_click(5.0, 140.0, Mods { shift: true, ..Mods::default() });
        assert_eq!(t.opened()[2], "Reload");
        t.key("Escape");
        // Control stands for the other button, and the link is not followed.
        t.click(5.0, 20.0, Mods { ctrl: true, ..Mods::default() });
        assert_eq!(t.opened()[1], "Open Link in New Tab");
        assert_eq!((t.b.url(), t.b.tab_count().0), (format!("{at}/menu").as_str(), 1));
    });
}

#[test]
fn entries_do_what_they_say() {
    both("entries", |t, at, asked| {
        t.open(&format!("{at}/menu"));
        t.menu(5.0, 20.0);
        // By a click on the second entry, which opens a tab behind this one.
        t.click(20.0, 20.0 + 33.0, Mods::default());
        assert_eq!((t.b.menu(), t.b.tab_count()), (None, (2, 0)));
        t.until("the other page", |_| asked.lock().unwrap().iter().any(|p| p == "/next?a%20b"));
        t.menu(50.0, 60.0);
        t.key("Up");
        t.key("Enter");
        t.until("the file", |t| t.b.downloads().rows().iter().any(|r| r.state == "Saved"));
        let saved = std::fs::read_to_string(t.dir.join("i.svg")).unwrap();
        assert!(saved.starts_with("<svg"), "{saved}");
        t.open(&format!("{at}/next"));
        t.menu(300.0, 200.0);
        assert!(!t.b.choose_menu("Forward", Instant::now()) && t.b.choose_menu("Back", Instant::now()));
        t.until("the page before", |t| t.b.url().ends_with("/menu") && !t.b.loading());
    });
}

#[test]
fn an_image_is_copied_as_a_picture() {
    for page_processes in [false, true] {
        let (at, _) = serve();
        let copied = Arc::new(Mutex::new(Vec::new()));
        let theirs = copied.clone();
        let put = move |png: &[u8]| {
            theirs.lock().unwrap().push(png.to_vec());
            true
        };
        let pasteboard = Some(Pasteboard { formats: None, put_formats: None, text: Arc::new(String::new), put_text: Arc::new(|_| false), put_picture: Arc::new(put), put_secret: Arc::new(|_| false) });
        let mut t = Bench::new("copied", page_processes, Options { pasteboard, ..Options::default() });
        t.open(&format!("{at}/menu"));
        t.menu(50.0, 60.0);
        assert!(t.b.choose_menu("Copy Image", Instant::now()));
        t.until("the picture", |_| !copied.lock().unwrap().is_empty());
        let png = copied.lock().unwrap().remove(0);
        // Its size is in the header: 300 and 40.
        assert!(png.starts_with(b"\x89PNG") && png[16..24] == [0, 0, 1, 44, 0, 0, 0, 40]);
    }
}

#[test]
fn a_link_in_a_frame_has_a_menu() {
    both("in-frame", |t, at, _| {
        t.open(&format!("{at}/frame"));
        t.titled("200 1");
        assert_eq!(t.menu(5.0, 20.0)[..2], [format!("({at}/next)"), "Open Link in New Tab".into()]);
        // The menu goes with its page.
        t.open(&format!("{at}/next"));
        assert_eq!(t.b.menu(), None);
    });
}

#[test]
fn a_host_is_in_letters_only_where_that_is_safe() {
    let (at, _) = serve();
    let port = at.rsplit(':').next().unwrap();
    let options = || Options { languages: vec!["de-DE".into(), "ru".into()], ..Options::default() };
    let mut t = Bench::new("letters", false, options());
    t.open(&format!("http://xn--bcher-kva.localhost:{port}/next"));
    assert_eq!(t.b.address(), format!("http://b\u{fc}cher.localhost:{port}/next"));
    // Enter leads to the same page, whose address is what it was.
    t.key("cmd+l");
    t.key("Enter");
    t.until("the page", |t| t.b.complete() && !t.b.loading());
    assert_eq!(t.b.url(), format!("http://xn--bcher-kva.localhost:{port}/next"));
    // The first letter is Cyrillic.
    t.open(&format!("http://xn--pple-43d.localhost:{port}/next"));
    assert_eq!(t.b.address(), t.b.url());
}

#[test]
fn modified_clicks_and_return_choose_the_right_tab() {
    both("new-tab", |t, at, _| {
        t.open(&format!("{at}/menu"));
        t.click(15.0, 15.0, Mods::default());
        t.titled("next");
        assert_eq!(t.b.tab_count(), (1, 0));
        t.open(&format!("{at}/menu"));
        let mut mods = Mods {
            meta: true,
            ..Mods::default()
        };
        t.click(15.0, 15.0, mods);
        t.until("background", |t| t.b.tab_count() == (2, 0));
        mods.shift = true;
        t.click(15.0, 15.0, mods);
        t.titled("next");
        assert_eq!(t.b.tab_count(), (3, 1));
        t.key("cmd+l");
        t.key("cmd+enter");
        t.until("address in another tab", |t| {
            t.b.tab_count() == (4, 2) && t.b.title() == "next"
        });
    });
}

#[test]
fn reset_uses_the_configured_default() {
    both("default-zoom", |t, at, _| {
        t.open(&format!("{at}/menu"));
        t.key("cmd+l");
        for c in "about:settings?default-zoom=125".chars() {
            t.b.key(
                &lean_window::input::Key::Text(c.to_string()),
                Mods::default(),
                Instant::now(),
            );
        }
        t.key("enter");
        t.titled("Settings");
        t.open(&format!("{at}/zoom"));
        assert_eq!(t.b.zoom(), 125);
        t.key("cmd+=");
        assert_eq!(t.b.zoom(), 150);
        t.key("cmd+0");
        assert_eq!(t.b.zoom(), 125);
    });
}

/// A menu with more entries than there is room for is scrolled, by the wheel and by the keys.
#[test]
fn all_of_a_menu_can_be_reached_in_a_low_window() {
    both("low", |t, at, _| {
        t.open(&format!("{at}/menu"));
        // Room for four of the six.
        let low = (SIZE.0, HEIGHT as u32 + 110);
        t.b.resize(low, 1.0, Instant::now());
        t.pixels = vec![0; (low.0 * low.1) as usize];
        t.until("the low window", |t| t.b.settled());
        let last = 110.0 - 10.0;
        for by_key in [false, true] {
            // With the words selected there is one more below it.
            assert_eq!(t.menu(5.0, 100.0)[5], "Select All");
            t.step();
            let mut at = last;
            if by_key {
                t.key("End");
                at -= ROW;
            } else {
                t.b.pointer_moved(20.0, HEIGHT + last);
                t.b.scroll_pixels(0.0, 1000.0, Instant::now());
            }
            t.step();
            t.click(20.0, at, Mods::default());
            assert_eq!(t.b.menu(), None, "by key: {by_key}");
        }
        t.until("the words", |t| {
            t.right_click(5.0, 100.0, Mods::default());
            let start = Instant::now();
            while t.b.menu().is_none() && start.elapsed() < Duration::from_secs(5) {
                t.step();
            }
            t.b.menu().is_some_and(|m| m.iter().any(|e| e.0.starts_with("Search for")))
        });
        // Back to the first one.
        t.key("End");
        t.key("Home");
        t.step();
        t.click(20.0, 10.0, Mods::default());
        assert_eq!(t.b.menu(), None);
    });
}

/// The menu is in the language of the user.
#[test]
fn the_menu_is_in_german_too() {
    let (at, _) = serve();
    let mut t = Bench::new("german", false, Options { languages: vec!["de-DE".into()], ..Options::default() });
    t.open(&format!("{at}/menu"));
    assert_eq!(t.menu(5.0, 20.0)[1..], ["Link in neuem Tab öffnen", "Linkadresse kopieren", "Link speichern"]);
    t.key("Escape");
    assert_eq!(t.menu(50.0, 60.0), ["Bild in neuem Tab öffnen", "Bild kopieren", "Bildadresse kopieren", "Bild speichern"]);
    t.key("Escape");
    assert_eq!(t.menu(5.0, 100.0), ["Widerrufen", "Wiederholen", "(Ausschneiden)", "(Kopieren)", "Einfügen", "Alles auswählen"]);
    t.key("Escape");
    assert_eq!(t.menu(5.0, 180.0), ["(Zurück)", "(Vorwärts)", "Neu laden", "Als PDF sichern", "Hintergründe drucken", "Druckgröße auf 75 % setzen"]);
}
