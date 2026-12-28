//! Files that are saved instead of shown, and those that forms send. Every test has a folder of its own.

use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::PathBuf;
use std::sync::mpsc::{channel, Receiver};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use lean_net::{Profile, ProfileMode};
use lean_window::downloads::{Act, FileOpener, Row};
use lean_window::input::Mods;
use lean_window::ui::HEIGHT;
use lean_window::{Browser, Chooser, Options};

const SIZE: (u32, u32) = (600, 400);
const BIG: usize = 3_000_000;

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
    fn new(name: &str) -> Bench {
        Bench::with(name, None)
    }

    fn with(name: &str, chooser: Option<Chooser>) -> Bench {
        let dir = std::env::temp_dir().join(format!("lean_window-downloads-{name}-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let (tx, wake) = channel();
        let waker = Arc::new(move || {
            let _ = tx.send(());
        });
        let options = Options { downloads: Some(dir.clone()), chooser, ..Options::default() };
        Bench { b: Browser::new(options, SIZE, 1.0, waker), pixels: vec![0; (SIZE.0 * SIZE.1) as usize], wake, dir }
    }

    fn step(&mut self) {
        let _ = self.wake.recv_timeout(Duration::from_millis(5));
        self.b.update(Instant::now());
        if self.b.needs_frame() {
            self.b.draw(&mut self.pixels, Instant::now());
        }
    }

    fn until(&mut self, what: &str, done: impl Fn(&mut Browser) -> bool) {
        let start = Instant::now();
        while !done(&mut self.b) {
            assert!(start.elapsed() < Duration::from_secs(20), "waiting for: {what}; {:?} at {:?}, {:?}", self.b.downloads().rows(), self.b.address(), self.b.title());
            self.step();
        }
    }

    fn open(&mut self, url: &str) {
        self.b.navigate(url, Instant::now());
        self.step();
        self.until("settled", |b| b.settled());
    }

    /// Clicks at a point of the window.
    fn click(&mut self, x: f32, y: f32) {
        self.b.pointer_moved(x, y);
        self.b.pointer_pressed(Mods::default(), Instant::now());
        self.b.pointer_released(false, Instant::now());
    }

    fn rows(&mut self) -> Vec<Row> {
        self.b.downloads().rows()
    }

    fn saved(&mut self, count: usize) {
        self.until("saved files", move |b| {
            let rows = b.downloads().rows();
            rows.len() == count && rows.iter().all(|r| r.state == "Saved")
        });
    }

    /// The names in the folder.
    fn files(&self) -> Vec<String> {
        let mut all: Vec<String> =
            std::fs::read_dir(&self.dir).unwrap().map(|f| f.unwrap().file_name().into_string().unwrap()).collect();
        all.sort();
        all
    }

    fn read(&self, name: &str) -> Vec<u8> {
        std::fs::read(self.dir.join(name)).unwrap()
    }
}

fn big() -> Vec<u8> {
    (0..BIG).map(|i| (i / 7 % 251) as u8).collect()
}

const LINK: &str = "style='display:block;height:60px;background:#ff0000'";

/// Answers a request; the head has been read.
fn answer(s: &mut TcpStream, path: &str, head: &str, body: &[u8]) {
    let mut send = |status: &str, more: &str, body: &[u8]| {
        let _ = write!(s, "HTTP/1.1 {status}\r\nConnection: close\r\nContent-Length: {}\r\n{more}\r\n", body.len());
        let _ = s.write_all(body);
    };
    let html = |body: String| format!("<!doctype html><title>page</title><body style='margin:0'>{body}").into_bytes();
    let web = "Content-Type: text/html\r\n";
    let file = "Content-Type: application/octet-stream\r\nContent-Disposition: attachment; filename=\"a.bin\"\r\n";
    match path {
        "/a" => send("200 OK", file, b"content"),
        "/evil" => {
            let evil = "Content-Type: application/x-sh\r\nContent-Disposition: attachment; filename=\"../../.up.sh\"\r\n";
            send("200 OK", evil, b"#!/bin/sh\n");
        }
        "/none" => send("204 No Content", "", b""),
        "/failed" => send("404 Not Found", file, b"no"),
        "/text" => send("200 OK", "Content-Type: text/plain\r\n", b"<script>document.title='run'</script><b>x"),
        "/page.html" => send("200 OK", web, &html("saved page".into())),
        "/post" => send("200 OK", file, body),
        // Breaks off in the middle, but can go on from there.
        "/broken" => {
            let all = big();
            let from = head.lines().find_map(|l| l.to_ascii_lowercase().strip_prefix("range: bytes=")?.strip_suffix('-')?.parse::<usize>().ok());
            let more = format!("{file}ETag: \"v1\"\r\nAccept-Ranges: bytes\r\n");
            match from {
                Some(from) => {
                    let more = format!("{more}Content-Range: bytes {from}-{}/{BIG}\r\n", BIG - 1);
                    send("206 Partial Content", &more, &all[from..]);
                }
                None => {
                    let _ = write!(s, "HTTP/1.1 200 OK\r\nConnection: close\r\nContent-Length: {BIG}\r\n{more}\r\n");
                    let _ = s.write_all(&all[..BIG / 2]);
                }
            }
        }
        // Half of it comes, and then nothing for a long time.
        "/stuck" if !head.to_ascii_lowercase().contains("\nrange:") => {
            let _ = write!(s, "HTTP/1.1 200 OK\r\nConnection: close\r\nContent-Length: {BIG}\r\n{file}ETag: \"v1\"\r\nAccept-Ranges: bytes\r\n\r\n");
            let _ = s.write_all(&big()[..BIG / 2]);
            std::thread::sleep(Duration::from_secs(30));
        }
        "/stuck" => answer(s, "/broken", head, body),
        "/paced" => {
            let _ = write!(s, "HTTP/1.1 200 OK\r\nConnection: close\r\nContent-Length: {BIG}\r\n{file}\r\n");
            for chunk in big().chunks(16384) {
                if s.write_all(chunk).is_err() {break;}
                std::thread::sleep(Duration::from_millis(5));
            }
        }
        "/endless" => {
            let _ = write!(s, "HTTP/1.1 200 OK\r\nConnection: close\r\nContent-Length: 1000000000\r\n{file}\r\n");
            while s.write_all(&[7; 1000]).is_ok() {
                std::thread::sleep(Duration::from_millis(2));
            }
        }
        // Long enough for the page before to do something.
        "/late" => {
            std::thread::sleep(Duration::from_millis(1500));
            send("200 OK", web, b"<title>late</title>");
        }
        "/lively" => send("200 OK", web, &html(format!(
            "<div {LINK} onclick=\"location = '/late'; setTimeout(() => fetch('/alive').then(() => document.title = 'alive'), 300)\">go</div>
             <script>onpagehide = () => navigator.sendBeacon('/bye')</script>"
        ))),
        "/link" => send("200 OK", web, &html(format!("<a href=/a {LINK}>file</a>"))),
        "/named" => send("200 OK", web, &html(format!("<a href=/page.html download=mine.html {LINK}>file</a>"))),
        "/blob" => {
            let script = "<script>document.querySelector('a').href = URL.createObjectURL(new Blob(['from script'], {type: 'text/plain'}))</script>";
            send("200 OK", web, &html(format!("<a download='b.txt' {LINK}>file</a>{script}")));
        }
        "/form" => send("200 OK", web, &html("<form method=post action=/post><input type=hidden name=q value=1><button style='width:200px;height:60px'>go</button></form>".into())),
        "/upload" => send("200 OK", web, &html(format!(
            "<form method=post enctype=multipart/form-data action=/post><label {LINK}>choose<input type=file name='f' multiple style='display:none' \
             onchange=\"document.title = 'chosen'\"></label><input name=t value=x type=hidden><button style='width:200px;height:60px'>go</button></form>\
             <script>document.querySelector('input').click()</script>"
        ))),
        "/uploads" => send("200 OK", web, &html("<iframe src=/upload style='border:0;width:500px;height:300px;display:block'></iframe>".into())),
        "/alone" => send("200 OK", web, &html("<script>location = '/a'</script>".into())),
        "/two" => send("200 OK", web, &html(format!(
            "<div {LINK} onclick=\"document.querySelectorAll('a').forEach(a => a.click())\">two</div><a href=/page.html download=1.html></a><a href=/page.html download=2.html></a>"
        ))),
        // One link for both, as many scripts do it.
        "/again" => send("200 OK", web, &html(format!(
            "<div {LINK} id=go>again</div><a id=k></a><script>go.onclick = () => {{
                k.href = URL.createObjectURL(new Blob(['one'])); k.download = '1.txt'; k.click(); URL.revokeObjectURL(k.href);
                k.href = URL.createObjectURL(new Blob(['two'])); k.download = '2.txt'; k.click(); URL.revokeObjectURL(k.href);
                k.removeAttribute('href') }}</script>"
        ))),
        "/boxed" => send("200 OK", web, &html("<iframe sandbox='allow-scripts' src=/a></iframe>".into())),
        "/framed" => send("200 OK", web, &html("<iframe src=/a></iframe>".into())),
        _ => send("404 Not Found", web, b"?"),
    }
}

/// A server, and what it was asked for.
fn serve() -> (String, Arc<Mutex<Vec<String>>>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let asked = Arc::new(Mutex::new(Vec::new()));
    let log = asked.clone();
    std::thread::spawn(move || {
        for s in listener.incoming() {
            let (mut s, log) = (s.unwrap(), log.clone());
            std::thread::spawn(move || {
                let (mut got, mut buf) = (Vec::new(), [0; 4096]);
                let end = loop {
                    if let Some(i) = got.windows(4).position(|w| w == b"\r\n\r\n") {
                        break i + 4;
                    }
                    match s.read(&mut buf) {
                        Ok(n) if n > 0 => got.extend_from_slice(&buf[..n]),
                        _ => return,
                    }
                };
                let head = String::from_utf8_lossy(&got[..end]).into_owned();
                let length = head.lines().find_map(|l| l.to_ascii_lowercase().strip_prefix("content-length: ")?.parse().ok()).unwrap_or(0);
                while got.len() < end + length {
                    match s.read(&mut buf) {
                        Ok(n) if n > 0 => got.extend_from_slice(&buf[..n]),
                        _ => return,
                    }
                }
                let path = head.split(' ').nth(1).unwrap_or("").to_owned();
                log.lock().unwrap().push(path.clone());
                answer(&mut s, &path, &head, &got[end..]);
            });
        }
    });
    (base, asked)
}

#[test]
fn an_attachment_is_saved_and_the_page_stays() {
    let ((base, asked), mut t) = (serve(), Bench::new("attachment"));
    t.open(&format!("{base}/link"));
    std::fs::write(t.dir.join("a.bin"), "mine").unwrap();
    t.click(20.0, HEIGHT + 20.0);
    t.saved(1);
    assert_eq!(t.read("a.bin"), b"mine", "nothing is replaced");
    assert_eq!(t.read("a (1).bin"), b"content");
    assert_eq!(t.files(), ["a (1).bin", "a.bin"], "no unfinished file is left");
    assert_eq!(t.rows()[0].name, "a (1).bin");
    assert_eq!((t.b.title(), t.b.loading()), ("page", false));
    assert!(t.b.url().ends_with("/link"));
    assert_eq!(asked.lock().unwrap().iter().filter(|p| *p == "/a").count(), 1, "asked for once");
    if cfg!(target_os = "macos") {
        let out = std::process::Command::new("/usr/bin/xattr").args(["-p", "com.apple.quarantine"]).arg(t.dir.join("a (1).bin")).output().unwrap();
        assert!(String::from_utf8_lossy(&out.stdout).starts_with("0081;"), "{out:?}");
    }
}

#[test]
fn names_are_made_safe() {
    let ((base, _), mut t) = (serve(), Bench::new("names"));
    t.open(&format!("{base}/evil"));
    t.saved(1);
    let files = t.files();
    assert_eq!(files.len(), 1, "{files:?}");
    assert!(!files[0].starts_with('.') && !files[0].contains('/'), "{files:?}");
}

#[test]
fn links_with_download_save_pages_and_blobs() {
    let ((base, _), mut t) = (serve(), Bench::new("links"));
    t.open(&format!("{base}/named"));
    t.click(20.0, HEIGHT + 20.0);
    t.saved(1);
    assert!(String::from_utf8(t.read("mine.html")).unwrap().contains("saved page"));
    t.open(&format!("{base}/blob"));
    t.click(20.0, HEIGHT + 20.0);
    t.saved(2);
    assert_eq!(t.read("b.txt"), b"from script");
}

#[test]
fn the_answer_to_a_form_is_saved_without_asking_twice() {
    let ((base, asked), mut t) = (serve(), Bench::new("form"));
    t.open(&format!("{base}/form"));
    t.click(20.0, HEIGHT + 20.0);
    t.saved(1);
    assert_eq!(t.read("a.bin"), b"q=1");
    assert_eq!(asked.lock().unwrap().iter().filter(|p| *p == "/post").count(), 1);
}

#[test]
fn a_page_alone_saves_nothing() {
    let ((base, _), mut t) = (serve(), Bench::new("alone"));
    t.open(&format!("{base}/alone"));
    t.until("a question", |b| !b.downloads().is_empty());
    assert_eq!(t.rows()[0].acts, [Act::Save, Act::Remove]);
    assert!(t.files().is_empty());
    t.b.downloads().act(0, Act::Save);
    t.saved(1);
    assert_eq!(t.read("a.bin"), b"content");
}

#[test]
fn one_click_is_one_file() {
    let ((base, _), mut t) = (serve(), Bench::new("two"));
    t.open(&format!("{base}/two"));
    t.click(20.0, HEIGHT + 20.0);
    t.until("one saved, one waiting", |b| {
        let rows = b.downloads().rows();
        rows.len() == 2 && rows[1].state == "Saved" && rows[0].acts == [Act::Save, Act::Remove]
    });
    assert_eq!(t.files(), ["1.html"]);
}

#[test]
fn frames_ask_and_sandboxes_forbid() {
    let ((base, asked), mut t) = (serve(), Bench::new("frames"));
    t.open(&format!("{base}/boxed"));
    let a = asked.clone();
    t.until("the frame", move |_| a.lock().unwrap().iter().any(|p| p == "/a"));
    t.until("settled", |b| b.settled());
    assert!(t.rows().is_empty());
    t.open(&format!("{base}/framed"));
    t.until("a question", |b| !b.downloads().is_empty());
    assert_eq!(t.rows()[0].acts, [Act::Save, Act::Remove]);
    assert!(t.files().is_empty());
}

#[test]
fn what_breaks_off_goes_on() {
    let ((base, asked), mut t) = (serve(), Bench::new("resume"));
    t.open(&format!("{base}/broken"));
    t.until("the end", |b| b.downloads().rows().iter().any(|r| r.acts.contains(&Act::Resume)));
    let files = t.files();
    assert_eq!(files.len(), 1);
    assert!(files[0].starts_with(".leanium-"));
    assert!(t.dir.join(&files[0]).join("data.part").is_file());
    t.b.downloads().act(0, Act::Resume);
    t.saved(1);
    assert!(t.read("a.bin") == big());
    assert_eq!(t.files(), ["a.bin"]);
    assert_eq!(asked.lock().unwrap().iter().filter(|p| *p == "/broken").count(), 2);
}

#[test]
fn cancelled_files_go_away() {
    let ((base, _), mut t) = (serve(), Bench::new("cancel"));
    t.open(&format!("{base}/endless"));
    t.until("bytes", |b| b.downloads().rows().iter().any(|r| r.part.is_some_and(|p| p > 0.0)));
    t.b.downloads().act(0, Act::Pause);
    t.b.downloads().act(0, Act::Cancel);
    t.until("the end", |b| b.downloads().rows()[0].state == "Cancelled");
    t.b.downloads().act(0, Act::Remove);
    t.until("nothing", |b| b.downloads().is_empty());
    assert!(t.files().is_empty());
    // Neither does the end of the browser leave anything.
    t.open(&format!("{base}/endless"));
    t.until("a file", |b| b.downloads().running() == 1);
    let dir = t.dir.clone();
    let keep = std::mem::replace(&mut t.dir, dir.join("none"));
    drop(t);
    let left = std::fs::read_dir(&keep).unwrap().count();
    std::fs::remove_dir_all(&keep).unwrap();
    assert_eq!(left, 0);
}

/// Where a link leads is what it said when it was clicked, not after the script.
#[test]
fn one_link_saves_one_file_after_the_other() {
    let ((base, _), mut t) = (serve(), Bench::new("again"));
    t.open(&format!("{base}/again"));
    t.click(20.0, HEIGHT + 20.0);
    // The second one waits for the user, as there was one click.
    t.until("both", |b| b.downloads().rows().len() == 2 && b.downloads().running() == 0);
    assert_eq!(t.read("1.txt"), b"one");
    let names: Vec<String> = t.rows().into_iter().map(|r| r.name).collect();
    assert_eq!(names, ["2.txt", "1.txt"]);
    t.b.downloads().act(0, Act::Save);
    t.saved(2);
    assert_eq!(t.read("2.txt"), b"two");
}

#[test]
fn text_is_never_markup() {
    let ((base, _), mut t) = (serve(), Bench::new("text"));
    t.open(&format!("{base}/text"));
    assert!(t.b.url().ends_with("/text"));
    assert_ne!(t.b.title(), "run");
    assert!(t.rows().is_empty());
}

#[test]
fn no_content_changes_nothing() {
    let ((base, _), mut t) = (serve(), Bench::new("none"));
    t.open(&format!("{base}/link"));
    t.open(&format!("{base}/none"));
    assert_eq!(t.b.title(), "page");
    assert!(t.b.url().ends_with("/link") && t.b.address().ends_with("/link"));
    // The error page of a server is no file.
    t.open(&format!("{base}/failed"));
    assert!(t.rows().is_empty() && t.files().is_empty());
}

/// The page before goes on until the answer is there, with its requests.
#[test]
fn a_page_stays_until_the_answer() {
    let ((base, asked), mut t) = (serve(), Bench::new("late"));
    t.open(&format!("{base}/lively"));
    t.click(20.0, HEIGHT + 20.0);
    t.until("the old page", |b| b.title() == "alive");
    let so_far = asked.lock().unwrap().clone();
    assert_eq!(so_far.iter().filter(|p| *p != "/favicon.ico").collect::<Vec<_>>(), ["/lively", "/late", "/alive"]);
    t.until("the new page", |b| b.title() == "late");
    let log = asked.clone();
    t.until("the last word of the old one", move |_| log.lock().unwrap().iter().any(|p| p == "/bye"));
    // Given up, the old one is there as before.
    t.open(&format!("{base}/lively"));
    t.b.navigate(&format!("{base}/late"), Instant::now());
    t.step();
    t.b.stop();
    t.click(20.0, HEIGHT + 20.0);
    t.until("the old page again", |b| b.title() == "alive");
}

#[test]
fn the_page_and_the_list() {
    let ((base, _), mut t) = (serve(), Bench::new("list"));
    t.open(&format!("{base}/page.html"));
    t.b.save_page(Instant::now());
    t.saved(1);
    assert!(String::from_utf8(t.read("page.html")).unwrap().contains("saved page"));
    t.step();
    let at = (HEIGHT as u32 as usize + 12) * SIZE.0 as usize + SIZE.0 as usize - 30;
    assert_ne!(t.pixels[at] & 0xff_ffff, 0, "the list is drawn");
    // "Remove" of the only entry: at the right of the list.
    t.click(SIZE.0 as f32 - 8.0 - 40.0, HEIGHT + 4.0 + 20.0);
    assert!(t.rows().is_empty());
    assert_eq!(t.files(), ["page.html"], "the file stays");
}

/// Two files that somebody chooses, and how often that was asked for.
fn chooser(name: &str) -> (Chooser, PathBuf, Arc<Mutex<Vec<bool>>>) {
    let dir = std::env::temp_dir().join(format!("lean_window-uploads-{name}-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let paths = vec![dir.join("a \"1\".txt"), dir.join("big.bin")];
    std::fs::write(&paths[0], "first").unwrap();
    std::fs::write(&paths[1], big()).unwrap();
    let asked = Arc::new(Mutex::new(Vec::new()));
    let log = asked.clone();
    let choose = move |multiple| {
        log.lock().unwrap().push(multiple);
        paths.clone()
    };
    (Chooser(Arc::new(choose)), dir, asked)
}

/// Whether `body` holds both files.
fn holds_both(body: &[u8]) {
    let head = String::from_utf8_lossy(&body[..400]).into_owned();
    assert!(head.contains("name=\"f\"; filename=\"a %221%22.txt\"\r\nContent-Type: text/plain\r\n\r\nfirst\r\n--"), "{head}");
    assert!(head.contains("filename=\"big.bin\"\r\nContent-Type: application/octet-stream\r\n\r\n"), "{head}");
    let start = body.windows(4).enumerate().filter(|w| w.1 == b"\r\n\r\n").nth(1).unwrap().0 + 4;
    assert!(body[start..start + BIG] == big()[..]);
    let end = String::from_utf8_lossy(&body[start + BIG..]).into_owned();
    assert!(end.contains("name=\"t\"\r\n\r\nx\r\n") && end.ends_with("--\r\n"), "{end}");
}

#[test]
fn forms_send_the_files_that_the_user_chooses() {
    let (base, _) = serve();
    let (chooser, files, asked) = chooser("form");
    let mut t = Bench::with("upload", Some(chooser));
    t.open(&format!("{base}/upload"));
    assert!(asked.lock().unwrap().is_empty(), "a script alone asks for nothing");
    t.click(20.0, HEIGHT + 20.0);
    t.until("files", |b| b.title() == "chosen");
    assert_eq!(*asked.lock().unwrap(), [true]);
    t.click(20.0, HEIGHT + 80.0);
    t.saved(1);
    holds_both(&t.read("a.bin"));
    std::fs::remove_dir_all(files).unwrap();
}

#[test]
fn forms_in_frames_send_files_too() {
    let (base, asked_for) = serve();
    let (chooser, files, asked) = chooser("frame");
    let mut t = Bench::with("upload-frame", Some(chooser));
    t.open(&format!("{base}/uploads"));
    t.until("the frame", move |_| asked_for.lock().unwrap().iter().any(|p| p == "/upload"));
    t.until("settled", |b| b.settled());
    t.click(20.0, HEIGHT + 20.0);
    let log = asked.clone();
    t.until("a question", move |_| log.lock().unwrap().len() == 1);
    // The answer is there before the next click, in the same mailbox.
    for _ in 0..20 {
        t.step();
    }
    t.click(20.0, HEIGHT + 80.0);
    t.until("the file", |b| !b.downloads().is_empty() && b.downloads().running() == 0);
    t.saved(1);
    holds_both(&t.read("a.bin"));
    std::fs::remove_dir_all(files).unwrap();
}

/// What the profile of a window has kept is there in the next one, and goes on there.
#[test]
fn the_list_and_what_is_not_whole_survive_a_restart() {
    let (base, asked) = serve();
    let mut t = Bench::new("restart");
    let place = std::env::temp_dir().join(format!("lean_window-downloads-profile-{}", std::process::id()));
    let start = |t: &mut Bench, private: bool| {
        let (tx, wake) = channel();
        let opened = Arc::new(Mutex::new(Vec::new()));
        let log = opened.clone();
        // The one before ends first, and gives the profile back.
        t.b.close();
        t.b = Browser::new(Options::default(), SIZE, 1.0, Arc::new(|| {}));
        let until = Instant::now() + Duration::from_secs(10);
        let mine = || loop {
            let profile = Profile::open(&place).unwrap();
            if profile.mode() == ProfileMode::ReadWrite {
                return profile;
            }
            assert!(Instant::now() < until, "somebody still has the profile");
            drop(profile);
            std::thread::sleep(Duration::from_millis(10));
        };
        let options = Options {
            downloads: Some(t.dir.clone()),
            file_opener: Some(FileOpener(Arc::new(move |path| log.lock().unwrap().push(path.to_owned())))),
            profile: (!private).then(mine),
            private,
            ..Options::default()
        };
        t.b = Browser::new(options, SIZE, 1.0, Arc::new(move || drop(tx.send(()))));
        t.wake = wake;
        opened
    };
    let first = start(&mut t, false);
    t.open(&format!("{base}/a"));
    t.until("the file", |b| b.downloads().rows().iter().any(|r| r.state == "Saved"));
    t.open(&format!("{base}/broken"));
    t.until("the break", |b| b.downloads().rows()[0].acts.contains(&Act::Resume));
    t.b.downloads().act(1, Act::Open);
    assert!(first.lock().unwrap().is_empty(), "a click right after a change is for something else");

    let second = start(&mut t, false);
    let rows = t.rows();
    let saved = if cfg!(target_os = "macos") {
        vec![Act::Open, Act::Reveal, Act::Remove]
    } else {
        vec![Act::Open, Act::Remove]
    };
    assert_eq!(
        rows.iter()
            .map(|r| (r.name.as_str(), r.acts.as_slice()))
            .collect::<Vec<_>>(),
        [
            ("a.bin", &[Act::Resume, Act::Remove][..]),
            ("a.bin", saved.as_slice())
        ]
    );
    std::thread::sleep(Duration::from_millis(600));
    t.b.downloads().act(1, Act::Open);
    assert_eq!(*second.lock().unwrap(), [t.dir.canonicalize().unwrap().join("a.bin")]);
    t.b.downloads().act(0, Act::Resume);
    t.saved(2);
    assert!(t.read("a (1).bin") == big());
    assert_eq!(t.files(), ["a (1).bin", "a.bin"]);
    assert_eq!(asked.lock().unwrap().iter().filter(|p| *p == "/broken").count(), 2);

    // One that is gone is not opened.
    std::fs::remove_file(t.dir.join("a.bin")).unwrap();
    std::thread::sleep(Duration::from_millis(600));
    t.b.downloads().act(1, Act::Open);
    assert_eq!((second.lock().unwrap().len(), t.rows()[1].acts.clone()), (1, vec![Act::Remove]));

    start(&mut t, true);
    assert!(t.rows().is_empty(), "a private window knows nothing of it");
    t.open(&format!("{base}/broken"));
    t.until("the break", |b| b.downloads().rows().iter().any(|r| r.acts.contains(&Act::Resume)));
    start(&mut t, false);
    assert_eq!((t.rows().len(), t.files()), (2, vec!["a (1).bin".to_owned()]), "nothing of the private one is left");
    t.b.downloads().forget();
    start(&mut t, false);
    assert!(t.rows().is_empty());
    start(&mut t, true);
    std::fs::remove_dir_all(place).unwrap();
}

/// What a program leaves behind that dies in the middle of a file: its profile and the file as
/// they are at that moment. The next one lists it, and goes on.
#[test]
fn a_running_file_is_listed_after_a_crash() {
    let ((base, asked), mut t) = (serve(), Bench::new("crash"));
    let place = |name: &str| std::env::temp_dir().join(format!("lean_window-downloads-crash-{name}-{}", std::process::id()));
    let (alive, dead) = (place("alive"), place("dead"));
    let start = |t: &mut Bench, place: &PathBuf| {
        let (tx, wake) = channel();
        let options = Options { downloads: Some(t.dir.clone()), profile: Some(Profile::open(place).unwrap()), ..Options::default() };
        t.b = Browser::new(options, SIZE, 1.0, Arc::new(move || drop(tx.send(()))));
        t.wake = wake;
    };
    start(&mut t, &alive);
    t.b.navigate(&format!("{base}/stuck"), Instant::now());
    t.until("half of it", |b| b.downloads().rows().first().is_some_and(|r| r.part.is_some_and(|p| p > 0.49)));
    t.step();
    std::fs::create_dir_all(&dead).unwrap();
    std::fs::copy(alive.join("own-downloads"), dead.join("own-downloads")).unwrap();
    t.b.close();
    t.b = Browser::new(Options::default(), SIZE, 1.0, Arc::new(|| {}));
    start(&mut t, &dead);
    let rows = t.rows();
    assert_eq!((rows.len(), rows[0].name.as_str(), rows[0].state.as_str()), (1, "a.bin", "Interrupted"));
    assert_eq!(rows[0].acts, [Act::Resume, Act::Remove]);
    t.b.downloads().act(0, Act::Resume);
    t.saved(1);
    assert!(t.read("a.bin") == big());
    assert_eq!(t.files(), ["a.bin"]);
    assert_eq!(asked.lock().unwrap().iter().filter(|p| *p == "/stuck").count(), 2, "what was there is not fetched again");
    t.b.close();
    t.b = Browser::new(Options::default(), SIZE, 1.0, Arc::new(|| {}));
    for place in [alive, dead] {
        std::fs::remove_dir_all(place).unwrap();
    }
}

#[test]
fn the_keyboard_has_a_menu_for_files() {
    let ((base, _), mut t) = (serve(), Bench::new("menu"));
    t.open(&format!("{base}/a"));
    t.saved(1);
    let (key, mods) = lean_window::input::parse_key(if cfg!(target_os = "macos") { "cmd+alt+l" } else { "ctrl+alt+l" }).unwrap();
    t.b.key(&key, mods, Instant::now());
    assert!(t.b.choose_menu("Remove a.bin", Instant::now()), "{:?}", t.b.menu());
    assert!(t.rows().is_empty());
    assert_eq!(t.files(), ["a.bin"]);
}

#[test]
fn pause_and_resume_without_ranges() {
    let ((base, _), mut t) = (serve(), Bench::new("pause"));
    t.open(&format!("{base}/paced"));
    t.until("bytes", |b| {
        b.downloads()
            .rows()
            .iter()
            .any(|r| r.part.is_some_and(|p| p > 0.0))
    });
    t.b.downloads().act(0, Act::Pause);
    std::thread::sleep(Duration::from_millis(100));
    let paused = t.rows();
    assert_eq!(paused[0].acts, [Act::Resume, Act::Cancel]);
    std::thread::sleep(Duration::from_millis(100));
    assert_eq!(paused, t.rows());
    t.b.downloads().act(0, Act::Resume);
    t.saved(1);
    assert!(t.read("a.bin") == big());
}
