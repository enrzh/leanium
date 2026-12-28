//! `print()` ends in a file, so a sandbox without `allow-downloads` forbids it.

use std::io::{Read, Write};
use std::net::TcpListener;
use std::sync::Arc;
use std::time::{Duration, Instant};

use lean_net::Client;
use lean_shell::session::{
    Arrived, Cancel, Command, Mods, MouseKind, Navigation, PageSession, SessionOptions, Update,
};
use lean_shell::Viewport;

/// Whether a click that calls `print()` offers a file, on a page under `policy`.
fn saves(policy: &'static str) -> bool {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    std::thread::spawn(move || {
        for mut stream in listener.incoming().flatten() {
            let mut request = [0; 4096];
            let _ = stream.read(&mut request);
            let body = "<!doctype html><body style='margin:0;height:300px' onclick='print()'>x";
            let _ = write!(
                stream,
                "HTTP/1.1 200 OK\r\ncontent-type: text/html\r\ncontent-security-policy: {policy}\r\n\
                 content-length: {}\r\nconnection: close\r\n\r\n{body}",
                body.len()
            );
        }
    });
    let client = Arc::new(Client::new(Default::default()));
    let mut options = SessionOptions::default();
    options.load.viewport = Viewport {
        width: 600.0,
        height: 400.0,
        device_pixel_ratio: 1.0,
    };
    let to = Navigation::to(format!("http://{addr}/"));
    let mut arrived = Arrived::fetch(&client, &to, options).unwrap();
    let mut page = PageSession::open(&mut arrived, None, None, true, &Cancel::default()).unwrap();
    page.refresh();
    let mut updates: Vec<Update> = Vec::new();
    for kind in [MouseKind::Move, MouseKind::Down(0), MouseKind::Up(0)] {
        let mouse = Command::Mouse {
            kind,
            point: (50.0, 50.0),
            mods: Mods::default(),
        };
        page.command(mouse, Instant::now());
    }
    let end = Instant::now() + Duration::from_millis(500);
    while Instant::now() < end {
        if page
            .wake_at(Instant::now())
            .is_some_and(|t| t <= Instant::now())
        {
            page.run(Instant::now());
        }
        page.animate();
        page.refresh();
        updates.extend(page.take_updates());
        std::thread::sleep(Duration::from_millis(5));
    }
    page.close();
    updates.iter().any(|u| matches!(u, Update::Save(_)))
}

#[test]
fn print_in_a_sandbox_needs_allow_downloads() {
    assert!(saves("sandbox allow-scripts allow-modals allow-downloads"));
    assert!(!saves("sandbox allow-scripts allow-modals"));
}

#[test]
fn print_65_sheets_at_two_window_widths() {
    // At 96px printable width the print rule gives each block one full sheet.
    // The last one is shorter and has a border to distinguish it from a blank.
    let html = format!(
        "<!doctype html><style>@page {{ size:128px 160px; margin:16px }}
         body {{ margin:0 }} @media print and (width:96px) {{
         div {{ height:128px }} div:last-child {{ height:63px; border-top:1px solid }}
         }}</style>{}",
        "<div></div>".repeat(65)
    );
    let print = |width| print_html(&html, width);
    let pdf = print(320.);
    assert!(pdf == print(1400.));
    let text = String::from_utf8_lossy(&pdf);
    assert!(text.contains("/Count 65 "));
    assert_eq!(text.matches("/MediaBox [0 0 96 120]").count(), 65);
    assert!(!text.contains("/Subtype /Image"));
    assert_eq!(text.matches("0 0 96 128 re W n").count(), 64);
    assert_eq!(text.matches("0 0 96 64 re W n").count(), 1);
}

fn print_html(html: &str, width: f32) -> Vec<u8> {
    let data: String = html.bytes().map(|b| format!("%{b:02x}")).collect();
    let client = Arc::new(Client::new(Default::default()));

    let mut options = SessionOptions::default();
    options.load.viewport = Viewport {
        width,
        height: 400.,
        device_pixel_ratio: 1.,
    };
    let to = Navigation::to(format!("data:text/html;charset=utf-8,{data}"));
    let mut arrived = Arrived::fetch(&client, &to, options).unwrap();
    let mut page = PageSession::open(&mut arrived, None, None, true, &Cancel::default()).unwrap();
    page.refresh();
    page.command(Command::Print { keep: true }, Instant::now());
    assert_eq!(page.paint(|l, _, _| l.viewport().width), Some(width));
    let bytes = page
        .take_updates()
        .into_iter()
        .find_map(|u| match u {
            Update::Save(lean_shell::download::Save::Take(offer)) => {
                Some(offer.take()?.into_bytes(1 << 20)?.2)
            }
            _ => None,
        })
        .unwrap();
    page.close();
    bytes
}

#[cfg(target_os = "macos")]
#[test]
fn print_reader_finds_text_and_link() {
    let bytes=print_html("<!doctype html><html lang='de'><title>Buch</title><body><a href='https://example.org/book'>Leanium</a></body></html>",600.);
    let doc = String::from_utf8_lossy(&bytes);
    assert!(doc.contains("/Title <FEFF0042007500630068>") && doc.contains("/Lang (de)"));
    assert!(doc.contains("/ToUnicode") && !doc.contains("/Subtype /Image"));
    let print = lean_shell::prints::Prints::open(bytes.clone()).unwrap();
    assert_eq!(print.sizes().len(), 1);
    let pixels = print.draw(0, (595, 842)).unwrap();
    assert!(pixels.chunks_exact(4).any(|p| p[3] > 128 && p[0] < 128));
    let paper = lean_decode::papers::Paper::open(bytes.into()).unwrap();
    let words = paper.words(0).unwrap();
    assert!(words.text.contains("Leanium"), "{:?}", words.text);
    assert_eq!(words.links.len(), 1);
}

#[test]
fn print_links_require_visible_uncovered_text() {
    let bytes = print_html("<!doctype html><style>body{margin:0}a{display:block}</style>
        <a href='https://example.org/a'>visible</a>
        <a href='https://example.org/b' style='opacity:0'>transparent</a>
        <a href='https://example.org/c' style='visibility:hidden'>hidden</a>
        <div style='overflow:hidden;height:1px'><div style='padding-top:20px'><a href='https://example.org/d'>clipped</a></div></div>
        <div style='position:relative'><a href='https://example.org/e'>covered</a>
        <span style='position:absolute;top:0;left:0'>overlapping text</span></div>",600.);
    let doc = String::from_utf8_lossy(&bytes);
    assert_eq!(doc.matches("/Subtype /Link").count(), 1);
    assert!(doc.contains("/URI <68747470733A2F2F6578616D706C652E6F72672F61>"));
}
