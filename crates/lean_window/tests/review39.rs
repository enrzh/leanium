//! An independent review of what happens after a crash of the window, and of
//! moving pictures and refreshes in the real browser.
#![cfg(any(target_os = "macos", target_os = "linux"))]

use std::cell::RefCell;
use std::io::{Read, Write};
use std::net::TcpListener;
use std::os::unix::fs::PermissionsExt;
use std::os::unix::process::CommandExt;
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::sync::mpsc::{channel, Receiver};
use std::sync::Arc;
use std::time::{Duration, Instant};

use lean_window::input::Mods;
use lean_window::recover::{Saved, Wake};
use lean_window::ui::HEIGHT;
use lean_window::{Browser, Options};

const WATCHER: &str = env!("CARGO_BIN_EXE_leanium-watch");
const WINDOW: &str = env!("CARGO_BIN_EXE_leanium-window");

// ----- a window that crashes -----

/// A folder, and the process groups of the windows that work in it.
struct Dir(PathBuf, RefCell<Vec<u32>>);

impl Dir {
    fn new(name: &str) -> Dir {
        let dir = std::env::temp_dir().join(format!("lean_window-review39-{name}-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        Dir(dir.canonicalize().unwrap(), RefCell::default())
    }

    fn write(&self, name: &str, text: &str) -> String {
        let path = self.0.join(name);
        std::fs::write(&path, text.replace("DIR", self.0.to_str().unwrap())).unwrap();
        path.to_str().unwrap().to_owned()
    }

    fn read(&self, name: &str) -> String {
        let text = std::fs::read_to_string(self.0.join(name)).unwrap_or_default();
        text.replace(&format!("file://{}/", self.0.display()), "")
    }

    fn page(&self, name: &str, body: &str) {
        self.write(&format!("{name}.html"), &format!("<!doctype html><title>{name}</title><body style='margin:0'>{body}"));
    }

    /// Starts a window in a process group of its own, in which its watcher and
    /// the windows after it are as well.
    fn start(&self, window: &mut Command) -> Child {
        let child = window.process_group(0).spawn().unwrap();
        self.1.borrow_mut().push(child.id());
        child
    }

    /// Processes of these windows with the folder in their arguments: number
    /// and command. Only those are asked for: to read the arguments of any
    /// process of the system may take as long as that one is stuck.
    fn left(&self) -> Vec<(u32, String)> {
        let groups: Vec<String> = self.1.borrow().iter().map(u32::to_string).collect();
        if groups.is_empty() {
            return Vec::new();
        }
        let mut ps = Command::new("ps");
        ps.args(["-o", "pid=,command="]);
        if cfg!(target_os = "macos") {
            ps.args(["-g", &groups.join(",")]);
        } else {
            // There `-g` is for sessions.
            ps.arg("-ax");
        }
        let all = ps.output().unwrap().stdout;
        let all = String::from_utf8_lossy(&all).into_owned();
        let mine = all.lines().filter(|l| l.contains(self.0.to_str().unwrap()));
        mine.filter_map(|l| l.trim().split_once(' ')).map(|(p, c)| (p.parse().unwrap(), c.to_owned())).collect()
    }

    fn until_nobody_is_left(&self) {
        let start = Instant::now();
        while !self.left().is_empty() {
            assert!(start.elapsed() < Duration::from_secs(40), "left behind: {:?}", self.left());
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    /// Runs the first script in a window, and the second one in the window that
    /// comes back after a crash.
    fn twice(&self, first: &str, second: &str, from_outside: bool) {
        let first = self.write("1", first);
        let second = self.write("2", second);
        let again = self.write("window", &format!("#!/bin/sh\nexec {WINDOW} \"$@\" --script {second}\n"));
        std::fs::set_permissions(&again, std::fs::Permissions::from_mode(0o755)).unwrap();
        let mut w = self.start(
            Command::new(WINDOW)
                .args(["--offscreen", "--local-only", "--recover", &again, "--script", &first])
                .stdin(Stdio::null()),
        );
        if from_outside {
            std::thread::sleep(Duration::from_millis(2500));
            assert!(Command::new("kill").args(["-ABRT", &w.id().to_string()]).status().unwrap().success());
        }
        assert!(!w.wait().unwrap().success());
        until("the second window", || !self.read("out").is_empty());
        self.until_nobody_is_left();
    }
}

impl Drop for Dir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn until(what: &str, done: impl Fn() -> bool) {
    let start = Instant::now();
    while !done() {
        assert!(start.elapsed() < Duration::from_secs(40), "waiting for: {what}");
        std::thread::sleep(Duration::from_millis(5));
    }
}

/// Addresses are long; one that is too long costs the tab its address only, not
/// its place nor the blame.
#[test]
fn a_long_address_does_not_blame_another_tab() {
    for (length, back) in [(2100, true), (40_000, false)] {
        let dir = Dir::new("long");
        dir.page("a", "a");
        dir.page("b", "b");
        let long = "x".repeat(length);
        dir.twice(
            &format!("open DIR/a.html\nwait-loaded\nnew-tab file://DIR/b.html?{long}\nwait-loaded\nwait 900\ncrash b.html\nwait 20000"),
            "wait 300\ntabs DIR/out\ntab 1\nwait-loaded\ntabs DIR/out",
            false,
        );
        let b = if back { format!("b.html?{long}") } else { String::new() };
        assert_eq!(dir.read("out"), format!("discarded a.html, *guilty {b}\n*active a.html, guilty {b}\n"));
    }
}

/// A tab that a sandbox confines ends the browser: it is named, though it cannot
/// come back.
#[test]
fn a_confined_tab_takes_the_blame_with_it() {
    let origin = serve(vec![
        ("/a", "a".into()),
        ("/confined", "<iframe src=/link sandbox=allow-popups style='border:0;width:300px;height:200px'></iframe>".into()),
        ("/link", "<a href=/two target=_blank style='display:block;height:100px'>open</a>".into()),
        ("/two", "two".into()),
    ]);
    let dir = Dir::new("confined");
    dir.twice(
        &format!("open {origin}/a\nwait-loaded\nnew-tab {origin}/confined\nwait-loaded\nwait 300\nclick 20 {}\nwait 900\nexpect-tabs 3\ntab 3\nwait 500\ncrash /two\nwait 20000", HEIGHT + 20.0),
        "wait 300\ntabs DIR/out",
        false,
    );
    assert_eq!(dir.read("out").trim(), format!("discarded {origin}/a, discarded {origin}/confined, *guilty"));
}

/// More tabs than there was room for once. The last one is in front and ends
/// the browser.
#[test]
fn the_last_of_many_tabs_is_the_one_that_did_it() {
    let origin = serve(vec![("/a", "a".into()), ("/b", "b".into())]);
    let mut t = Bench::with(Options::default());
    t.open(&format!("{origin}/a"));
    let mut saved = t.b.saved();
    let one = saved.tabs[0].clone();
    saved.tabs.resize(250, one);
    saved.active = 249;
    // Those that nobody has looked at yet are saved again as they are.
    let mut t = Bench::with(Options { saved, ..Options::default() });
    t.settle();
    t.b.open_tab(&format!("{origin}/b"), false, Instant::now());
    t.settle();
    let saved = t.b.saved();
    let back = Saved::receive(&saved.to_bytes()[..]);
    assert_eq!(back, saved);
    assert_eq!((back.tabs.len(), back.active), (251, 250));
    assert_eq!(back.tabs[250].url, format!("{origin}/b"));
    assert_ne!(back.tabs[250].pages[0], 0, "a crash can be told of it");
}

/// The lock of the profile is free by the time the next window asks for it, or
/// that one would keep nothing.
#[test]
fn the_next_window_owns_the_profile() {
    let dir = Dir::new("profile");
    dir.page("a", "a");
    let script = dir.write("script", "open DIR/a.html\nwait-loaded\nwait 700\ncrash a.html\nwait 20000");
    let profile = dir.0.join("profile");
    for round in 0..4 {
        let mut owners = Vec::new();
        // Without a program of the shell in between, which would take time.
        let mut w = dir.start(
            Command::new(WINDOW)
                .args(["--offscreen", "--local-only", "--profile", profile.to_str().unwrap(), "--recover", WINDOW, "--script", &script])
                .stdin(Stdio::null())
                .stderr(Stdio::null()),
        );
        let start = Instant::now();
        let mut seen = Vec::new();
        // Between two programs `ps` may show neither.
        let mut quiet = 0;
        while quiet < 30 {
            quiet = if w.try_wait().unwrap().is_none() || !dir.left().is_empty() { 0 } else { quiet + 1 };
            for (pid, command) in dir.left() {
                if command.starts_with(WINDOW) && !seen.contains(&pid) {
                    seen.push(pid);
                }
            }
            if let Ok(pid) = std::fs::read_to_string(profile.join("lock")).unwrap_or_default().trim().parse::<u32>() {
                if seen.contains(&pid) && !owners.contains(&pid) {
                    owners.push(pid);
                }
            }
            assert!(start.elapsed() < Duration::from_secs(60));
            std::thread::sleep(Duration::from_millis(5));
        }
        assert_eq!((seen.len(), owners.len()), (3, 3), "round {round}: windows {seen:?}, owners {owners:?}");
    }
}

fn idle_window(dir: &Dir) -> Child {
    dir.page("a", "a");
    let script = dir.write("script", "open DIR/a.html\nwait-loaded\nwait 1500\nnew-tab DIR/a.html?2\nwait-loaded\nwait 500\nexpect-tabs 2\nwait 1500");
    dir.start(
        Command::new(WINDOW)
            .args(["--offscreen", "--local-only", "--recover", "/nowhere", "--script", &script])
            .stdin(Stdio::null()),
    )
}

fn watcher_of(dir: &Dir) -> u32 {
    let find = || dir.left().into_iter().find(|(_, c)| c.starts_with(WATCHER)).map(|w| w.0);
    until("the watcher", || find().is_some());
    find().unwrap()
}

/// The browser goes on without its watcher, which does not stay as a zombie.
#[test]
fn the_window_goes_on_when_the_watcher_is_killed() {
    let dir = Dir::new("killed");
    let mut w = idle_window(&dir);
    let watcher = watcher_of(&dir).to_string();
    assert!(Command::new("kill").args(["-9", &watcher]).status().unwrap().success());
    until("its end", || Command::new("ps").args(["-p", &watcher]).stdout(Stdio::null()).status().is_ok_and(|s| !s.success()));
    assert!(w.try_wait().unwrap().is_none(), "the window still runs");
    assert!(w.wait().unwrap().success());
}

/// No address is in the arguments of the watcher, and a window that is asked to
/// end takes it along.
#[test]
fn the_watcher_says_nothing_and_goes_with_the_window() {
    let dir = Dir::new("quiet");
    let mut w = idle_window(&dir);
    let watcher = watcher_of(&dir);
    std::thread::sleep(Duration::from_millis(500));
    let all = Command::new("ps").args(["-Eww", "-o", "command=", "-p", &watcher.to_string()]).output().unwrap().stdout;
    assert!(!String::from_utf8_lossy(&all).contains("a.html"));
    assert!(Command::new("kill").args(["-TERM", &w.id().to_string()]).status().unwrap().success());
    assert!(!w.wait().unwrap().success());
    dir.until_nobody_is_left();
}

// ----- the browser itself -----

const SIZE: (u32, u32) = (600, 400);

struct Bench {
    b: Browser,
    pixels: Vec<u32>,
    wake: Receiver<()>,
}

impl Bench {
    fn with(options: Options) -> Bench {
        let (tx, wake) = channel();
        let waker = Arc::new(move || {
            let _ = tx.send(());
        });
        Bench { b: Browser::new(options, SIZE, 1.0, waker), pixels: vec![0; (SIZE.0 * SIZE.1) as usize], wake }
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
            assert!(start.elapsed() < Duration::from_secs(20), "waiting for: {what}");
            let _ = self.wake.recv_timeout(Duration::from_millis(5));
            self.frame();
        }
    }

    fn settle(&mut self) {
        self.frame();
        self.until("settled", Browser::settled);
    }

    fn run(&mut self, ms: u64) {
        let end = Instant::now() + Duration::from_millis(ms);
        while Instant::now() < end {
            let _ = self.wake.recv_timeout(Duration::from_millis(5));
            self.frame();
        }
    }

    fn open(&mut self, url: &str) {
        self.b.navigate(url, Instant::now());
        self.settle();
    }

    fn click(&mut self, x: f32, y: f32) {
        self.b.pointer_moved(x, y);
        self.b.pointer_pressed(Mods::default(), Instant::now());
        self.b.pointer_released(false, Instant::now());
    }

    fn color(&self, x: f32, y: f32) -> u32 {
        self.pixels[(y + HEIGHT) as usize * SIZE.0 as usize + x as usize] & 0xff_ffff
    }
}

fn serve(pages: Vec<(&'static str, String)>) -> String {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let origin = format!("http://{}", listener.local_addr().unwrap());
    std::thread::spawn(move || {
        for mut s in listener.incoming().flatten() {
            let pages = pages.clone();
            std::thread::spawn(move || {
            let mut buf = vec![0; 65536];
            let n = s.read(&mut buf).unwrap_or(0);
            let text = String::from_utf8_lossy(&buf[..n]).into_owned();
            let path = text.split_whitespace().nth(1).unwrap_or("/");
            let Some((_, body)) = pages.iter().find(|p| p.0 == path) else { return };
            if path == "/slow" {
                std::thread::sleep(Duration::from_millis(1500));
            }
            let body = format!("<!doctype html><title>{path}</title><body style='margin:0'>{body}");
            let _ = write!(s, "HTTP/1.1 200 OK\r\nContent-Type: text/html\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len());
            });
        }
    });
    origin
}

/// What a page on the web may not open does not become an address of the user
/// by a crash.
#[test]
fn no_local_files_by_way_of_a_crash() {
    let origin = serve(vec![
        ("/link", "<a href='file:///etc/hosts' target=_blank style='display:block;height:50px'>x</a>".into()),
        ("/open", "<body onclick=\"open('file:///etc/hosts')\" style='height:100px'>x".into()),
        ("/go", "<body onclick=\"location='file:///etc/hosts'\" style='height:100px'>x".into()),
        ("/data", "<body onclick=\"open('data:text/html,<title>got</title>')\" style='height:100px'>x".into()),
        ("/js", "<body onclick=\"open('javascript:document.title=1')\" style='height:100px'>x".into()),
    ]);
    for page in ["/link", "/open", "/go", "/data", "/js"] {
        let mut t = Bench::with(Options::default());
        t.open(&format!("{origin}{page}"));
        t.click(20.0, HEIGHT + 20.0);
        t.run(700);
        let urls: Vec<String> = t.b.saved().tabs.into_iter().map(|t| t.url).collect();
        println!("{page}: {urls:?}");
        assert!(urls.iter().all(|u| u.starts_with("http") || u.starts_with("about:")), "{page}: {urls:?}");
    }
}

/// Only the user wakes a page that has ended the browser: no script of another
/// tab, no key that scrolls, no tab that is shown.
#[test]
fn a_guilty_tab_sleeps_until_the_user_says_so() {
    let origin = serve(vec![("/a", "a".into()), ("/b", "b".into())]);
    let mut t = Bench::with(Options::default());
    t.open(&format!("{origin}/a"));
    t.b.open_tab(&format!("{origin}/b"), true, Instant::now());
    t.settle();
    t.run(300);
    let mut saved: Saved = t.b.saved();
    assert_eq!(saved.tabs.len(), 2);
    saved.tabs[1].wake = Wake::Guilty;
    let mut t = Bench::with(Options { saved, ..Options::default() });
    t.settle();
    for _ in 0..3 {
        t.b.select_tab(1, Instant::now());
        t.run(100);
        t.b.pointer_moved(200.0, HEIGHT + 100.0);
        t.b.resize((SIZE.0, SIZE.1), 1.0, Instant::now());
        t.run(100);
        assert!(!t.b.loading() && t.b.tabs_line().contains("*guilty"), "{}", t.b.tabs_line());
        t.b.select_tab(0, Instant::now());
        t.run(100);
    }
    t.b.select_tab(1, Instant::now());
    t.click(200.0, HEIGHT + 100.0);
    t.settle();
    assert_eq!(t.b.title(), "/b");
}

/// A GIF of one pixel that is red and blue in turn, 30 ms each.
fn gif() -> String {
    let mut gif = b"GIF89a\x01\x00\x01\x00\x80\x00\x00\xff\x00\x00\x00\x00\xff!\xff\x0bNETSCAPE2.0\x03\x01\x00\x00\x00".to_vec();
    for i in 0..2 {
        gif.extend([0x21, 0xf9, 4, 0, 5, 0, 0, 0]);
        gif.extend(b",\x00\x00\x00\x00\x01\x00\x01\x00\x00\x02\x02");
        gif.extend([[0x44, 0x4c][i % 2], 1, 0]);
    }
    gif.push(b';');
    gif.iter().map(|b| format!("%{b:02x}")).collect()
}

/// Pictures that can be seen move in the window, wherever the page is scrolled.
#[test]
fn pictures_in_the_window_move() {
    let img = |style: &str| format!("<img src='data:image/gif,{}' style='width:60px;height:60px;{style}'>", gif());
    let long = "<div style='height:3000px'></div>";
    let origin = serve(vec![
        ("/plain", img("display:block")),
        ("/fixed", format!("{}{long}", img("position:fixed;left:0;top:0"))),
        ("/sticky", format!("{}{long}", img("position:sticky;top:0;display:block"))),
        ("/below", format!("{long}{}{long}", img("display:block"))),
        ("/frame", format!("<iframe style='border:0;display:block' srcdoc=\"<body style='margin:0'>{}\"></iframe>", img("display:block").replace('\'', "&quot;"))),
    ]);
    for (page, scroll) in [("/plain", 0.0), ("/fixed", 2000.0), ("/sticky", 2000.0), ("/below", 3000.0), ("/frame", 0.0)] {
        let mut t = Bench::with(Options::default());
        t.b.navigate(&format!("{origin}{page}"), Instant::now());
        t.until(page, |b| b.title() == page && b.complete());
        t.run(300);
        t.b.scroll_to(scroll, Instant::now());
        t.run(600);
        let (mut changes, mut last) = (0, 0);
        let end = Instant::now() + Duration::from_millis(1500);
        while Instant::now() < end {
            t.run(5);
            let now = t.color(30.0, 30.0);
            changes += usize::from(now != last);
            last = now;
        }
        println!("{page}: {changes} changes, {last:06x}");
        assert!(changes > 5, "{page}: {changes}");
    }
}

/// Whatever a page does with its scrolling and its address, the list can be read.
#[test]
fn no_page_makes_the_list_unreadable() {
    let wide = "<div style='width:3000px;height:3000px'>x</div>";
    let origin = serve(vec![
        ("/plain", "x".into()),
        ("/rtl", format!("<script>document.documentElement.dir='rtl'</script>{wide}")),
        ("/vertical", format!("<style>html{{writing-mode:vertical-rl}}</style>{wide}")),
        ("/early", format!("<script>for (const n of [-500, NaN, -Infinity, 3e38, Infinity]) scrollTo(n, n)</script>{wide}<script>scrollTo(-700, -5); onload = () => scrollTo(-800, 100)</script>")),
        ("/title", format!("<script>document.title = '\\ud800' + '\\u{{1f600}}'.repeat(5000)</script>{wide}")),
        ("/state", format!("{wide}<script>history.pushState(1, '', '?' + '%ff'.repeat(300))</script>")),
    ]);
    let mut bad = Vec::new();
    for page in ["/rtl", "/vertical", "/early", "/title", "/state"] {
        let mut t = Bench::with(Options::default());
        t.open(&format!("{origin}/plain"));
        t.b.open_tab(&format!("{origin}{page}"), false, Instant::now());
        for i in 0..150 {
            t.run(5);
            if i == 100 {
                t.b.scroll_pixels(-300.0, 40.0, Instant::now());
            }
            let saved = t.b.saved();
            let back = Saved::receive(&saved.to_bytes()[..]);
            if back.tabs.len() != 2 {
                bad.push((page, saved.tabs.get(1).map(|t| t.scroll)));
                break;
            }
        }
        println!("{page}: {:?}", t.b.saved().tabs.get(1).map(|t| (t.scroll, t.title.len())));
    }
    assert!(bad.is_empty(), "{bad:?}");
}

/// A signal from outside is told without a culprit.
#[test]
fn without_a_culprit_no_page_at_work_is_blamed() {
    let dir = Dir::new("blame");
    dir.page("a", "a");
    dir.page("b", "<script>setInterval(() => { const t = Date.now(); while (Date.now() - t < 3000); }, 1)</script>");
    dir.twice(
        "open DIR/a.html\nwait-loaded\nbackground-tab DIR/b.html\nwait 1500\nwait 20000",
        "wait 300\ntabs DIR/out",
        true,
    );
    let out = dir.read("out");
    println!("{out}");
    assert!(!out.contains("guilty"), "nobody knows that: {out}");
    assert_eq!(out.trim(), "*asks a.html, asks b.html", "nothing loads by itself");
}

/// Ends the process inside V8, which cannot make an array that long.
const ABORT: &str = "let b = new Array(3e7).fill(1), a = b.concat(b, b); a.splice(1, 0, 1)";

/// Script ends the process on a thread of the page, a frame or a worker, in a
/// tab in the background: that tab is blamed, and the one in front goes on.
#[test]
fn every_thread_of_a_page_has_its_name() {
    let later = format!("<script>setTimeout(() => {{ {ABORT} }}, 1000)</script>");
    let origin = serve(vec![
        ("/a", "a".into()),
        ("/page", later.clone()),
        ("/frame", format!("<iframe sandbox=allow-scripts srcdoc='{later}'></iframe>")),
        ("/inner", format!("<iframe sandbox=allow-scripts srcdoc=\"<iframe sandbox=allow-scripts srcdoc='{later}'></iframe>\"></iframe>")),
        ("/worker", format!("<script>const code = 'setTimeout(() => {{ {ABORT} }}, 1000)'; new Worker(URL.createObjectURL(new Blob([code])))</script>")),
    ]);
    for page in ["page", "frame", "inner", "worker"] {
        let dir = Dir::new(page);
        dir.twice(
            &format!("open {origin}/a\nwait-loaded\nwait 700\nbackground-tab {origin}/{page}\nwait 20000"),
            "wait 500\ntabs DIR/out",
            false,
        );
        assert_eq!(dir.read("out").trim(), format!("*active {origin}/a, guilty {origin}/{page}"));
    }
}

/// Not a test: two threads that crash at once. Standard error is the pipe.
#[test]
#[ignore = "run by the next one"]
fn child_with_two_crashes() {
    use std::os::fd::AsFd;
    if std::env::var("LEANIUM_REVIEW39").is_err() {
        return;
    }
    lean_sys::tell_crashes(std::io::stderr().as_fd().try_clone_to_owned().unwrap(), b"key of this test").unwrap();
    let gate = std::sync::Barrier::new(2);
    std::thread::scope(|s| {
        for _ in 0..2 {
            s.spawn(|| {
                gate.wait();
                std::process::abort();
            });
        }
    });
}

#[test]
fn two_crashes_at_once_are_told() {
    let mut lost = 0;
    let tries = 2000;
    for _ in 0..tries {
        let out = Command::new(std::env::current_exe().unwrap())
            .args(["--ignored", "--exact", "child_with_two_crashes", "--nocapture"])
            .env("LEANIUM_REVIEW39", "1")
            .stdin(Stdio::null())
            .output()
            .unwrap();
        assert!(!out.status.success());
        lost += usize::from(lean_sys::Crash::read(&out.stderr, b"key of this test").is_none());
    }
    assert_eq!(lost, 0, "of {tries}");
}

/// Who clicks in the page that is still there has changed his mind; who only had
/// clicked before has not.
#[test]
fn the_last_wish_of_the_user_counts() {
    let origin = serve(vec![
        ("/page", "<a href=/link style='display:block;height:50px'>x</a><p style='height:3000px' onclick='1'>y<script>setInterval(() => { if (window.go) location = '/stolen' }, 50); onclick = () => setTimeout(() => window.go = 1, 600)</script>".into()),
        ("/slow", "slow".into()),
        ("/link", "link".into()),
        ("/stolen", "stolen".into()),
    ]);
    for (then_link, end) in [(false, "/slow"), (true, "/link")] {
        let mut t = Bench::with(Options::default());
        t.b.navigate(&format!("{origin}/page"), Instant::now());
        t.until("the page", |b| b.title() == "/page" && b.complete());
        t.run(200);
        t.click(20.0, HEIGHT + 100.0);
        t.run(200);
        t.b.navigate(&format!("{origin}/slow"), Instant::now());
        t.run(100);
        if then_link {
            t.click(20.0, HEIGHT + 20.0);
        }
        t.run(3500);
        assert_eq!(t.b.title(), end);
        // Back is wanted as well.
        t.b.traverse(-1, Instant::now());
        t.until("back", |b| b.title() == "/page");
    }
}
