//! Shadow trees that are declared in the markup or made by script: what is
//! fetched for them and under which rules. Without the feature
//! `shadow-rendering` they are known to script, but not rendered.

use std::io::{Read, Write};
use std::net::TcpListener;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use lean_net::Client;
use lean_shell::session::{Arrived, Cancel, Navigation, PageSession, SessionOptions};
use lean_shell::{LoadOptions, PageLoader};

const RENDERED: bool = cfg!(feature = "shadow-rendering");

/// Serves `page` at `/`, and says which paths were asked for.
fn serve(page: &str) -> (String, Arc<Mutex<Vec<String>>>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://127.0.0.1:{}/", listener.local_addr().unwrap().port());
    let (asked, page) = (Arc::new(Mutex::new(Vec::new())), page.to_owned());
    let log = asked.clone();
    std::thread::spawn(move || {
        for mut stream in listener.incoming().flatten() {
            let (log, page) = (log.clone(), page.clone());
            std::thread::spawn(move || {
                let (mut head, mut byte) = (Vec::new(), [0]);
                while !head.ends_with(b"\r\n\r\n") {
                    match stream.read(&mut byte) {
                        Ok(1) => head.push(byte[0]),
                        _ => return,
                    }
                }
                let path = String::from_utf8_lossy(&head).split_whitespace().nth(1).unwrap_or("").to_owned();
                let (kind, body) = match &*path {
                    "/" => ("text/html", &*page),
                    _ => ("text/css", "p{color:red}"),
                };
                log.lock().unwrap().push(path.clone());
                let _ = write!(stream, "HTTP/1.1 200 OK\r\nContent-Type: {kind}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len());
            });
        }
    });
    (url, asked)
}

fn options() -> LoadOptions {
    let mut options = LoadOptions::default();
    options.scripts.enabled = true;
    options.scripts.budget = Duration::from_secs(20);
    options
}

/// Text of the title and the sheets that were asked for, once rendered and
/// once in a session.
fn both(page: &str) -> [(String, String); 2] {
    let sheets = |asked: Arc<Mutex<Vec<String>>>| {
        let mut all: Vec<_> = asked.lock().unwrap().iter().filter(|p| p.ends_with(".css")).cloned().collect();
        all.sort();
        all.join(" ")
    };
    let (url, asked) = serve(page);
    let title = PageLoader::new().load(&url, &options()).unwrap().title().unwrap_or_default();
    let still = (title, sheets(asked));
    let (url, asked) = serve(page);
    let how = SessionOptions { load: options(), ..SessionOptions::default() };
    let mut arrived = Arrived::fetch(&Arc::new(Client::new(Default::default())), &Navigation::to(&url), how).unwrap();
    let mut s = PageSession::open(&mut arrived, None, None, true, &Cancel::default()).unwrap();
    let end = Instant::now() + Duration::from_secs(2);
    let done = |s: &PageSession| s.title().ends_with("loaded") || s.title().ends_with("false");
    while !done(&s) && Instant::now() < end {
        s.run(Instant::now());
        s.refresh();
        std::thread::sleep(Duration::from_millis(2));
    }
    [still, (s.title().to_owned(), sheets(asked))]
}

#[test]
fn sheets_in_shadow_trees_are_fetched_if_they_are_rendered() {
    let page = "<!doctype html><title>-</title><x-a id=h><template shadowrootmode=open><link rel=stylesheet href=in.css>\
        <style>@import 'more.css';</style><slot></slot></template><b>light</b></x-a><link rel=stylesheet href=out.css>\
        <template><link rel=stylesheet href=never.css></template>\
        <script>const r = document.createElement('div').attachShadow({mode:'open'}); document.body.append(r.host);\
        r.innerHTML = '<link rel=stylesheet href=made.css>'; r.firstChild.onload = () => document.title += ' loaded';\
        document.title = h.shadowRoot.querySelectorAll('link').length + ' ' + h.querySelectorAll('template').length</script>";
    let want = if RENDERED { "/in.css /made.css /more.css /out.css" } else { "/out.css" };
    for (title, sheets) in both(page) {
        assert_eq!((&*title, &*sheets), ("1 0 loaded", want));
    }
}

#[test]
fn policies_hold_in_shadow_trees() {
    let page = "<!doctype html><title>-</title><meta http-equiv=content-security-policy content=\"style-src 'nonce-n'; script-src 'nonce-n'\">\
        <x-a id=h><template shadowrootmode=open><link rel=stylesheet href=in.css><style>p{}</style><p style=color:red onclick=x()>\
        <script>document.title = 'broken'</script><style nonce=n>@import 'more.css';</style></template></x-a>\
        <script nonce=n>const [r, p] = [h.shadowRoot, h.shadowRoot.querySelector('p')];\
        document.title = [r.querySelector('style').textContent, p.hasAttribute('style'), p.hasAttribute('onclick')].join()</script>";
    for (title, sheets) in both(page) {
        assert_eq!((&*title, &*sheets), (",false,false", ""));
    }
}
