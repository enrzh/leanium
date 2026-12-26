//! `<link rel=preload>` and `modulepreload` in a page with a process of its own
//! (`--page-processes`): the browser makes the requests, and judges them.
#![cfg(target_os = "macos")]

use std::io::{BufRead, BufReader, Write};
use std::net::TcpListener;
use std::sync::mpsc::channel;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use lean_window::{Browser, Options};

const SIZE: (u32, u32) = (600, 400);

const PAGE: &str = "<!doctype html><title>-</title><script nonce=n>
    const link = (attributes) => new Promise(done => { const l = document.createElement('link');
      for (const [k, v] of Object.entries(attributes)) l.setAttribute(k, v);
      l.onload = () => done('load'); l.onerror = () => done('error'); document.head.append(l) });
    (async () => {
      const said = [];
      said.push(await link({ rel: 'preload', as: 'script', href: '/a.js' }));
      said.push(await link({ rel: 'modulepreload', href: '/m.js' }));
      said.push(await link({ rel: 'preload', as: 'image', href: '/no.png' }));
      said.push(await new Promise(done => { const s = document.createElement('script'); s.src = '/a.js'; s.onload = () => done(window.ran); document.head.append(s) }));
      said.push((await import('/m.js')).default);
      document.title = said.join(' ');
    })()</script>";

#[test]
fn preloads_have_events_and_are_used_once() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let at = format!("http://127.0.0.1:{}/", listener.local_addr().unwrap().port());
    let asked = Arc::new(Mutex::new(Vec::new()));
    let log = asked.clone();
    std::thread::spawn(move || {
        for mut stream in listener.incoming().flatten() {
            let mut lines = BufReader::new(stream.try_clone().unwrap()).lines().map_while(Result::ok);
            let path = lines.next().unwrap_or_default().split(' ').nth(1).unwrap_or_default().to_owned();
            lines.take_while(|l| !l.is_empty()).for_each(drop);
            let (kind, body) = match &*path {
                "/" => ("text/html", PAGE),
                "/a.js" => ("text/javascript", "window.ran = 'ran'"),
                "/m.js" => ("text/javascript", "export default 'module'"),
                _ => ("text/plain", ""),
            };
            log.lock().unwrap().push(path);
            let _ = write!(
                stream,
                "HTTP/1.1 200 OK\r\nconnection: close\r\ncache-control: no-store\r\ncontent-security-policy: script-src 'self' 'nonce-n'; img-src 'none'\r\ncontent-type: {kind}\r\ncontent-length: {}\r\n\r\n{body}",
                body.len()
            );
        }
    });
    let (tx, wake) = channel();
    let waker = Arc::new(move || {
        let _ = tx.send(());
    });
    let program = env!("CARGO_BIN_EXE_leanium-page").into();
    let options = Options { page_processes: true, page_program: Some(program), system_pressure: false, ..Options::default() };
    let mut b = Browser::new(options, SIZE, 1.0, waker);
    let mut pixels = vec![0; (SIZE.0 * SIZE.1) as usize];
    b.navigate(&at, Instant::now());
    let start = Instant::now();
    while !b.title().contains("load error ran module") {
        let asked = asked.lock().unwrap();
        assert!(start.elapsed() < Duration::from_secs(20), "{:?} {asked:?}", b.title());
        drop(asked);
        let _ = wake.recv_timeout(Duration::from_millis(5));
        b.update(Instant::now());
        if b.needs_frame() {
            b.draw(&mut pixels, Instant::now());
        }
    }
    assert!(b.title().contains("load load error ran module"), "{:?}", b.title());
    let mut asked = asked.lock().unwrap().clone();
    asked.retain(|p| p != "/favicon.ico");
    asked.sort();
    assert_eq!(asked, ["/", "/a.js", "/m.js"]);
}
