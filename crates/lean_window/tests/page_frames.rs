//! Frames of a page in a process of its own (`--page-processes`), with servers
//! on this machine. Two ports of one host are two origins of one site;
//! `localhost` and `127.0.0.1` are two sites.
#![cfg(target_os = "macos")]

use std::io::{BufRead, BufReader, Write};
use std::net::TcpListener;
use std::process::Command;
use std::sync::{Arc, Mutex};

/// Shows what its frames say, and a second after the last of them how many
/// have. `NEAR` and `FAR` are the other servers.
const PAGE: &str = "<title>waits</title><body><script>
    const heard = [];
    let timer = 0;
    onmessage = (e) => {
        const from = e.origin === location.origin ? 'own' : e.origin === 'null' ? 'nobody' : 'other';
        heard.push(`${from} ${e.data}`);
        clearTimeout(timer);
        if (heard.length >= 3) timer = setTimeout(() => document.body.append(`${heard.length}: ${heard.sort().join(', ')}`), 1000);
    };</script>
    <iframe src='/frame'></iframe><iframe src='NEAR/frame'></iframe>
    <iframe src='/frame' sandbox='allow-scripts'></iframe><iframe src='FAR/frame'></iframe>";

/// Asks its own server for something.
const FRAME: &str = "<body>frame<script>
    fetch('/word').then((r) => r.text()).catch(() => 'nothing').then((t) => parent.postMessage(t, '*'))</script>";

type Log = Arc<Mutex<Vec<String>>>;

/// A server with this page. Returns its port, and what it was asked for with
/// which origin.
fn serve(page: String, policy: &'static str) -> (u16, Log) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let log = Log::default();
    let seen = log.clone();
    std::thread::spawn(move || {
        for mut stream in listener.incoming().flatten() {
            let (seen, page) = (seen.clone(), page.clone());
            // A connection may be made ahead of time and say nothing.
            std::thread::spawn(move || {
                let mut lines = BufReader::new(stream.try_clone().unwrap()).lines().map_while(Result::ok);
                let first = lines.next().unwrap_or_default();
                let path = first.split(' ').nth(1).unwrap_or_default().to_owned();
                let head: Vec<String> = lines.take_while(|l| !l.is_empty()).collect();
                let origin = head.iter().filter_map(|l| l.split_once(':')).find(|(k, _)| k.eq_ignore_ascii_case("origin"));
                seen.lock().unwrap().push(format!("{path} {}", origin.map_or("", |(_, v)| v.trim())));
                let (status, body) = match path.as_str() {
                    "/" => ("200 OK", page.as_str()),
                    "/frame" => ("200 OK", FRAME),
                    "/word" => ("200 OK", "word"),
                    _ => ("404 X", ""),
                };
                let policy = if path == "/" { policy } else { "" };
                let head = format!("HTTP/1.1 {status}\r\nconnection: close\r\ncontent-type: text/html\r\n{policy}");
                let _ = write!(stream, "{head}content-length: {}\r\n\r\n{body}", body.len());
            });
        }
    });
    (port, log)
}

/// Opens the page and waits for this text. Returns what was said on the way.
fn shows(name: &str, port: u16, text: &str) -> String {
    let file = std::env::temp_dir().join(format!("lean_window-page-frames-{name}-{}.txt", std::process::id()));
    std::fs::write(&file, format!("open http://127.0.0.1:{port}/\nwait-loaded\nwait-for {text}\nquit\n")).unwrap();
    let out = Command::new(env!("CARGO_BIN_EXE_leanium-window"))
        .args(["--offscreen", "--page-processes", "--local-only", "--size", "900x700", "--script"])
        .arg(&file)
        .output()
        .unwrap();
    let errors = String::from_utf8_lossy(&out.stderr).into_owned();
    assert!(out.status.success(), "{:?}: {errors}", out.status);
    assert!(!errors.contains("leanium-page:") && !errors.contains("is given up"), "{errors}");
    let _ = std::fs::remove_file(&file);
    errors
}

#[test]
fn frames_of_the_site_load_and_those_of_others_stay_empty() {
    let ((near, asked_near), (far, asked_far)) = (serve(String::new(), ""), serve(String::new(), ""));
    let page = PAGE.replace("NEAR", &format!("http://127.0.0.1:{near}")).replace("FAR", &format!("http://localhost:{far}"));
    let (port, asked) = serve(page, "");
    let errors = shows("site", port, "3: nobody nothing, other word, own word");
    let had = |log: &Log, what: &str| log.lock().unwrap().iter().any(|l| l == what);
    // The one in the sandbox asks as nobody, and may not read the answer.
    assert!(had(&asked, "/word null"), "{:?}", asked.lock().unwrap());
    assert!(asked_near.lock().unwrap().iter().any(|l| l.starts_with("/word")));
    // The browser has seen where that one leads, but its script never ran.
    assert!(had(&asked_far, "/frame "), "{:?}", asked_far.lock().unwrap());
    assert!(!asked_far.lock().unwrap().iter().any(|l| l.starts_with("/word")));
    assert!(errors.contains("a process of its own"), "{errors}");
}

#[test]
fn the_policy_of_the_page_holds_for_frames() {
    let (near, asked_near) = serve(String::new(), "");
    let page = format!(
        "<body><iframe src='http://127.0.0.1:{near}/frame'></iframe><script>
        setTimeout(() => document.body.append('a second later'), 1000)</script>"
    );
    let (port, _) = serve(page, "content-security-policy: frame-src 'self'\r\n");
    shows("policy", port, "a second later");
    assert!(!asked_near.lock().unwrap().iter().any(|l| l.starts_with("/frame")));
}
