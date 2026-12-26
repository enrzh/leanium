//! Tabs that show a PDF file. Needs the program `leanium-decode`:
//! `cargo build -p lean_decode` first.
#![cfg(target_os = "macos")]

use std::io::{Read, Write};
use std::net::TcpListener;
use std::process::Command as Program;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use lean_net::{CancelHandle, Client, ClientConfig};
use lean_paint::{render, Color, Rect};
use lean_shell::session::{Arrived, Cancel, Command, Mods, MouseKind, Navigation, PageSession, Reply, SessionOptions, Update};
use lean_shell::Viewport;

/// One test kills the processes of all.
fn alone() -> MutexGuard<'static, ()> {
    static ALONE: Mutex<()> = Mutex::new(());
    ALONE.lock().unwrap_or_else(PoisonError::into_inner)
}

/// A file with a page of 300 x 200 points for each of these drawings.
fn pdf(pages: &[&str], trailer: &str) -> Vec<u8> {
    let kids: String = (0..pages.len()).map(|i| format!("{} 0 R ", 3 + 2 * i)).collect();
    let mut objects = vec!["<< /Type /Catalog /Pages 2 0 R >>".to_owned(), format!("<< /Type /Pages /Kids [{kids}] /Count {} >>", pages.len())];
    for (i, drawing) in pages.iter().enumerate() {
        objects.push(format!("<< /Type /Page /Parent 2 0 R /MediaBox [0 0 300 200] /Contents {} 0 R >>", 4 + 2 * i));
        objects.push(format!("<< /Length {} >>\nstream\n{drawing}\nendstream", drawing.len()));
    }
    let (mut out, mut places) = ("%PDF-1.4\n".to_owned(), String::new());
    for (i, object) in objects.iter().enumerate() {
        places += &format!("{:010} 00000 n \n", out.len());
        out += &format!("{} 0 obj\n{object}\nendobj\n", i + 1);
    }
    let (at, count) = (out.len(), objects.len() + 1);
    out += &format!("xref\n0 {count}\n0000000000 65535 f \n{places}trailer\n<< /Size {count} /Root 1 0 R {trailer}>>\nstartxref\n{at}\n%%EOF\n");
    out.into_bytes()
}

const RED: &str = "1 0 0 rg 0 0 300 200 re f";
const BLUE: &str = "0 0 1 rg 0 0 300 200 re f";

/// The files, by path, with a header.
fn file(path: &str) -> (&'static str, Vec<u8>) {
    match path {
        "/bill.pdf" => ("x-a: b", pdf(&[RED, BLUE], "")),
        // Its pages take long enough for somebody to end the process meanwhile.
        "/slow.pdf" => ("x-a: b", pdf(&[RED, BLUE].map(|c| format!("{c}\n").repeat(20_000)).each_ref().map(String::as_str), "")),
        // No policy of its own keeps the pages away.
        "/strict.pdf" => ("content-security-policy: default-src 'none'; style-src 'none'", pdf(&[RED, BLUE], "")),
        "/down.pdf" => ("content-disposition: attachment", pdf(&[RED], "")),
        "/locked.pdf" => {
            let bytes = |c: &str| format!("<{}>", c.repeat(32));
            let locked = format!("/Encrypt << /Filter /Standard /V 1 /R 2 /P -4 /O {} /U {} >> /ID [<01> <01>] ", bytes("41"), bytes("42"));
            ("x-a: b", pdf(&[RED], &locked))
        }
        _ => ("x-a: b", b"%PDF-1.4 bill".to_vec()),
    }
}

fn serve() -> String {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    std::thread::spawn(move || {
        for mut stream in listener.incoming().flatten() {
            let (mut got, mut chunk) = (Vec::new(), [0u8; 2048]);
            while !got.windows(4).any(|w| w == b"\r\n\r\n") {
                match stream.read(&mut chunk) {
                    Ok(n) if n > 0 => got.extend_from_slice(&chunk[..n]),
                    _ => break,
                }
            }
            let head = String::from_utf8_lossy(&got).into_owned();
            let (header, body) = file(head.split(' ').nth(1).unwrap_or(""));
            let _ = write!(stream, "HTTP/1.1 200 OK\r\ncontent-type: application/pdf\r\n{header}\r\ncontent-length: {}\r\nconnection: close\r\n\r\n", body.len());
            let _ = stream.write_all(&body);
        }
    });
    base
}

fn options() -> SessionOptions {
    let mut options = SessionOptions::default();
    options.load.viewport = Viewport { width: 600.0, height: 400.0, device_pixel_ratio: 1.0 };
    options
}

fn client() -> Arc<Client> {
    Arc::new(Client::new(ClientConfig::default()))
}

fn visit<R>(url: &str, f: impl FnOnce(&mut PageSession) -> R) -> R {
    let mut arrived = Arrived::fetch(&client(), &Navigation::to(url), options()).unwrap();
    let mut s = PageSession::open(&mut arrived, None, None, true, &Cancel::default()).unwrap();
    live(&mut s);
    let result = f(&mut s);
    s.close();
    result
}

fn live(s: &mut PageSession) -> Vec<Update> {
    let end = Instant::now() + Duration::from_millis(200);
    let mut updates = Vec::new();
    while Instant::now() < end {
        let now = Instant::now();
        if s.wake_at(now).is_some_and(|t| t <= now) {
            s.run(now);
        }
        s.refresh();
        updates.extend(s.take_updates());
        std::thread::sleep(Duration::from_millis(2));
    }
    updates
}

/// How many pixels of these colours the document has: red, blue, grey of a page
/// that is not there.
fn colors(s: &PageSession) -> [usize; 3] {
    let picture = s.paint(|layout, fonts, images| {
        let list = layout.display_list(fonts, Rect::new(0.0, 0.0, 600.0, 1000.0));
        render(&list, images, fonts, 600, 1000, 1.0, Color::WHITE).unwrap()
    });
    let picture = picture.unwrap();
    let count = |color: [u8; 4]| picture.data().as_chunks::<4>().0.iter().filter(|p| **p == color).count();
    [count([255, 0, 0, 255]), count([0, 0, 255, 255]), count([0xc8, 0xc8, 0xc8, 0xff])]
}

/// Bytes of the file that a click on the link gives.
fn saved(s: &mut PageSession) -> Option<(String, String, Vec<u8>)> {
    for kind in [MouseKind::Move, MouseKind::Down(1), MouseKind::Up(1)] {
        s.command(Command::Mouse { kind, point: (565.0, 20.0), mods: Mods::default() }, Instant::now());
    }
    taken(live(s))
}

fn taken(updates: Vec<Update>) -> Option<(String, String, Vec<u8>)> {
    updates.into_iter().find_map(|u| match u {
        Update::Save(lean_shell::download::Save::Take(offer)) => offer.take()?.into_bytes(1 << 20),
        _ => None,
    })
}

#[test]
fn pages_are_shown_and_the_file_can_be_saved() {
    let _alone = alone();
    let base = serve();
    for name in ["bill.pdf", "strict.pdf"] {
        visit(&format!("{base}/{name}"), |s| {
            assert_eq!(s.title(), name);
            // 400 x 267 CSS pixels each.
            let [red, blue, grey] = colors(s);
            assert!(red > 100_000 && blue > 100_000 && grey == 0, "{name}: {red} {blue} {grey}");
            let good = Some((name.to_owned(), "application/pdf".to_owned(), pdf(&[RED, BLUE], "")));
            assert_eq!(saved(s), good);
            s.command(Command::Print, Instant::now());
            assert_eq!(taken(live(s)), good, "printing gives the same file");
        });
    }
}

#[test]
fn what_cannot_be_shown_can_be_saved() {
    let _alone = alone();
    let base = serve();
    for path in ["/locked.pdf", "/bad.pdf"] {
        visit(&format!("{base}{path}"), |s| {
            assert_eq!(colors(s), [0; 3]);
            assert_eq!(saved(s).map(|f| f.2), Some(file(path).1), "{path}");
        });
    }
}

#[test]
fn an_attachment_is_a_file() {
    let to = Navigation::to(format!("{}/down.pdf", serve()));
    assert!(matches!(Arrived::ask(&client(), &to, options(), CancelHandle::new()), Ok(Reply::File(_))));
}

#[test]
fn a_file_on_the_disk() {
    let _alone = alone();
    let path = std::env::temp_dir().join(format!("lean_shell-papers-{}.pdf", std::process::id()));
    std::fs::write(&path, pdf(&[BLUE], "")).unwrap();
    visit(&format!("file://{}", path.display()), |s| assert!(colors(s)[1] > 100_000));
    std::fs::remove_file(&path).unwrap();
}

#[test]
fn a_process_that_dies_leaves_the_document_and_a_line_about_it() {
    let _alone = alone();
    visit(&format!("{}/slow.pdf", serve()), |s| {
        let height = |s: &PageSession| s.paint(|layout, _, _| layout.content_size().height).unwrap();
        let before = height(s);
        let over = Arc::new(AtomicBool::new(false));
        let theirs = over.clone();
        let hunter = std::thread::spawn(move || {
            let own = std::process::id().to_string();
            while !theirs.load(Ordering::Acquire) {
                let _ = Program::new("/usr/bin/pkill").args(["-9", "-P", &own, "-f", "leanium-decode papers"]).status();
            }
        });
        std::thread::sleep(Duration::from_millis(100));
        let [red, blue, grey] = colors(s);
        over.store(true, Ordering::Release);
        hunter.join().unwrap();
        assert!(red == 0 && blue == 0 && grey > 200_000, "{red} {blue} {grey}");
        live(s);
        assert!(height(s) > before, "the line is there");
        assert_eq!(saved(s).map(|f| f.2), Some(file("/slow.pdf").1));
    });
}
