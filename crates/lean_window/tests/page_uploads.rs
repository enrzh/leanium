//! Long bodies of requests that script in a page process makes (`--page-processes`): they
//! are too long for one message to the browser.
#![cfg(target_os = "macos")]

use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::mpsc::channel;
use std::sync::Arc;
use std::time::{Duration, Instant};

use lean_window::{Browser, Options};

/// Not a multiple of any piece.
const LENGTH: usize = (5 << 20) + 7;

/// Bytes `i * 7 % 251`, so that a piece in a wrong place is seen.
const PAGE: &str = "<!doctype html><title>begun</title><script>
const bytes = new Uint8Array(LENGTH);
for (let i = 0; i < bytes.length; i++) bytes[i] = i * 7 % 251;
const say = (text) => document.title = text;
(async () => { try { SCRIPT } catch (e) { say('failed ' + e.name); } })();
</script>";

fn is_right(body: &[u8]) -> bool {
    body.len() == LENGTH && body.iter().enumerate().all(|(i, b)| usize::from(*b) == i * 7 % 251)
}

fn answer(mut stream: TcpStream, script: &str, cut: &AtomicUsize) {
    let mut from = BufReader::new(stream.try_clone().unwrap());
    let line = |from: &mut BufReader<TcpStream>| {
        let mut line = String::new();
        let _ = from.read_line(&mut line);
        line.trim_end().to_ascii_lowercase()
    };
    let path = line(&mut from).split(' ').nth(1).unwrap_or_default().to_owned();
    let mut length = 0;
    loop {
        let header = line(&mut from);
        if header.is_empty() {
            break;
        }
        length = header.strip_prefix("content-length: ").map_or(length, |l| l.parse().unwrap());
    }
    if path == "/slow" {
        // Takes a little and then no more, until the page gives up.
        from.read_exact(&mut vec![0; 1000]).unwrap();
        cut.fetch_add(1, Ordering::SeqCst);
        std::thread::sleep(Duration::from_millis(300));
        let _ = std::io::copy(&mut from, &mut std::io::sink());
        cut.fetch_add(1, Ordering::SeqCst);
        return;
    }
    let mut body = vec![0; length];
    if from.read_exact(&mut body).is_err() {
        return;
    }
    let (status, more, text) = match path.as_str() {
        // What a form sends as text begins with a name, and its lines end in another way.
        "/form" => {
            let is_right = body.len() == LENGTH + 4 && body.starts_with(b"a=") && body[2..].iter().take(LENGTH).all(|b| *b == b'x');
            ("200 OK", "content-type: text/html", format!("<title>said {}</title>", if is_right { "right".into() } else { format!("{} bytes", body.len()) }))
        }
        "/" => ("200 OK", "content-type: text/html", PAGE.replace("LENGTH", &LENGTH.to_string()).replace("SCRIPT", script)),
        "/moved" => ("307 Moved", "location: /take", String::new()),
        "/other" => ("303 Other", "location: /take", String::new()),
        _ => ("200 OK", "content-type: text/plain", if is_right(&body) { "right".into() } else { format!("{} bytes", body.len()) }),
    };
    let _ = write!(stream, "HTTP/1.1 {status}\r\nconnection: close\r\ncache-control: no-store\r\n{more}\r\ncontent-length: {}\r\n\r\n{text}", text.len());
}

/// Runs this in a page until its title is another one, and returns that. The number says how
/// far `/slow` has come.
fn run(script: &'static str) -> (String, Arc<AtomicUsize>) {
    let cut = Arc::<AtomicUsize>::default();
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let home = format!("http://{}/", listener.local_addr().unwrap());
    let theirs = cut.clone();
    std::thread::spawn(move || {
        for stream in listener.incoming().flatten() {
            let cut = theirs.clone();
            std::thread::spawn(move || answer(stream, script, &cut));
        }
    });
    let (tx, wake) = channel();
    let waker = Arc::new(move || {
        let _ = tx.send(());
    });
    let options = Options { page_processes: true, page_program: Some(env!("CARGO_BIN_EXE_leanium-page").into()), ..Options::default() };
    let mut b = Browser::new(options, (400, 300), 1.0, waker);
    b.navigate(&home, Instant::now());
    let start = Instant::now();
    loop {
        let _ = wake.recv_timeout(Duration::from_millis(5));
        b.update(Instant::now());
        let title = b.title().to_owned();
        let is_over = title.starts_with("said") || title.starts_with("failed");
        if is_over && !(script.contains("/slow") && cut.load(Ordering::SeqCst) < 2) {
            return (title, cut);
        }
        assert!(start.elapsed() < Duration::from_secs(30), "{title}, {}", cut.load(Ordering::SeqCst));
    }
}

#[test]
fn a_blob_arrives_as_a_whole() {
    let (title, _) = run("const r = await fetch('/take', { method: 'POST', body: new Blob([bytes]) }); say('said ' + await r.text());");
    assert_eq!(title, "said right");
}

#[test]
fn so_does_what_an_old_request_sends() {
    let (title, _) = run("const x = new XMLHttpRequest(); x.open('POST', '/take'); x.onloadend = () => say('said ' + x.responseText); x.send(bytes);");
    assert_eq!(title, "said right");
}

#[test]
fn it_goes_along_where_a_redirect_leads() {
    let (title, _) = run("const r = await fetch('/moved', { method: 'POST', body: bytes }); say('said ' + await r.text());");
    assert_eq!(title, "said right");
    // This kind of redirect wants the answer only.
    let (title, _) = run("const r = await fetch('/other', { method: 'POST', body: bytes }); say('said ' + await r.text());");
    assert_eq!(title, "said 0 bytes");
}

/// It is too long for one message to the browser, which makes the request.
#[test]
fn a_long_form_leads_the_page_elsewhere() {
    let (title, _) = run("const f = document.createElement('form'), t = document.createElement('textarea');
        [f.method, f.action, f.enctype, t.name, t.value] = ['post', '/form', 'text/plain', 'a', 'x'.repeat(bytes.length)];
        f.append(t); document.documentElement.append(f); f.submit();");
    assert_eq!(title, "said right");
}

/// The page is not the one that has to wait for it, and the server hears of the end.
#[test]
fn one_that_is_broken_off_ends() {
    let (title, cut) = run("const c = new AbortController(); setTimeout(() => c.abort(), 200); await fetch('/slow', { method: 'POST', body: bytes, signal: c.signal });");
    assert_eq!((title.as_str(), cut.load(Ordering::SeqCst)), ("failed AbortError", 2));
}
