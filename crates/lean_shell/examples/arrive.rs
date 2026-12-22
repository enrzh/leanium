//! How soon a live page asks for its files and is shown.
//!
//! `cargo run --release -p lean_shell --example arrive -- [RUNS] URL...`, where
//! `slow` stands for a local document of 2 MB that comes with 200 KB/s and
//! names files at its start and end. Prints medians in ms since the start.

use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use lean_net::Client;
use lean_shell::session::{Arrived, Cancel, Command, Navigation, PageSession, SessionOptions, Update};
use lean_shell::Viewport;

type Log = Arc<Mutex<Vec<(String, Instant)>>>;

fn slow_page() -> String {
    let mut page = "<!doctype html><html lang=en><head><meta charset=utf-8><title>t</title><link rel=stylesheet href=/early.css><script src=/early.js></script></head><body><img src=/early.png>".to_owned();
    while page.len() < 2_000_000 {
        page += &format!("<div class=card><h2>Part {}</h2><p>Some text with <a href=/x>a link</a> and <b>bold words</b> in it, long enough for a line or two of the page.</p></div>\n", page.len());
    }
    page + "<link rel=stylesheet href=/late.css><script src=/late.js></script><img src=/late.png></body></html>"
}

fn serve(mut stream: TcpStream, page: &str, log: &Log) {
    let (mut head, mut byte) = (Vec::new(), [0u8; 1]);
    while !head.ends_with(b"\r\n\r\n") {
        match stream.read(&mut byte) {
            Ok(1) => head.push(byte[0]),
            _ => return,
        }
    }
    let head = String::from_utf8_lossy(&head).into_owned();
    let path = head.split_whitespace().nth(1).unwrap_or("/").to_owned();
    if let Ok(mut log) = log.lock() {
        log.push((path.clone(), Instant::now()));
    }
    let (mime, body) = match path.rsplit('.').next() {
        Some("css") => ("text/css", ".card{margin:8px;padding:8px;border:1px solid #ccc}"),
        Some("js") => ("text/javascript", "document.title += '.'"),
        Some("png") => ("image/png", ""),
        _ => ("text/html; charset=utf-8", page),
    };
    let _ = write!(stream, "HTTP/1.1 200 OK\r\nContent-Type: {mime}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n", body.len());
    let started = Instant::now();
    for (i, piece) in body.as_bytes().chunks(4000).enumerate() {
        let due = Duration::from_millis(20 * i as u64);
        std::thread::sleep(due.saturating_sub(started.elapsed()));
        if stream.write_all(piece).is_err() {
            return;
        }
    }
}

fn start_server(log: Log) -> String {
    let listener = TcpListener::bind("127.0.0.1:0").expect("a port");
    let base = format!("http://{}/", listener.local_addr().expect("an address"));
    let page = Arc::new(slow_page());
    std::thread::spawn(move || {
        for stream in listener.incoming().flatten() {
            let (page, log) = (page.clone(), log.clone());
            std::thread::spawn(move || serve(stream, &page, &log));
        }
    });
    base
}

/// First request, document or its head, first frame, layouts after it, load,
/// everything; for the local page also the request for the last file.
fn visit(url: &str, log: &Log) -> [f64; 7] {
    let client = Arc::new(Client::new(Default::default()));
    if let Ok(mut log) = log.lock() {
        log.clear();
    }
    let started = Instant::now();
    let ms = |t: Instant| (t - started).as_secs_f64() * 1000.0;
    let (done, watched) = (Arc::new(AtomicBool::new(false)), client.clone());
    let watcher = std::thread::spawn({
        let done = done.clone();
        move || {
            while watched.stats().requests < 2 && !done.load(Ordering::Relaxed) {
                std::thread::sleep(Duration::from_micros(200));
            }
            Instant::now()
        }
    });
    let mut options = SessionOptions::default();
    options.load.viewport = Viewport { width: 1280.0, height: 800.0, device_pixel_ratio: 1.0 };
    let mut arrived = Arrived::fetch(&client, &Navigation::to(url), options).expect("the document");
    let document = Instant::now();
    let mut s = PageSession::open(&mut arrived, None, None, true, &Cancel::default()).expect("a page");
    let first = Instant::now();
    let (mut layouts, mut load, mut asked) = (0.0, None, Instant::now());
    let end = started + Duration::from_secs(60);
    while Instant::now() < end {
        s.run(Instant::now());
        if s.is_dirty() {
            s.refresh();
            layouts += 1.0;
        }
        if load.is_none() && asked.elapsed() > Duration::from_millis(15) {
            s.command(Command::Eval("document.readyState".into()), Instant::now());
            asked = Instant::now();
            let complete = |u: &Update| matches!(u, Update::Evaluated(Ok(v)) if v == "complete");
            if s.take_updates().iter().any(complete) {
                load = Some(Instant::now());
            }
        }
        if !s.is_fetching() && !s.is_dirty() && (load.is_some() || !s.has_scripts()) {
            break;
        }
        std::thread::sleep(Duration::from_millis(1));
    }
    let all = Instant::now();
    done.store(true, Ordering::Relaxed);
    let request = watcher.join().unwrap_or(all);
    let late = log.lock().ok().and_then(|l| l.iter().find(|l| l.0 == "/late.css").map(|l| l.1));
    [ms(request), ms(document), ms(first), layouts, load.map_or(f64::NAN, ms), ms(all), late.map_or(f64::NAN, ms)]
}

fn main() {
    let mut args: Vec<String> = std::env::args().skip(1).collect();
    let runs: usize = args.first().and_then(|a| a.parse().ok()).inspect(|_| drop(args.remove(0))).unwrap_or(5);
    let log = Log::default();
    println!("{:44} {:>8} {:>8} {:>8} {:>8} {:>8} {:>8} {:>8}", "medians", "request", "document", "frame", "layouts", "load", "all", "late");
    for url in &args {
        let target = if url == "slow" { start_server(log.clone()) } else { url.clone() };
        let all: Vec<[f64; 7]> = (0..runs).map(|_| visit(&target, &log)).collect();
        let median = |i: usize| {
            let mut v: Vec<f64> = all.iter().map(|r| r[i]).collect();
            v.sort_by(f64::total_cmp);
            v[v.len() / 2]
        };
        let line: Vec<String> = (0..7).map(|i| format!("{:8.1}", median(i))).collect();
        println!("{url:44} {}", line.join(" "));
    }
}
