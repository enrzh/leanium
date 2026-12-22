//! End-to-end tests against a local HTTP server on 127.0.0.1.

use std::collections::HashMap;
use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::{Arc, Condvar, Mutex};
use std::time::Duration;

use lean_paint::{encode_png, FontContext, Pixmap};
use lean_shell::{
    capture, default_renderer, style, CaptureOptions, LoadOptions, PageLoader, ResourceKind, Viewport,
};

fn png(w: u32, h: u32) -> Vec<u8> {
    encode_png(&Pixmap::new(w, h).unwrap())
}

#[derive(Default)]
struct Shared {
    hits: Mutex<HashMap<String, usize>>,
    /// Image requests that have arrived and wait for each other.
    rendezvous: (Mutex<usize>, Condvar),
    overlapped: Mutex<bool>,
}

struct Server {
    port: u16,
    shared: Arc<Shared>,
}

impl Server {
    fn start(routes: Vec<(&'static str, &'static str, Vec<u8>)>) -> Server {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let shared = Arc::new(Shared::default());
        let routes = Arc::new(routes);
        let s = shared.clone();
        std::thread::spawn(move || {
            for stream in listener.incoming().flatten() {
                let (s, routes) = (s.clone(), routes.clone());
                std::thread::spawn(move || serve(stream, &s, &routes));
            }
        });
        Server { port, shared }
    }

    fn url(&self, path: &str) -> String {
        format!("http://127.0.0.1:{}{path}", self.port)
    }

    fn hits(&self, path: &str) -> usize {
        self.shared.hits.lock().unwrap().get(path).copied().unwrap_or(0)
    }
}

fn serve(mut stream: TcpStream, shared: &Shared, routes: &[(&str, &str, Vec<u8>)]) {
    let mut buf = Vec::new();
    let mut chunk = [0u8; 1024];
    while !buf.windows(4).any(|w| w == b"\r\n\r\n") {
        match stream.read(&mut chunk) {
            Ok(0) | Err(_) => return,
            Ok(n) => buf.extend_from_slice(&chunk[..n]),
        }
    }
    let head = String::from_utf8_lossy(&buf).into_owned();
    let path = head.split_whitespace().nth(1).unwrap_or("/").to_owned();
    *shared.hits.lock().unwrap().entry(path.clone()).or_default() += 1;
    // The two photos wait until both requests are in flight at once.
    if path == "/a.png" || path == "/b.png" {
        let (lock, cv) = &shared.rendezvous;
        let mut arrived = lock.lock().unwrap();
        *arrived += 1;
        cv.notify_all();
        let (guard, timeout) = cv
            .wait_timeout_while(arrived, Duration::from_secs(5), |n| *n < 2)
            .unwrap();
        drop(guard);
        if !timeout.timed_out() {
            *shared.overlapped.lock().unwrap() = true;
        }
    }
    let (status, mime, body) = match routes.iter().find(|r| r.0 == path) {
        Some((_, mime, body)) => ("200 OK", *mime, body.clone()),
        None => ("404 Not Found", "text/plain", b"nope".to_vec()),
    };
    let _ = write!(
        stream,
        "HTTP/1.1 {status}\r\nContent-Type: {mime}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
        body.len()
    );
    let _ = stream.write_all(&body);
}

const PAGE: &str = r#"<!doctype html><html><head><title>Local  Test</title>
<link rel="stylesheet" href="/css/style.css">
<link rel="icon" href="/favicon.ico"></head>
<body><h1>Hello</h1><p>Some words to wrap around the page.</p>
<img src="/a.png" width=40 height=20><img src="b.png"><div class=bg>x</div></body></html>"#;

fn site() -> Server {
    Server::start(vec![
        ("/index.html", "text/html; charset=utf-8", PAGE.as_bytes().to_vec()),
        ("/css/style.css", "text/css", b"@import url(imp.css); body { color: #123456 }".to_vec()),
        ("/css/imp.css", "text/css", b".bg { background-image: url(../c.png); }".to_vec()),
        ("/a.png", "image/png", png(40, 20)),
        ("/b.png", "image/png", png(8, 8)),
        ("/c.png", "image/png", png(4, 4)),
    ])
}

#[test]
fn loads_everything_once_and_in_parallel() {
    let server = site();
    let loader = PageLoader::new();
    let opts = LoadOptions {
        viewport: Viewport {
            width: 640.0,
            height: 480.0,
            device_pixel_ratio: 1.0,
        },
        ..LoadOptions::default()
    };
    let page = loader.load(&server.url("/index.html"), &opts).unwrap();

    for path in ["/index.html", "/css/style.css", "/css/imp.css", "/a.png", "/b.png", "/c.png"] {
        assert_eq!(server.hits(path), 1, "{path} must be fetched exactly once");
    }
    assert_eq!(server.hits("/favicon.ico"), 0, "icons are skipped");
    assert!(*server.shared.overlapped.lock().unwrap(), "images were fetched one after the other");
    assert!(page.errors.is_empty(), "{:?}", page.errors);
    assert_eq!(page.counts.css_late_fetches, 0, "the @import was not prefetched");
    assert_eq!(page.counts.stylesheets, 2);
    assert_eq!(page.counts.images, 3);
    assert_eq!(page.counts.resources_requested, 5);
    assert!(page.counts.bytes_downloaded > 0);
    assert_eq!(page.title().as_deref(), Some("Local Test"));

    // Intrinsic sizes and the node lookup the layout resolver will use.
    let a = page.images.get(&server.url("/a.png")).unwrap();
    assert_eq!((a.width, a.height), (40, 20));
    let c = page.images.get(&server.url("/c.png")).unwrap();
    assert_eq!((c.width, c.height), (4, 4));
    let doc = &page.document;
    let imgs: Vec<_> = doc
        .descendants(doc.root())
        .filter(|&n| doc.tag_name(n) == Some("img"))
        .collect();
    assert_eq!(imgs.len(), 2);
    assert_eq!(page.images.for_node(imgs[1]).unwrap().width, 8);

    // The pipeline ends in a PNG.
    let mut styles = style(&page, opts.viewport);
    let mut fonts = FontContext::new();
    let cap = capture(
        &page,
        &mut styles,
        default_renderer(),
        &mut fonts,
        &CaptureOptions {
            viewport: opts.viewport,
            full_page: false,
            background: lean_paint::Color::WHITE,
        },
    )
    .unwrap();
    assert_eq!(&cap.png[..8], b"\x89PNG\r\n\x1a\n");
    assert_eq!((cap.width, cap.height), (640, 480));
    assert!(cap.timings.paint > Duration::ZERO);
}

#[test]
fn no_images_skips_them() {
    let server = site();
    let opts = LoadOptions {
        load_images: false,
        ..LoadOptions::default()
    };
    let page = PageLoader::new().load(&server.url("/index.html"), &opts).unwrap();
    assert_eq!(page.counts.images, 0);
    for p in ["/a.png", "/b.png", "/c.png"] {
        assert_eq!(server.hits(p), 0);
    }
    assert_eq!(server.hits("/css/imp.css"), 1);
}

#[test]
fn bad_resources_become_errors() {
    let svg = br#"<svg xmlns="http://www.w3.org/2000/svg"/>"#.to_vec();
    let server = Server::start(vec![
        (
            "/p.html",
            "text/html",
            br#"<link rel=stylesheet href=/missing.css><img src=/gone.png><img src=/x.svg><img src=/junk.png>"#.to_vec(),
        ),
        ("/x.svg", "image/svg+xml", svg),
        ("/junk.png", "image/png", b"not an image".to_vec()),
    ]);
    let page = PageLoader::new().load(&server.url("/p.html"), &LoadOptions::default()).unwrap();
    let kinds: Vec<_> = page.errors.iter().map(|e| (e.kind, e.url.rsplit('/').next().unwrap().to_owned())).collect();
    assert!(kinds.contains(&(ResourceKind::Stylesheet, "missing.css".into())), "{kinds:?}");
    for name in ["gone.png", "junk.png"] {
        assert!(kinds.contains(&(ResourceKind::Image, name.into())), "{name}: {kinds:?}");
    }
    // SVG is a supported image format.
    assert!(!kinds.contains(&(ResourceKind::Image, "x.svg".into())), "{kinds:?}");
    assert_eq!(page.counts.images, 1);
    // The page still renders.
    let styles = style(&page, Viewport::default());
    assert!(styles.element_count() > 0);
}

#[test]
fn http_error_page_still_loads() {
    let server = Server::start(vec![]);
    let page = PageLoader::new().load(&server.url("/nothing"), &LoadOptions::default()).unwrap();
    assert_eq!(page.status, 404);
    assert!(page.errors.iter().any(|e| e.kind == ResourceKind::Document));
}

#[test]
fn limits_are_enforced() {
    let server = site();
    let opts = LoadOptions {
        max_resources: 2,
        ..LoadOptions::default()
    };
    let page = PageLoader::new().load(&server.url("/index.html"), &opts).unwrap();
    assert!(page.counts.resources_requested <= 2);
    assert!(page.errors.iter().any(|e| e.message.contains("resource limit")), "{:?}", page.errors);

    let server = site();
    let opts = LoadOptions {
        max_image_bytes: 10,
        ..LoadOptions::default()
    };
    let page = PageLoader::new().load(&server.url("/index.html"), &opts).unwrap();
    assert_eq!(page.counts.images, 0);
    assert!(page.errors.iter().filter(|e| e.kind == ResourceKind::Image).count() >= 3);

    let server = site();
    let opts = LoadOptions {
        total_byte_budget: 1,
        ..LoadOptions::default()
    };
    let page = PageLoader::new().load(&server.url("/index.html"), &opts).unwrap();
    assert_eq!(page.counts.images, 0);
}

#[test]
fn data_documents_and_relative_urls() {
    let url = "data:text/html,<title>d</title><img src=rel.png><img src=\"data:image/png;base64,iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR42mNkYPhfDwAChwGA60e6kgAAAABJRU5ErkJggg==\">";
    let page = PageLoader::new().load(url, &LoadOptions::default()).unwrap();
    assert_eq!(page.title().as_deref(), Some("d"));
    assert_eq!(page.counts.images, 1, "{:?}", page.errors);
    assert!(
        page.errors.iter().any(|e| e.message.contains("without a base")),
        "{:?}",
        page.errors
    );
}

#[test]
fn fatal_errors_are_values() {
    let loader = PageLoader::new();
    assert!(loader.load("", &LoadOptions::default()).is_err());
    assert!(loader.load("/definitely/not/here.html", &LoadOptions::default()).is_err());
    assert!(loader.load("http://127.0.0.1:1/", &LoadOptions::default()).is_err());
}

#[test]
fn binary_writes_png_and_stats() {
    let server = site();
    let dir = std::env::temp_dir().join(format!("leanium-shell-test-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let out = dir.join("out.png");
    let result = std::process::Command::new(env!("CARGO_BIN_EXE_leanium"))
        .args(["--headless", "--screenshot"])
        .arg(&out)
        .args(["--width", "800", "--height", "600", "--scale", "2", "--full-page", "--stats", "--timeout", "20"])
        .arg(server.url("/index.html"))
        .output()
        .unwrap();
    assert!(result.status.success(), "{}", String::from_utf8_lossy(&result.stderr));
    let stdout = String::from_utf8(result.stdout).unwrap();
    assert_eq!(stdout.trim().lines().count(), 1, "stats must be a single line: {stdout}");
    for key in [
        "\"time_ms\"", "\"fetch_document\"", "\"parse\"", "\"fetch_css\"", "\"style\"", "\"fetch_images\"",
        "\"layout\"", "\"paint\"", "\"encode\"", "\"nodes\"", "\"stylesheets\"", "\"images\":3",
        "\"distinct_styles\"", "\"bytes_downloaded\"", "\"memory_bytes\"", "\"peak_rss\"",
    ] {
        assert!(stdout.contains(key), "missing {key} in {stdout}");
    }
    assert!(stdout.starts_with('{') && stdout.trim_end().ends_with('}'));
    let bytes = std::fs::read(&out).unwrap();
    assert_eq!(&bytes[..8], b"\x89PNG\r\n\x1a\n");
    // IHDR: width 1600 (800 css px at scale 2).
    assert_eq!(u32::from_be_bytes(bytes[16..20].try_into().unwrap()), 1600);
    std::fs::remove_dir_all(&dir).ok();

    // A file path and a failing load.
    let html = dir.join("p.html");
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(&html, "<title>f</title><p>hi").unwrap();
    let shot = dir.join("f.png");
    let ok = std::process::Command::new(env!("CARGO_BIN_EXE_leanium"))
        .args(["--headless", "--screenshot"])
        .arg(&shot)
        .arg(&html)
        .status()
        .unwrap();
    assert!(ok.success());
    assert!(shot.exists());
    let bad = std::process::Command::new(env!("CARGO_BIN_EXE_leanium"))
        .args(["--headless", "--screenshot"])
        .arg(&shot)
        .arg(dir.join("missing.html"))
        .output()
        .unwrap();
    assert_eq!(bad.status.code(), Some(1));
    assert!(String::from_utf8_lossy(&bad.stderr).contains("cannot load"));
    let usage = std::process::Command::new(env!("CARGO_BIN_EXE_leanium")).output().unwrap();
    assert_eq!(usage.status.code(), Some(2));
    std::fs::remove_dir_all(&dir).ok();
}

#[test]
#[ignore = "needs the public internet"]
fn example_com() {
    let page = PageLoader::new().load("https://example.com/", &LoadOptions::default()).unwrap();
    assert_eq!(page.status, 200);
    assert_eq!(page.title().as_deref(), Some("Example Domain"));
}
