//! What a user meets with a page in a process of its own (`--page-processes`): where it
//! begins, its icon, what is said when the process ends, and pages of any length.
#![cfg(target_os = "macos")]

use std::io::{BufRead, BufReader, Write};
use std::net::TcpListener;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::mpsc::{channel, Receiver};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use lean_ipc::access::{state, Role, Touch};
use lean_window::input::{Key, Mods};
use lean_window::{Browser, Options};

const SIZE: (u32, u32) = (600, 400);

type Asked = Arc<Mutex<Vec<String>>>;

/// A server with these pages: path, type and body.
fn serve(pages: Vec<(&'static str, &'static str, Vec<u8>)>, asked: Asked) -> String {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let at = format!("http://127.0.0.1:{}", listener.local_addr().unwrap().port());
    std::thread::spawn(move || {
        for mut stream in listener.incoming().flatten() {
            let mut lines = BufReader::new(stream.try_clone().unwrap()).lines().map_while(Result::ok);
            let request = lines.next().unwrap_or_default();
            let path = request.split(' ').nth(1).unwrap_or_default().to_owned();
            lines.take_while(|l| !l.is_empty()).for_each(drop);
            asked.lock().unwrap().push(if request.starts_with("POST ") { format!("POST {path}") } else { path.clone() });
            let (status, kind, body) = pages.iter().find(|p| path.split('?').next() == Some(p.0)).map_or(("404 X", "text/plain", &[][..]), |p| ("200 OK", p.1, &p.2));
            let _ = write!(stream, "HTTP/1.1 {status}\r\nconnection: close\r\ncache-control: no-store\r\ncontent-type: {kind}\r\ncontent-length: {}\r\n\r\n", body.len());
            let _ = stream.write_all(body);
        }
    });
    at
}

struct Bench {
    b: Browser,
    pixels: Vec<u32>,
    /// How many frames were drawn.
    drawn: usize,
    wake: Receiver<()>,
    at: String,
    asked: Asked,
}

impl Bench {
    fn new(pages: Vec<(&'static str, &'static str, Vec<u8>)>) -> Bench {
        Bench::with(pages, env!("CARGO_BIN_EXE_leanium-page").into())
    }

    fn with(pages: Vec<(&'static str, &'static str, Vec<u8>)>, program: PathBuf) -> Bench {
        let asked = Asked::default();
        let at = serve(pages, asked.clone());
        let (tx, wake) = channel();
        let waker = Arc::new(move || {
            let _ = tx.send(());
        });
        let options = Options { page_processes: true, page_program: Some(program), system_pressure: false, ..Options::default() };
        Bench { b: Browser::new(options, SIZE, 1.0, waker), pixels: vec![0; (SIZE.0 * SIZE.1) as usize], drawn: 0, wake, at, asked }
    }

    fn html(body: &str) -> Bench {
        Bench::new(vec![("/", "text/html", format!("<!doctype html>{body}").into_bytes())])
    }

    fn step(&mut self) {
        let _ = self.wake.recv_timeout(Duration::from_millis(5));
        self.b.update(Instant::now());
        if self.b.needs_frame() {
            self.b.draw(&mut self.pixels, Instant::now());
            self.drawn += 1;
        }
    }

    fn until(&mut self, what: &str, mut done: impl FnMut(&mut Bench) -> bool) {
        let start = Instant::now();
        while !done(self) {
            assert!(start.elapsed() < Duration::from_secs(20), "waiting for: {what}; {:?}, {}", self.b.title(), self.b.tabs_line());
            self.step();
        }
    }

    fn go(&mut self, path: &str) {
        self.b.navigate(&format!("{}{path}", self.at), Instant::now());
        self.step();
        self.until(path, |t| t.b.complete() && !t.b.loading());
    }

    /// The colour in the middle of the window.
    fn middle(&self) -> u32 {
        self.pixels[(SIZE.1 / 2 * SIZE.0 + SIZE.0 / 2) as usize] & 0xff_ffff
    }
}

#[test]
fn a_page_begins_where_its_address_leads() {
    let mut t = Bench::html("<style>body{margin:0}p{margin:0;height:3000px}</style><p>top</p><h2 id=part style='margin:0'>part</h2><p>end</p>");
    t.go("/#part");
    assert_eq!(t.b.scroll().0.1, 3000.0);
    t.go("/#nothing");
    assert_eq!(t.b.scroll().0.1, 0.0);
}

#[test]
fn failed_picture_uses_the_selected_source() {
    let mut t = Bench::new(vec![
        ("/", "text/html", br#"<!doctype html><style>body{font:16px/20px sans-serif}</style>
            <picture><source srcset="/missing.png 1x">
            <img src="/good.png" width=40 height=40 title="Portrait of a person who writes"
                 onerror="if(this.width > 100) document.title='fallback'"></picture>"#.to_vec()),
        ("/good.png", "image/png", PICTURE.to_vec()),
    ]);
    t.go("/");
    t.until("alternative text in onerror", |t| t.b.title() == "fallback");
}

/// A red picture, 2 by 2.
const PICTURE: &[u8] = b"\x89\x50\x4e\x47\x0d\x0a\x1a\x0a\x00\x00\x00\x0d\x49\x48\x44\x52\x00\x00\x00\x02\x00\x00\x00\x02\x08\x02\x00\x00\x00\xfd\xd4\x9a\x73\x00\x00\x00\x10\x49\x44\x41\x54\x78\x9c\x63\xf8\xcf\xc0\x00\x44\x0c\x10\x0a\x00\x1f\xee\x03\xfd\x8b\x5f\x14\xd4\x00\x00\x00\x00\x49\x45\x4e\x44\xae\x42\x60\x82";

#[test]
fn a_tab_has_the_icon_of_its_page() {
    let page = |icon: &str| format!("<!doctype html><title>t</title><link rel=icon href='{icon}'>text").into_bytes();
    let mut t = Bench::new(vec![("/", "text/html", page("/icon")), ("/bad", "text/html", page("/broken")), ("/icon", "image/png", PICTURE.to_vec()), ("/broken", "image/png", b"no picture".to_vec())]);
    t.go("/");
    t.until("the icon", |t| t.b.has_icon());
    t.go("/bad");
    t.until("the file", |t| t.asked.lock().unwrap().iter().any(|p| p == "/broken"));
    for _ in 0..50 {
        t.step();
    }
    assert!(!t.b.has_icon());
}

/// With one process and with one for the page.
#[test]
fn an_icon_can_be_a_drawing() {
    const DRAWING: &str = "<svg xmlns='http://www.w3.org/2000/svg' viewBox='0 0 8 8'><rect width='8' height='8' fill='red'/></svg>";
    let page = |icon: &str| format!("<!doctype html><title>t</title><link rel=icon type=image/svg+xml href=\"{icon}\">text").into_bytes();
    let data = format!("data:image/svg+xml,{}", DRAWING.replace('#', "%23"));
    let pages = || vec![
        ("/", "text/html", page("/icon.svg")), ("/bad", "text/html", page("/broken.svg")), ("/data", "text/html", page(&data)),
        ("/icon.svg", "image/svg+xml", DRAWING.into()), ("/broken.svg", "image/svg+xml", b"<svg".to_vec()),
    ];
    for page_processes in [true, false] {
        let mut t = Bench::new(pages());
        if !page_processes {
            let (tx, wake) = channel();
            let waker = Arc::new(move || drop(tx.send(())));
            let options = Options { page_processes, system_pressure: false, ..Options::default() };
            (t.b, t.wake) = (Browser::new(options, SIZE, 1.0, waker), wake);
        }
        for path in ["/", "/data"] {
            t.go(path);
            t.until("the icon", |t| t.b.has_icon());
            t.go("/bad");
            t.until("the file", |t| t.asked.lock().unwrap().iter().any(|p| p == "/broken.svg"));
            t.until("no icon", |t| !t.b.has_icon());
        }
    }
}

impl Bench {
    fn count(&self, path: &str) -> usize {
        self.asked
            .lock()
            .unwrap()
            .iter()
            .filter(|p| p.as_str() == path)
            .count()
    }

    fn click(&mut self, x: f32, y: f32) {
        self.b.pointer_moved(x, y);
        self.b.pointer_pressed(Mods::default(), Instant::now());
        self.b.pointer_released(false, Instant::now());
    }

    fn stopped(&mut self) {
        self.until("the crash page", |t| t.b.tabs_line().contains("*stopped "));
        assert!(!self.b.loading());
    }
}

#[test]
fn every_crash_waits_for_the_reload_button() {
    let mut t = Bench::html("<title>t</title><style>body{margin:0;background:#123456}p{height:3000px}</style><p>text</p>");
    t.b.read_aloud(true);
    t.go("/");
    t.b.scroll_to(500.0, Instant::now());
    t.until("the scroll", |t| t.b.scroll().0.1 == 500.0);
    for attempt in 1..=4 {
        assert!(t.b.crash("/"));
        t.stopped();
        t.until("the alert", |t| {
            t.b.reading().is_some_and(|r| {
                r.find("Alert", "crashed")
                    .or_else(|| r.find("Alert", "abgestürzt"))
                    .is_some()
            })
        });
        let (id, button) = t.b.reading().unwrap().focused().unwrap();
        assert_eq!(button.role, Role::Button);
        assert!(button.is(state::PRESSABLE) && button.is(state::FOCUSABLE));
        assert!(matches!(button.name.as_str(), "Reload" | "Neu laden"));
        let [x, y, w, h] = button.area;
        assert!(w < 200.0 && h < 60.0);
        let pixel = |x: f32, y: f32| t.pixels[y as usize * SIZE.0 as usize + x as usize];
        assert_ne!(pixel(x + 10.0, y + h / 2.0), pixel(x - 10.0, y + h / 2.0));
        t.click(x - 1.0, y + h / 2.0);
        for _ in 0..30 {
            t.step();
        }
        assert_eq!((t.count("/"), t.b.loading()), (attempt, false));
        match attempt {
            1 => t.click(x + w / 2.0, y + h / 2.0),
            2 => {
                let (key, mods) = lean_window::input::parse_key("cmd+l").unwrap();
                t.b.key(&key, mods, Instant::now());
                t.b.key(&Key::Tab, Mods::default(), Instant::now());
                assert!(t.b.key(&Key::Enter, Mods::default(), Instant::now()));
            }
            3 => assert!(t
                .b
                .key(&Key::Text(" ".into()), Mods::default(), Instant::now())),
            _ => {
                assert!(t.b.reader_wants(id, Touch::Focus, Instant::now()));
                assert!(!t.b.loading());
                assert!(t.b.reader_wants(id, Touch::Press, Instant::now()));
            }
        }
        t.until("manual reload", |t| {
            t.count("/") == attempt + 1 && t.b.complete()
        });
        assert_eq!((t.b.scroll().0 .1, t.middle()), (500.0, 0x123456));
        assert!(!t.b.tabs_line().contains("stopped"));
    }
}

#[test]
fn a_background_crash_waits_even_when_selected() {
    let (program, sign) = signed("behind");
    let mut t = Bench::with(
        vec![(
            "/",
            "text/html",
            b"<!doctype html><title>t</title>text".to_vec(),
        )],
        program,
    );
    t.go("/");
    t.b.open_tab("about:newtab", false, Instant::now());
    t.until("the new tab", |t| t.b.complete());
    signal(&sign, "-KILL");
    t.until("the background crash", |t| {
        t.b.tabs_line().contains("stopped ")
    });
    assert!(t.b.complete());
    t.b.select_tab(0, Instant::now());
    t.stopped();
    for _ in 0..50 {
        t.step();
    }
    assert_eq!(t.count("/"), 1);
    assert_eq!(t.b.saved().tabs[0].wake, lean_window::recover::Wake::Asked);
    t.b.reload(false, Instant::now());
    t.until("the page", |t| t.b.complete());
    assert_eq!(t.b.title(), "t");
}

#[test]
fn a_crashed_form_result_never_posts_again() {
    let mut t = Bench::new(vec![
        (
            "/",
            "text/html",
            b"<!doctype html><form method=post action=/sent></form><script>0</script>".to_vec(),
        ),
        (
            "/sent",
            "text/html",
            b"<!doctype html><title>sent</title>".to_vec(),
        ),
    ]);
    t.go("/");
    t.b.eval("document.querySelector('form').submit(); 0");
    t.until("the result", |t| t.b.complete() && t.b.title() == "sent");
    assert_eq!(t.count("POST /sent"), 1);
    assert!(t.b.crash("/sent"));
    t.stopped();
    assert_eq!(t.count("/sent"), 0);
    t.b.key(&Key::Enter, Mods::default(), Instant::now());
    t.until("a GET", |t| t.b.complete() && t.count("/sent") == 1);
    assert_eq!(t.count("POST /sent"), 1);
}

#[test]
fn a_page_is_as_long_as_it_is() {
    // Pictures of all of it would be 480 MB.
    let mut t = Bench::html("<title>t</title><style>body{margin:0}div{height:200000px;background:#abcdef}p{margin:0;height:400px;background:#123456}</style><div></div><p id=end></p>");
    t.go("/");
    let end = t.b.scroll().1.1;
    assert!(end > 200_000.0 && t.middle() == 0xabcdef);
    for (to, color) in [(end, 0x123456), (100_000.0, 0xabcdef), (end, 0x123456), (0.0, 0xabcdef)] {
        t.b.scroll_to(to, Instant::now());
        // Until a frame is drawn, `complete` is about the one before the scroll. The first one
        // that says so after it has to be right.
        let before = t.drawn;
        t.until("the rows there", |t| t.drawn > before && t.b.scroll().0.1 == to && t.b.complete());
        assert_eq!(t.middle(), color, "at {to}");
    }
}

#[test]
fn a_change_in_a_box_is_shown() {
    let mut t = Bench::html("<title>t</title><style>body{margin:0}div{height:400px;overflow:auto}p{margin:0;height:400px;background:#abcdef}p+p{background:#123456}</style><div id=box><p></p><p></p></div><script>0</script>");
    t.go("/");
    assert_eq!(t.middle(), 0xabcdef);
    // To and fro: rows that look as they did are not sent again, but shown.
    for (to, color) in [(400, 0x123456), (0, 0xabcdef), (400, 0x123456)] {
        t.b.eval(&format!("document.getElementById('box').scrollTop = {to}"));
        t.until("the other half", |t| t.middle() == color);
    }
}

#[test]
fn eval_before_the_first_picture_is_delivered_once() {
    let mut t = Bench::html("<script>0</script><body>first");
    t.b.navigate(&format!("{}/", t.at), Instant::now());
    assert!(t.b.loading());
    t.b.eval("window.calls = (window.calls || 0) + 1");
    t.until("first answer", |t| {
        let Some(answer) = t.b.take_evaluated() else {
            return false;
        };
        assert_eq!(answer.unwrap(), "1");
        true
    });
    t.b.eval("window.calls");
    t.until("number of calls", |t| {
        t.b.take_evaluated().is_some_and(|r| r.as_deref() == Ok("1"))
    });
}

#[test]
fn a_slow_animation_cannot_starve_eval_or_the_next_layout() {
    let mut t = Bench::html(
        "<body><script>
        window.framesDone = 0;
        function step() {
            const start = performance.now();
            while (performance.now() - start < 20) {}
            if (!window.finished) {
                document.body.style.height = (600 + ++window.framesDone % 2) + 'px';
                requestAnimationFrame(step);
            }
        }
        requestAnimationFrame(step);
        </script>",
    );
    t.go("/");
    let first = t.b.layout_id();
    t.until("animation", |t| t.b.layout_id() != first);
    t.b.eval("window.finished = true; document.body.style.height = '3000px'; 42");
    t.until("answer during animation", |t| {
        let Some(answer) = t.b.take_evaluated() else {
            return false;
        };
        assert_eq!(answer.unwrap(), "42");
        true
    });
    t.until("the taller page", |t| t.b.scroll().1.1 > 2000.0);
}

/// The process of the page only says where it is, and paints nothing.
#[test]
fn a_spinner_turns_without_a_new_layout() {
    let mut t = Bench::html("<title>t</title><style>@keyframes r{to{transform:rotate(1turn)}}body{margin:0}</style>\
        <div style='position:absolute;left:290px;top:185px;width:20px;height:4px;background:#ff0000;animation:r 1s linear infinite'></div>\
        <p style='position:absolute;top:0'>words</p>");
    t.go("/");
    // It begins on the page and is taken off it with the next layout.
    let wait = |t: &mut Bench, time: u64, seen: &mut dyn FnMut(&Bench)| {
        let end = Instant::now() + Duration::from_millis(time);
        while Instant::now() < end {
            t.step();
            seen(t);
        }
    };
    wait(&mut t, 700, &mut |_| ());
    let (layout, mut looks) = (t.b.layout_id(), std::collections::HashSet::new());
    wait(&mut t, 1500, &mut |t| {
        looks.insert(t.pixels.clone());
    });
    assert!(looks.len() > 15, "{} pictures", looks.len());
    assert_eq!(t.b.layout_id(), layout);
}

/// It was only told of changes, so pages moved for those who had said no before.
#[test]
fn a_page_knows_from_the_start_that_less_motion_is_wanted() {
    let mut t = Bench::html("<title>-</title><script>document.title = matchMedia('(prefers-reduced-motion: reduce)').matches</script>");
    t.b.set_reduced_motion(true);
    t.go("/");
    t.until("less motion", |t| t.b.title() == "true");
}

/// The program for pages, and a file to which each one that starts adds its number.
fn signed(name: &str) -> (PathBuf, PathBuf) {
    use std::os::unix::fs::PermissionsExt;
    let run = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let dir =
        Path::new(env!("CARGO_TARGET_TMPDIR")).join(format!("{name}-{}-{run}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let (program, sign) = (dir.join("page"), dir.join("started"));
    std::fs::write(&program, format!("#!/bin/sh\necho $$ >> '{}'\nexec '{}'\n", sign.display(), env!("CARGO_BIN_EXE_leanium-page"))).unwrap();
    std::fs::set_permissions(&program, std::fs::Permissions::from_mode(0o755)).unwrap();
    (program, sign)
}

#[test]
fn a_missing_helper_never_runs_the_document_in_the_window() {
    let absent = Path::new(env!("CARGO_TARGET_TMPDIR")).join("absent-page-helper");
    let mut t = Bench::with(
        vec![(
            "/",
            "text/html",
            b"<!doctype html><title>untrusted</title>".to_vec(),
        )],
        absent,
    );
    t.b.navigate(&format!("{}/", t.at), Instant::now());
    t.stopped();
    t.b.reload(false, Instant::now());
    t.stopped();
    assert_eq!(t.count("/"), 2);
    t.b.navigate("about:newtab", Instant::now());
    t.until("internal navigation", |t| t.b.complete());
}

/// Only the helper started for this test. The wrapper execs it in place.
fn signal(sign: &Path, signal: &str) {
    let started = std::fs::read_to_string(sign).unwrap();
    let pid = started.trim().parse::<u32>().unwrap();
    assert!(pid > 1);
    assert!(Command::new("/bin/kill")
        .args([signal, &pid.to_string()])
        .status()
        .unwrap()
        .success());
}

#[test]
fn a_disconnect_before_first_layout_replaces_the_old_page() {
    let (program, sign) = signed("early-loss");
    let mut t = Bench::with(
        vec![(
            "/early",
            "text/html",
            b"<!doctype html><script>alert('before')</script><title>back</title>".to_vec(),
        )],
        program,
    );
    t.b.navigate("about:newtab", Instant::now());
    t.until("the original page", |t| t.b.complete());
    t.b.navigate(&format!("{}/early", t.at), Instant::now());
    t.until("the parser waiting for a dialog", |t| {
        t.b.dialog().is_some()
    });
    assert!(t.b.loading());
    signal(&sign, "-KILL");
    t.stopped();
    assert!(t.b.dialog().is_none());
    assert!(t.b.address().ends_with("/early"));
    assert_eq!(t.count("/early"), 1);
    t.b.reload(false, Instant::now());
    t.until("the new helper", |t| t.b.dialog().is_some());
    t.b.answer_dialog(true, false);
    t.until("the destination", |t| {
        t.b.complete() && t.b.title() == "back"
    });
    t.b.traverse(-1, Instant::now());
    t.until("back", |t| t.b.complete() && t.b.url() == "about:newtab");
}

#[test]
fn a_blocked_idle_process_is_given_up() {
    let (program, sign) = signed("hung");
    let mut t = Bench::with(
        vec![(
            "/",
            "text/html",
            b"<!doctype html><title>ready</title>".to_vec(),
        )],
        program,
    );
    t.go("/");
    t.until("idle", |t| t.b.settled());
    signal(&sign, "-STOP");
    let end = Instant::now() + Duration::from_secs(50);
    while !t.b.tabs_line().contains("*stopped ") {
        assert!(Instant::now() < end, "the page thread never answered");
        t.step();
    }
    assert_eq!(t.count("/"), 1);
    t.b.reload(false, Instant::now());
    t.until("another helper", |t| t.b.complete());
    assert_eq!(t.count("/"), 2);
}

#[test]
fn a_process_starts_while_its_document_is_fetched() {
    let (program, sign) = signed("ahead");
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let at = format!("http://127.0.0.1:{}/", listener.local_addr().unwrap().port());
    let seen = sign.clone();
    std::thread::spawn(move || {
        for mut stream in listener.incoming().flatten() {
            let seen = seen.clone();
            // A connection may be made ahead of time and say nothing.
            std::thread::spawn(move || {
                let lines = BufReader::new(stream.try_clone().unwrap()).lines().map_while(Result::ok);
                lines.take_while(|l| !l.is_empty()).for_each(drop);
                // No answer before the process is there.
                let end = Instant::now() + Duration::from_secs(10);
                while !seen.exists() && Instant::now() < end {
                    std::thread::sleep(Duration::from_millis(2));
                }
                let title = if seen.exists() { "ahead" } else { "late" };
                let body = format!("<!doctype html><title>{title}</title><p>text");
                let _ = write!(stream, "HTTP/1.1 200 OK\r\nconnection: close\r\ncontent-type: text/html\r\ncontent-length: {}\r\n\r\n{body}", body.len());
            });
        }
    });
    let (tx, wake) = channel();
    let waker = Arc::new(move || {
        let _ = tx.send(());
    });
    let options = Options { page_processes: true, page_program: Some(program), system_pressure: false, ..Options::default() };
    let mut t = Bench { b: Browser::new(options, SIZE, 1.0, waker), pixels: vec![0; (SIZE.0 * SIZE.1) as usize], drawn: 0, wake, at, asked: Asked::default() };
    t.go("");
    assert_eq!(t.b.title(), "ahead");
}

#[test]
fn a_process_without_a_page_ends() {
    // Neither an error nor an answer without a page has any use for it.
    let (program, sign) = signed("unused");
    let mut t = Bench::with(vec![("/", "text/html", b"<!doctype html><title>t</title>".to_vec())], program);
    let nothing = TcpListener::bind("127.0.0.1:0").unwrap();
    let empty = format!("http://{}/", nothing.local_addr().unwrap());
    std::thread::spawn(move || {
        for mut stream in nothing.incoming().flatten() {
            std::thread::spawn(move || {
                let lines = BufReader::new(stream.try_clone().unwrap()).lines().map_while(Result::ok);
                lines.take_while(|l| !l.is_empty()).for_each(drop);
                let _ = write!(stream, "HTTP/1.1 204 No Content\r\nconnection: close\r\n\r\n");
            });
        }
    });
    // Nobody listens there any more.
    let closed = format!("http://{}/", TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap());
    let started = || std::fs::read_to_string(&sign).unwrap_or_default().lines().map(str::to_owned).collect::<Vec<_>>();
    let runs = |id: &str| Command::new("ps").args(["-p", id]).output().unwrap().status.success();
    t.go("/");
    assert_eq!(started().len(), 1);
    t.b.navigate(&empty, Instant::now());
    t.until("no page", |t| !t.b.loading());
    assert_eq!(t.b.title(), "t");
    t.b.navigate(&closed, Instant::now());
    t.until("the error", |t| !t.b.loading() && t.b.complete() && t.b.title() != "t");
    // One that was given up before it ran has not signed, so there may be fewer than three.
    t.until("the end of all of them", |_| !started().iter().any(|id| runs(id)));
}

/// The fence of the process closes what the system would say of both.
#[test]
fn a_page_knows_the_time_zone_and_which_films_are_played() {
    use lean_sys::video::{decodes, Codec};
    let mut t = Bench::html(
        r#"<title>x</title><script>
const plays = type => document.createElement('video').canPlayType(type) !== '';
document.title = ['is', Intl.DateTimeFormat().resolvedOptions().timeZone, plays('video/webm; codecs="vp9"'), plays('video/mp4; codecs="av01.0.05M.08"')].join(' ');
</script>"#,
    );
    let zone = lean_sys::time_zone().unwrap_or("UTC".into());
    let wanted = format!("is {zone} {} {}", decodes(Codec::Vp9), decodes(Codec::Av1));
    t.go("/");
    t.until(&wanted, |t| t.b.title() == wanted);
}

const TIMED: &str = "<title>-</title><script src='/x.js'></script><script>
onload = async () => {
    await (await fetch('/data?1')).text();
    setTimeout(() => {
        const [page] = performance.getEntriesByType('navigation');
        const parts = performance.getEntriesByType('resource');
        const sound = (e) => e.startTime <= e.requestStart && e.requestStart <= e.responseStart && e.responseStart <= e.responseEnd && e.decodedBodySize > 0;
        const names = parts.map((e) => e.initiatorType + ' ' + e.responseStatus + ' ' + sound(e)).join();
        document.title = [page?.responseStatus, names, new URL(document.referrer || 'http://none/none').pathname].join(';');
    }, 100);
};</script>";

#[test]
fn a_page_knows_how_long_its_requests_took_and_who_led_to_it() {
    let mut t = Bench::new(vec![
        ("/", "text/html", b"<!doctype html><title>first</title><a id=a href='/two'>two</a><script>0</script>".to_vec()),
        ("/two", "text/html", format!("<!doctype html>{TIMED}").into_bytes()),
        ("/x.js", "text/javascript", b"window.x = 1".to_vec()),
        ("/data", "text/plain", b"some words".to_vec()),
    ]);
    t.go("/");
    t.b.eval("document.getElementById('a').click(); 0");
    t.until("the times", |t| t.b.title() == "200;script 200 true,fetch 200 true;/");
}

#[test]
fn a_link_to_a_passage_scrolls_to_it() {
    let page = "<title>-</title><div style='height:5000px'></div><p>some rare words</p><div style='height:5000px'></div>\
        <script>onscroll = () => document.title = scrollY > 4000 && scrollY < 5100 && !location.href.includes('rare') ? 'there' : 'no';</script>";
    let mut t = Bench::html(page);
    t.go("/#:~:text=rare%20words");
    t.until("the passage", |t| t.b.title() == "there");
}
