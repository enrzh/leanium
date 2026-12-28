//! A page in a fenced process of its own (`--page-processes`), from a server on
//! this machine. Needs `leanium-page` next to `leanium-window`, as cargo builds
//! them.
#![cfg(target_os = "macos")]

use std::io::{BufRead, BufReader, Write};
use std::net::TcpListener;
use std::process::Command;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;

/// The title says what the first script could do.
const PAGE: &str = "<title>no script</title><body style='margin:0;background:#123456'>\
                    <button style='width:200px;height:100px' onclick='document.title = `clicked`'>fenced</button>\
                    <a href='/next' style='display:block;height:100px'>next</a>\
                    <script>document.title = 'script ran'</script>\
                    <script src='/more.js'></script>";

fn serve() -> String {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}/", listener.local_addr().unwrap());
    std::thread::spawn(move || {
        for mut stream in listener.incoming().flatten() {
            let mut lines = BufReader::new(stream.try_clone().unwrap()).lines();
            let first = lines.next().and_then(Result::ok).unwrap_or_default();
            while lines.next().is_some_and(|l| l.is_ok_and(|l| !l.is_empty())) {}
            let (kind, body) = if first.contains("/more.js") {
                ("text/javascript", "document.title = 'loaded ' + document.title")
            } else {
                ("text/html", PAGE)
            };
            let head = "HTTP/1.1 200 OK\r\nconnection: close";
            let _ = write!(stream, "{head}\r\ncontent-type: {kind}\r\ncontent-length: {}\r\n\r\n{body}", body.len());
        }
    });
    url
}

#[test]
fn a_page_is_shown_from_its_own_process() {
    let url = serve();
    let file = std::env::temp_dir().join(format!("lean_window-page-{}.txt", std::process::id()));
    let shot = file.with_extension("png");
    // Points are those of the window: the page begins 74 px below its top.
    let script = format!("open {url}\nwait-loaded\nexpect-title loaded script ran\nclick 100 124\nwait-idle\nexpect-title clicked\nclick-link next\nwait-loaded\nwait-idle\nexpect-url {url}next\nback\nwait-loaded\nwait-idle\nexpect-title loaded script ran\nscreenshot {}\nquit\n", shot.display());
    std::fs::write(&file, script).unwrap();
    let shown = |mode: &str| {
        let out = Command::new(env!("CARGO_BIN_EXE_leanium-window"))
            .args(["--offscreen", mode, "--local-only", "--size", "640x480", "--script"])
            .arg(&file)
            .output()
            .unwrap();
        let errors = String::from_utf8_lossy(&out.stderr);
        assert!(out.status.success(), "{mode} {:?}: {errors}", out.status);
        assert!(!errors.contains("leanium-page:") && !errors.contains("is given up"), "{mode} {errors}");
        let pixels = std::fs::read(&shot).unwrap();
        std::fs::remove_file(&shot).unwrap();
        assert!(pixels.starts_with(b"\x89PNG"));
        pixels
    };
    assert!(shown("--one-process") == shown("--page-processes"), "the pictures after Back differ");
    let _ = std::fs::remove_file(&file);
}

/// One of more than 8 MB, all of which arrives.
#[test]
fn a_long_page_is_shown() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}/", listener.local_addr().unwrap());
    std::thread::spawn(move || {
        let filler = format!("<!--{}-->", "x".repeat(1 << 20)).repeat(12);
        let body = format!("<title>begin</title><p>text</p>{filler}<script>document.title = 'end'</script>");
        for mut stream in listener.incoming().flatten() {
            let mut lines = BufReader::new(stream.try_clone().unwrap()).lines();
            while lines.next().is_some_and(|l| l.is_ok_and(|l| !l.is_empty())) {}
            let head = "HTTP/1.1 200 OK\r\nconnection: close\r\ncontent-type: text/html";
            let _ = write!(stream, "{head}\r\ncontent-length: {}\r\n\r\n{body}", body.len());
        }
    });
    let file = std::env::temp_dir().join(format!("lean_window-long-{}.txt", std::process::id()));
    std::fs::write(&file, format!("open {url}\nwait-loaded\nwait-idle\nexpect-title end\nquit\n")).unwrap();
    let out = Command::new(env!("CARGO_BIN_EXE_leanium-window"))
        .args(["--offscreen", "--page-processes", "--local-only", "--size", "640x480", "--script"])
        .arg(&file)
        .output()
        .unwrap();
    let _ = std::fs::remove_file(&file);
    let errors = String::from_utf8_lossy(&out.stderr);
    assert!(out.status.success() && !errors.contains("is given up"), "{:?}: {errors}", out.status);
}

/// The page is loaded although a script waits for the user.
#[test]
fn an_early_dialog_does_not_hold_up_the_page() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}/", listener.local_addr().unwrap());
    std::thread::spawn(move || {
        for mut stream in listener.incoming().flatten() {
            let mut lines = BufReader::new(stream.try_clone().unwrap()).lines();
            while lines.next().is_some_and(|l| l.is_ok_and(|l| !l.is_empty())) {}
            let body = "<title>page</title><p>text</p><script>setTimeout(() => { alert('early'); document.body.append('answered') }, 200)</script>";
            let head = "HTTP/1.1 200 OK\r\nconnection: close\r\ncontent-type: text/html";
            let _ = write!(stream, "{head}\r\ncontent-length: {}\r\n\r\n{body}", body.len());
        }
    });
    let file = std::env::temp_dir().join(format!("lean_window-early-{}.txt", std::process::id()));
    std::fs::write(&file, format!("open {url}\nexpect-dialog early\nwait-loaded\nexpect-title page\ndialog accept\nwait-for answered\nquit\n")).unwrap();
    let out = Command::new(env!("CARGO_BIN_EXE_leanium-window"))
        .args(["--offscreen", "--page-processes", "--local-only", "--size", "640x480", "--script"])
        .arg(&file)
        .output()
        .unwrap();
    let _ = std::fs::remove_file(&file);
    let errors = String::from_utf8_lossy(&out.stderr);
    assert!(out.status.success() && !errors.contains("is given up"), "{:?}: {errors}", out.status);
}

/// The browser alone sees where a script is redirected to. It refuses a place that
/// only the `<meta>` of the page forbids.
#[test]
fn the_policy_of_a_meta_holds_for_redirects() {
    let other = TcpListener::bind("127.0.0.1:0").unwrap();
    let elsewhere = format!("http://{}/", other.local_addr().unwrap());
    let asked = Arc::new(AtomicUsize::new(0));
    let count = asked.clone();
    std::thread::spawn(move || {
        for mut stream in other.incoming().flatten() {
            let mut lines = BufReader::new(stream.try_clone().unwrap()).lines();
            while lines.next().is_some_and(|l| l.is_ok_and(|l| !l.is_empty())) {}
            count.fetch_add(1, Ordering::SeqCst);
            let body = "document.title += ' elsewhere'";
            let head = "HTTP/1.1 200 OK\r\nconnection: close\r\ncontent-type: text/javascript";
            let _ = write!(stream, "{head}\r\ncontent-length: {}\r\n\r\n{body}", body.len());
        }
    });
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}/", listener.local_addr().unwrap());
    std::thread::spawn(move || {
        for mut stream in listener.incoming().flatten() {
            let mut lines = BufReader::new(stream.try_clone().unwrap()).lines();
            let first = lines.next().and_then(Result::ok).unwrap_or_default();
            while lines.next().is_some_and(|l| l.is_ok_and(|l| !l.is_empty())) {}
            let policy = if first.contains("/strict") { "script-src 'self'" } else { "img-src 'self'" };
            let page = format!("<head><meta http-equiv=content-security-policy content=\"{policy}\"><title>page</title></head><body><script src=/away.js></script><script src=/own.js></script>");
            let (status, kind, body) = if first.contains("/away.js") {
                (format!("302 Found\r\nlocation: {elsewhere}"), "text/plain", String::new())
            } else if first.contains("/own.js") {
                ("200 OK".into(), "text/javascript", "document.title += ' own'".into())
            } else {
                ("200 OK".into(), "text/html", page)
            };
            let _ = write!(stream, "HTTP/1.1 {status}\r\nconnection: close\r\ncontent-type: {kind}\r\ncontent-length: {}\r\n\r\n{body}", body.len());
        }
    });
    let run = |name: &str, title: &str| {
        let file = std::env::temp_dir().join(format!("lean_window-meta-{name}-{}.txt", std::process::id()));
        std::fs::write(&file, format!("open {url}{name}\nwait-loaded\nwait-idle\nexpect-title {title}\nquit\n")).unwrap();
        let out = Command::new(env!("CARGO_BIN_EXE_leanium-window"))
            .args(["--offscreen", "--page-processes", "--local-only", "--size", "640x480", "--script"])
            .arg(&file)
            .output()
            .unwrap();
        let _ = std::fs::remove_file(&file);
        let errors = String::from_utf8_lossy(&out.stderr);
        assert!(out.status.success() && !errors.contains("is given up"), "{name}: {:?}: {errors}", out.status);
    };
    run("strict", "page own");
    assert_eq!(asked.load(Ordering::SeqCst), 0);
    // Without such a policy it goes there.
    run("free", "page elsewhere own");
    assert!(asked.load(Ordering::SeqCst) > 0);
}

/// The process of a page asks the browser which font the system has for a script, and shows
/// the text as the browser itself does.
#[test]
fn scripts_have_the_same_fonts() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}/", listener.local_addr().unwrap());
    std::thread::spawn(move || {
        for mut stream in listener.incoming().flatten() {
            let mut lines = BufReader::new(stream.try_clone().unwrap()).lines();
            while lines.next().is_some_and(|l| l.is_ok_and(|l| !l.is_empty())) {}
            let body = "<meta charset=utf-8><title>page</title><span>ภาษาไทย</span><br><span>हिन्दी भाषा</span><br><span lang=ja>直角日本</span><br><span lang=ur>اردو زبان</span><br><span>العربية</span><script>0</script>";
            let head = "HTTP/1.1 200 OK\r\nconnection: close\r\ncontent-type: text/html";
            let _ = write!(stream, "{head}\r\ncontent-length: {}\r\n\r\n{body}", body.len());
        }
    });
    let shown = |way: &str| {
        let file = std::env::temp_dir().join(format!("lean_window-fonts{way}-{}.txt", std::process::id()));
        let shot = file.with_extension("png");
        let sizes = "[...document.querySelectorAll('span')].map(s => [s.getBoundingClientRect().width, s.offsetHeight]).join()";
        std::fs::write(&file, format!("open {url}\nwait-loaded\neval {sizes}\nscreenshot {}\nquit\n", shot.display())).unwrap();
        let out = Command::new(env!("CARGO_BIN_EXE_leanium-window"))
            .args(["--offscreen", way, "--local-only", "--size", "640x480", "--script"])
            .arg(&file)
            .output()
            .unwrap();
        let picture = std::fs::read(&shot).unwrap();
        let _ = (std::fs::remove_file(&file), std::fs::remove_file(&shot));
        let errors = String::from_utf8_lossy(&out.stderr);
        assert!(out.status.success() && !errors.contains("is given up"), "{:?}: {errors}", out.status);
        (String::from_utf8_lossy(&out.stdout).into_owned(), picture)
    };
    let (own, others) = (shown("--one-process"), shown("--page-processes"));
    assert!(own.0.matches(',').count() >= 9, "{}", own.0);
    assert_eq!(own.0, others.0);
    assert!(own.1 == others.1, "the pictures differ");
}
