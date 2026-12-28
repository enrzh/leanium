//! Downloads to files and streamed uploads over HTTP/1.1 (HTTP/2 and HTTP/3: `h2.rs`, `h3.rs`).

mod common;

use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use common::*;
use lean_net::*;

fn dir(name: &str) -> PathBuf {
    let d = std::env::temp_dir().join(format!("lean-transfer-{}-{name}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).unwrap();
    d
}

fn pattern(n: usize) -> Vec<u8> {
    (0..n).map(|i| (i % 251) as u8).collect()
}

// ------------------------------------------------------------------ downloads

/// A file that supports ranges. `cut`: the first answer ends after that many bytes.
struct FileServer {
    url: String,
    etag: Arc<Mutex<String>>,
    /// The `Range` and `If-Range` of each request.
    ranges: Arc<Mutex<Vec<(String, String)>>>,
}

fn file_server(body: Vec<u8>, cut: usize, ranges_work: bool) -> FileServer {
    let l = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}/big.bin", l.local_addr().unwrap());
    let (etag, ranges) = (Arc::new(Mutex::new("\"v1\"".to_string())), Arc::new(Mutex::new(Vec::new())));
    let (e2, r2) = (etag.clone(), ranges.clone());
    std::thread::spawn(move || {
        for (i, s) in l.incoming().enumerate() {
            let mut s = s.unwrap();
            let head = read_head(&mut s, &mut Vec::new()).to_ascii_lowercase();
            let get = |n: &str| head.lines().find_map(|l| l.strip_prefix(n)).unwrap_or("").trim().to_string();
            assert_eq!(get("accept-encoding:"), "identity");
            let (range, if_range) = (get("range:"), get("if-range:"));
            let tag = e2.lock().unwrap().clone();
            let from = range.strip_prefix("bytes=").and_then(|r| r.strip_suffix('-')?.parse::<usize>().ok());
            r2.lock().unwrap().push((range, if_range.clone()));
            let (status, part) = match from {
                Some(n) if ranges_work && if_range == tag && n >= body.len() => (format!("416 X\r\nContent-Range: bytes */{}", body.len()), &[][..]),
                Some(n) if ranges_work && if_range == tag => (format!("206 X\r\nContent-Range: bytes {n}-{}/{}", body.len() - 1, body.len()), &body[n..]),
                _ => ("200 OK".into(), &body[..]),
            };
            let _ = s.write_all(format!("HTTP/1.1 {status}\r\nETag: {tag}\r\nContent-Type: application/zip\r\nContent-Length: {}\r\nConnection: close\r\n\r\n", part.len()).as_bytes());
            let end = if i == 0 { cut.min(part.len()) } else { part.len() };
            let _ = s.write_all(&part[..end]);
        }
    });
    FileServer { url, etag, ranges }
}

fn read_head(s: &mut TcpStream, rest: &mut Vec<u8>) -> String {
    loop {
        if let Some(p) = rest.windows(4).position(|w| w == b"\r\n\r\n") {
            let head = String::from_utf8_lossy(&rest[..p]).into_owned();
            rest.drain(..p + 4);
            return head;
        }
        let mut b = [0; 4096];
        match s.read(&mut b) {
            Ok(n @ 1..) => rest.extend_from_slice(&b[..n]),
            _ => return String::new(),
        }
    }
}

fn job(url: &str, path: PathBuf) -> Download {
    Download { request: Request::get(url), path, resume: None }
}

#[test]
fn a_download_reports_progress_and_goes_on_after_a_cut() {
    let (d, body) = (dir("resume"), pattern(3_000_000));
    let srv = file_server(body.clone(), 1_000_000, true);
    let c = Client::new(ClientConfig::default());
    let mut j = job(&srv.url, d.join("x.part"));
    let mut steps = Vec::new();
    let e = c.download(&j, |p| { steps.push(*p); true }).unwrap_err();
    assert_eq!(steps[0], DownloadProgress { received: 0, total: Some(3_000_000) });
    assert!(steps.windows(2).all(|w| w[0].received < w[1].received && w[1].received - w[0].received <= 64 * 1024));
    assert!(!matches!(e.error, NetError::Cancelled) && e.status.is_none(), "{e:?}");
    let at = e.resume.clone().unwrap();
    assert_eq!((at.received, at.validator.as_str(), at.total), (1_000_000, "\"v1\"", Some(3_000_000)));

    j.resume = e.resume;
    // Bytes past the point are not trusted.
    std::fs::OpenOptions::new().append(true).open(&j.path).unwrap().write_all(b"garbage").unwrap();
    let mut first = None;
    let done = c.download(&j, |p| { first.get_or_insert(*p); true }).unwrap();
    assert_eq!(first.unwrap().received, 1_000_000);
    assert_eq!((done.bytes, done.resumed, done.response.status, done.response.mime.as_str()), (3_000_000, true, 206, "application/zip"));
    assert_eq!(std::fs::read(&j.path).unwrap(), body);
    assert_eq!(*srv.ranges.lock().unwrap(), [("".into(), "".into()), ("bytes=1000000-".into(), "\"v1\"".to_string())]);

    // All of it was there already.
    j.resume = Some(ResumePoint { received: 3_000_000, ..at });
    assert_eq!(c.download(&j, |_| true).unwrap().bytes, 3_000_000);
    assert_eq!(std::fs::read(&j.path).unwrap(), body);
    std::fs::remove_dir_all(d).unwrap();
}

#[test]
fn another_version_or_no_ranges_start_again() {
    let d = dir("restart");
    for (name, works, tag, on_disk) in [("changed", true, "\"v2\"", 500), ("noranges", false, "\"v1\"", 500), ("filegone", true, "\"v1\"", 0)] {
        let body = pattern(200_000);
        let srv = file_server(body.clone(), usize::MAX, works);
        *srv.etag.lock().unwrap() = tag.into();
        let mut j = job(&srv.url, d.join(name));
        if on_disk > 0 {
            std::fs::write(&j.path, vec![b'x'; on_disk]).unwrap();
        }
        j.resume = Some(ResumePoint { received: 500, validator: "\"v1\"".into(), total: None });
        let done = Client::new(ClientConfig::default()).download(&j, |_| true).unwrap();
        assert_eq!((done.bytes, done.resumed), (200_000, false), "{name}");
        assert_eq!(std::fs::read(&j.path).unwrap(), body, "{name}");
    }
    std::fs::remove_dir_all(d).unwrap();
}

#[test]
fn a_full_reply_leaves_the_resumed_handle_alone() {
    let d = dir("handle");
    let srv = file_server(b"new body".to_vec(), usize::MAX, true);
    let old = d.join("old");
    let new = d.join("new");
    std::fs::write(&old, b"old").unwrap();
    let file = std::fs::File::options().write(true).open(&old).unwrap();
    let point = ResumePoint { received: 3, validator: "\"old\"".into(), total: Some(8) };
    let fresh = |head: &Response, total| {
        let out = DownloadFile::new(std::fs::File::create_new(&new).unwrap(), head, total);
        assert_eq!(out.checkpoint().unwrap().validator, "\"v1\"");
        Ok(out)
    };
    let client = Client::new(ClientConfig::default());
    client.download_into(&Request::get(srv.url), Some((file, point)), fresh, |_| true).unwrap();
    assert_eq!(std::fs::read(old).unwrap(), b"old");
    assert_eq!(std::fs::read(new).unwrap(), b"new body");
    std::fs::remove_dir_all(d).unwrap();
}

#[test]
fn a_wrong_range_is_never_glued_on() {
    let d = dir("wrong");
    for bad in ["bytes 400-999/1000", "bytes 500-999/2000", "bytes 500-899/1000", "nonsense", "bytes 500-1099/1100"] {
        let srv = serve(move |r| match r.headers.iter().any(|(k, _)| k == "range") {
            true => http(206, &[("Content-Range", bad), ("ETag", "\"v1\"")], &[b'?'; 500]),
            false => http(200, &[], &[b'n'; 1000]),
        });
        let mut j = job(&srv.url("/"), d.join("f"));
        std::fs::write(&j.path, [b'o'; 500]).unwrap();
        j.resume = Some(ResumePoint { received: 500, validator: "\"v1\"".into(), total: Some(1000) });
        let done = Client::new(ClientConfig::default()).download(&j, |_| true).unwrap();
        assert_eq!((done.bytes, done.resumed), (1000, false), "{bad}");
        assert_eq!(std::fs::read(&j.path).unwrap(), [b'n'; 1000], "{bad}");
    }
    std::fs::remove_dir_all(d).unwrap();
}

#[test]
fn errors_cancelling_and_limits() {
    let d = dir("errors");
    let c = Client::new(ClientConfig::default());
    let srv = serve(|r| if r.path == "/404" { http(404, &[], b"<h1>no") } else { http(200, &[("ETag", "\"a\"")], &pattern(1_000_000)) });
    let e = c.download(&job(&srv.url("/404"), d.join("a")), |_| true).unwrap_err();
    assert_eq!((e.status, e.resume), (Some(404), None));
    assert_eq!(std::fs::read(d.join("a")).unwrap(), b"", "an error page is not the file");

    let e = c.download(&job(&srv.url("/"), d.join("b")), |p| p.received < 300_000).unwrap_err();
    let got = std::fs::metadata(d.join("b")).unwrap().len();
    assert_eq!((e.error, e.resume.unwrap().received), (NetError::Cancelled, got));
    assert!((300_000..400_000).contains(&got));
    assert_eq!(c.download(&job(&srv.url("/"), d.join("b")), |_| false).unwrap_err().error, NetError::Cancelled);

    let mut j = job(&srv.url("/"), d.join("c"));
    j.request.max_response_bytes = Some(1000);
    assert_eq!(c.download(&j, |_| true).unwrap_err().error, NetError::TooLarge { limit: 1000 });
    let e = c.download(&job(&srv.url("/"), d.join("no/such/dir")), |_| true).unwrap_err();
    assert!(matches!(e.error, NetError::Io(_)));
    std::fs::remove_dir_all(d).unwrap();
}

/// The way of a navigation: look at the first bytes, then decide.
#[test]
fn a_response_under_way_can_become_a_file() {
    let d = dir("takeover");
    let body = [b"PK\x03\x04".to_vec(), pattern(400_000)].concat();
    let b2 = body.clone();
    let srv = serve(move |_| http(200, &[("Content-Type", "text/plain"), ("ETag", "\"a\"")], &b2));
    let c = Client::new(ClientConfig::default());
    let state = std::cell::RefCell::new((None, Vec::new(), None::<DownloadFile>));
    c.fetch_streaming_sized(
        &Request::get(srv.url("/get?x")),
        |head, _, len| {
            state.borrow_mut().0 = Some((head.clone(), len));
            true
        },
        |data| {
            let (head, held, file) = &mut *state.borrow_mut();
            if let Some(f) = file {
                return f.write(data).is_ok();
            }
            held.extend_from_slice(data);
            if held.len() >= SNIFF_LENGTH {
                let (head, len) = head.as_ref().unwrap();
                let mime = compute_mime(head.header("content-type"), false, held);
                let cd = head.header("content-disposition");
                assert!(is_download(cd, &mime, |m| m.starts_with("text/")), "{mime}");
                let (_, f) = create_unique(&d, &suggested_file_name(cd, &head.final_url, &mime)).unwrap();
                let mut f = DownloadFile::new(f, head, *len);
                f.write(held).unwrap();
                *file = Some(f);
            }
            true
        },
    )
    .unwrap();
    let f = state.into_inner().2.unwrap();
    assert_eq!(f.progress(), DownloadProgress { received: 400_004, total: Some(400_004) });
    assert_eq!(f.resume_point().unwrap().validator, "\"a\"");
    assert_eq!(f.finish().unwrap(), 400_004);
    assert_eq!(std::fs::read(d.join("get")).unwrap(), body);
    std::fs::remove_dir_all(d).unwrap();
}

// ------------------------------------------------------------------ uploads

/// Answers with the length and a checksum of the body it was sent, and how that was framed.
fn sink_server() -> (String, Arc<AtomicUsize>) {
    let l = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}", l.local_addr().unwrap());
    let hits = Arc::new(AtomicUsize::new(0));
    let h2 = hits.clone();
    std::thread::spawn(move || {
        for s in l.incoming() {
            let (mut s, hits) = (s.unwrap(), h2.clone());
            std::thread::spawn(move || {
                let mut rest = Vec::new();
                loop {
                    let head = read_head(&mut s, &mut rest).to_ascii_lowercase();
                    if head.is_empty() {
                        return;
                    }
                    hits.fetch_add(1, Ordering::SeqCst);
                    let len = head.lines().find_map(|l| l.strip_prefix("content-length:")?.trim().parse::<usize>().ok());
                    let mut more = |rest: &mut Vec<u8>| {
                        let mut b = [0; 65536];
                        match s.read(&mut b) {
                            Ok(n @ 1..) => { rest.extend_from_slice(&b[..n]); true }
                            _ => false,
                        }
                    };
                    let (mut n, mut sum) = (0u64, 0u64);
                    let mut take = |d: &[u8]| d.iter().for_each(|b| { n += 1; sum = sum.wrapping_mul(31).wrapping_add(*b as u64) });
                    let framing = match len {
                        Some(mut left) => {
                            while left > 0 {
                                if rest.is_empty() && !more(&mut rest) {
                                    return;
                                }
                                let k = left.min(rest.len());
                                take(&rest[..k]);
                                rest.drain(..k);
                                left -= k;
                            }
                            "sized"
                        }
                        None => {
                            assert!(head.contains("transfer-encoding: chunked"), "{head}");
                            loop {
                                let p = loop {
                                    if let Some(p) = rest.windows(2).position(|w| w == b"\r\n") {
                                        break p;
                                    }
                                    if !more(&mut rest) {
                                        return;
                                    }
                                };
                                let size = usize::from_str_radix(std::str::from_utf8(&rest[..p]).unwrap(), 16).unwrap();
                                while rest.len() < p + 2 + size + 2 {
                                    if !more(&mut rest) {
                                        return;
                                    }
                                }
                                take(&rest[p + 2..p + 2 + size]);
                                rest.drain(..p + 4 + size);
                                if size == 0 {
                                    break;
                                }
                            }
                            "chunked"
                        }
                    };
                    let reply = if head.starts_with("post /redirect") {
                        "HTTP/1.1 307 X\r\nLocation: /there\r\nContent-Length: 0\r\n\r\n".to_string()
                    } else {
                        let b = format!("{framing} {n} {sum}");
                        format!("HTTP/1.1 200 OK\r\nContent-Type: text/plain\r\nContent-Length: {}\r\n\r\n{b}", b.len())
                    };
                    let _ = s.write_all(reply.as_bytes());
                }
            });
        }
    });
    (url, hits)
}

fn expect(framing: &str, body: &[u8]) -> String {
    format!("{framing} {} {}", body.len(), body.iter().fold(0u64, |s, b| s.wrapping_mul(31).wrapping_add(*b as u64)))
}

fn post(url: String, body: UploadBody) -> Request {
    let mut r = Request::get(url);
    r.method = "POST".into();
    r.body_stream = Some(body);
    r
}

fn text(c: &Client, r: &Request) -> String {
    String::from_utf8(c.fetch(r).unwrap().body).unwrap()
}

#[test]
fn bodies_are_streamed_from_files_readers_and_forms() {
    let (d, data) = (dir("upload"), pattern(2_500_000));
    let (url, hits) = sink_server();
    let c = Client::new(ClientConfig::default());
    std::fs::write(d.join("f"), &data).unwrap();
    let last = Arc::new(AtomicU64::new(0));
    let l2 = last.clone();
    let file = UploadBody::from_file(d.join("f")).unwrap().on_progress(move |n, total| {
        assert_eq!(total, Some(2_500_000));
        assert!(n > l2.swap(n, Ordering::SeqCst) || n < 100_000);
    });
    assert_eq!(text(&c, &post(format!("{url}/a"), file.clone())), expect("sized", &data));
    assert_eq!(last.load(Ordering::SeqCst), 2_500_000);
    // 307: sent again.
    assert_eq!(text(&c, &post(format!("{url}/redirect"), file)), expect("sized", &data));
    assert_eq!(hits.load(Ordering::SeqCst), 3);

    let reader = |len| UploadBody::from_reader(len, std::io::Cursor::new(pattern(2_500_000)));
    assert_eq!(text(&c, &post(format!("{url}/a"), reader(None))), expect("chunked", &data));
    assert_eq!(text(&c, &post(format!("{url}/a"), reader(Some(1000)))), expect("sized", &data[..1000]));
    assert_eq!(text(&c, &post(format!("{url}/a"), reader(Some(0)))), expect("sized", b""));
    // Read once: neither a redirect nor a second request can have it.
    let once = post(format!("{url}/redirect"), reader(None));
    assert!(matches!(c.fetch(&once), Err(NetError::Protocol(_))));
    assert!(matches!(c.fetch(&once), Err(NetError::Protocol(_))));

    let mut form = MultipartForm::new();
    form.text("a", "b");
    form.file("f", "f.bin", "", d.join("f")).unwrap();
    let (ct, body) = form.finish();
    let len = body.len().unwrap();
    let mut r = post(format!("{url}/a"), body);
    r.headers.push(("Content-Type".into(), ct));
    assert!(text(&c, &r).starts_with(&format!("sized {len} ")));
    std::fs::remove_dir_all(d).unwrap();
}

#[test]
fn a_failing_source_is_an_io_error() {
    let (url, _) = sink_server();
    let c = Client::new(ClientConfig::default());
    let e = c.fetch(&post(format!("{url}/"), UploadBody::from_reader(Some(500_000), &b"short"[..]))).unwrap_err();
    assert!(matches!(&e, NetError::Io(m) if m.contains("shorter")), "{e:?}");
    let gone = UploadBody::from_opener(None, || Err(std::io::ErrorKind::NotFound.into()));
    assert!(matches!(c.fetch(&post(format!("{url}/"), gone)), Err(NetError::Io(_))));
    assert_eq!(c.live_connections(), 0);
}

#[test]
fn a_server_that_does_not_read_holds_the_source_back_and_cancel_frees_it() {
    let l = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}/", l.local_addr().unwrap());
    let _held = std::thread::spawn(move || {
        let held: Vec<_> = l.incoming().take(2).collect();
        std::thread::sleep(Duration::from_secs(20));
        drop(held);
    });
    let c = Client::new(ClientConfig { read_timeout: Some(Duration::from_millis(700)), ..ClientConfig::default() });
    let read = Arc::new(AtomicU64::new(0));
    let endless = |read: &Arc<AtomicU64>| {
        let read = read.clone();
        UploadBody::from_reader(None, std::io::repeat(7)).on_progress(move |n, _| read.store(n, Ordering::SeqCst))
    };
    let mut r = post(url.clone(), endless(&read));
    r.idle_timeout = IdleTimeout::After(Duration::from_millis(700));
    let began = Instant::now();
    assert_eq!(c.fetch(&r).unwrap_err(), NetError::Timeout);
    assert!(began.elapsed() < Duration::from_secs(4), "{:?}", began.elapsed());
    // What fits in the socket buffers of both ends.
    assert!(read.load(Ordering::SeqCst) < 8_000_000);

    let c = Client::new(ClientConfig::default());
    let handle = CancelHandle::new();
    let mut r = post(url, endless(&read));
    r.cancel = Some(handle.clone());
    let t = std::thread::spawn(move || (c.fetch(&r).unwrap_err(), Instant::now()));
    std::thread::sleep(Duration::from_millis(300));
    let cancelled = Instant::now();
    handle.cancel();
    let (e, at) = t.join().unwrap();
    assert_eq!(e, NetError::Cancelled);
    assert!(at - cancelled < Duration::from_millis(500));
}
