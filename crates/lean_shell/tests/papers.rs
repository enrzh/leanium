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
use lean_shell::session::{Arrived, Cancel, Command, Key, Mods, MouseKind, Navigation, PageSession, Reply, SessionOptions, Update};
use lean_shell::Viewport;

/// One test kills the processes of all.
fn alone() -> MutexGuard<'static, ()> {
    static ALONE: Mutex<()> = Mutex::new(());
    ALONE.lock().unwrap_or_else(PoisonError::into_inner)
}

const FONT: &str = "/Resources << /Font << /F << /Type /Font /Subtype /Type1 /BaseFont /Helvetica >> >> >>";

/// A file with a page of 300 x 200 points for each of these drawings.
fn pdf(pages: &[&str], trailer: &str) -> Vec<u8> {
    let kids: String = (0..pages.len()).map(|i| format!("{} 0 R ", 3 + 2 * i)).collect();
    let mut objects = vec!["<< /Type /Catalog /Pages 2 0 R >>".to_owned(), format!("<< /Type /Pages /Kids [{kids}] /Count {} >>", pages.len())];
    for (i, drawing) in pages.iter().enumerate() {
        // A comment at the start of a drawing has more entries for its page.
        let more = drawing.strip_prefix('%').and_then(|d| d.lines().next()).unwrap_or("");
        objects.push(format!("<< /Type /Page /Parent 2 0 R /MediaBox [0 0 300 200] /Contents {} 0 R {FONT} {more} >>", 4 + 2 * i));
        objects.push(format!("<< /Length {} >>\nstream\n{drawing}\nendstream", drawing.len()));
    }
    objects_pdf(objects, trailer)
}

fn objects_pdf(objects: Vec<String>, trailer: &str) -> Vec<u8> {
    let (mut out, mut places) = ("%PDF-1.4\n".to_owned(), String::new());
    for (i, object) in objects.iter().enumerate() {
        places += &format!("{:010} 00000 n \n", out.len());
        out += &format!("{} 0 obj\n{object}\nendobj\n", i + 1);
    }
    let (at, count) = (out.len(), objects.len() + 1);
    out += &format!("xref\n0 {count}\n0000000000 65535 f \n{places}trailer\n<< /Size {count} /Root 1 0 R {trailer}>>\nstartxref\n{at}\n%%EOF\n");
    out.into_bytes()
}

/// Words that go on in the next line and on the next page.
const ENDS: &str = "BT /F 24 Tf 20 150 Td (A long exam-) Tj 0 -30 Td (ple of the first) Tj ET";
const GOES_ON: &str = "BT /F 24 Tf 20 150 Td (page ends here) Tj ET";
const RED: &str = "1 0 0 rg 0 0 300 200 re f";
const BLUE: &str = "0 0 1 rg 0 0 300 200 re f";
/// A text, below it a link to the second page, to the web, and one with a script.
const TEXT: &str = "%/Annots [<< /Type /Annot /Subtype /Link /Rect [20 20 80 50] /Dest [5 0 R /Fit] >> \
    << /Type /Annot /Subtype /Link /Rect [100 20 160 50] /A << /S /URI /URI (http://127.0.0.1:1/there) >> >> \
    << /Type /Annot /Subtype /Link /Rect [180 20 240 50] /A << /S /URI /URI (javascript:alert\\(1\\)) >> >> \
    << /Type /Annot /Subtype /Link /Rect [20 60 80 90] /Dest [5 0 R /XYZ 0 100 0] >> \
    << /Type /Annot /Subtype /Link /Rect [100 60 160 90] /A << /S /URI /URI (mailto:a@b.test) >> >>]
BT /F 24 Tf 20 150 Td (Hello wide world) Tj ET";
const MORE: &str = "BT /F 24 Tf 20 150 Td (A World of text) Tj ET";

/// The files, by path, with a header.
fn file(path: &str) -> (&'static str, Vec<u8>) {
    match path {
        "/form.pdf" => ("x-a: b", objects_pdf(vec![
            "<< /Type /Catalog /Pages 2 0 R /AcroForm << /Fields [4 0 R 5 0 R 6 0 R] >> >>".into(),
            "<< /Type /Pages /Count 1 /Kids [3 0 R] >>".into(),
            "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 300 200] /Annots [4 0 R 5 0 R 6 0 R] >>".into(),
            "<< /Subtype /Widget /T (one) /FT /Tx /Rect [20 110 280 190] /MaxLen 3 >>".into(),
            "<< /Subtype /Widget /T (fixed) /FT /Tx /Ff 1 /Rect [20 70 280 100] /V (fixed) >>".into(),
            "<< /Subtype /Widget /T (two) /FT /Tx /Rect [20 10 280 60] >>".into(),
        ], "")),
        "/strict-form.pdf" => ("content-security-policy: default-src 'none'", file("/form.pdf").1),
        "/text.pdf" => ("x-a: b", pdf(&[TEXT, MORE], "")),
        "/lines.pdf" => ("x-a: b", pdf(&[ENDS, GOES_ON, GOES_ON], "")),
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
            s.command(Command::Print { keep: true }, Instant::now());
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

/// The file with text, in a window in which all of it is seen.
fn read(path: &str, f: impl FnOnce(&mut PageSession)) {
    let mut options = options();
    options.load.viewport.height = 1000.0;
    let to = Navigation::to(format!("{}{path}", serve()));
    let mut arrived = Arrived::fetch(&client(), &to, options).unwrap();
    let mut s = PageSession::open(&mut arrived, None, None, true, &Cancel::default()).unwrap();
    live(&mut s);
    f(&mut s);
    s.close();
}

/// Lives on until `f` finds what it looks for in an update.
fn until<R>(s: &mut PageSession, what: &str, f: impl Fn(&Update) -> Option<R>) -> R {
    let start = Instant::now();
    loop {
        if let Some(found) = live(s).iter().find_map(&f) {
            return found;
        }
        assert!(start.elapsed() < Duration::from_secs(20), "waiting for: {what}");
    }
}

fn mouse(s: &mut PageSession, kind: MouseKind, point: (f32, f32)) {
    s.command(Command::Mouse { kind, point, mods: Mods::default() }, Instant::now());
}

/// Searches, and waits until all pages are.
fn finds(s: &mut PageSession, what: &str) -> usize {
    s.command(Command::Find(what.into()), Instant::now());
    until(s, what, |u| match u {
        Update::Found(found) if !found.more => Some(found.count),
        _ => None,
    })
}

/// The marks of the matches, once there are so many.
fn marks(s: &mut PageSession, count: usize) -> (Vec<Rect>, Vec<Rect>) {
    let start = Instant::now();
    loop {
        let overlay = s.overlay();
        if overlay.found.len() + overlay.found_now.len() == count {
            return (overlay.found, overlay.found_now);
        }
        assert!(start.elapsed() < Duration::from_secs(20), "waiting for marks");
        live(s);
    }
}

fn copied(s: &mut PageSession) -> String {
    let mods = Mods { meta: cfg!(target_os = "macos"), ctrl: !cfg!(target_os = "macos"), ..Mods::default() };
    s.command(Command::Key { key: Key::Text("c".into()), mods, down: true, paste: None }, Instant::now());
    until(s, "the copy", |u| match u {
        Update::Clipboard(text) => Some(text.clone()),
        _ => None,
    })
}

#[test]
fn text_is_found_selected_and_copied() {
    let _alone = alone();
    read("/text.pdf", |s| {
        assert_eq!(finds(s, "world"), 2);
        assert_eq!(marks(s, 2).0.len(), 2);
        assert_eq!(finds(s, "nowhere"), 0);
        assert_eq!(finds(s, "HELLO"), 1);
        let hello = marks(s, 1).0[0];
        // 67 wide at 24 points, of which 72 are 96 CSS pixels.
        assert!((70.0..85.0).contains(&hello.width) && (30.0..34.0).contains(&hello.height), "{hello:?}");
        s.command(Command::FindNext { back: false }, Instant::now());
        let at = until(s, "a step", |u| match u {
            Update::Found(found) => Some(found.at),
            _ => None,
        });
        assert_eq!(at, Some(0));
        let (others, now) = marks(s, 1);
        assert_eq!((others.len(), now), (0, vec![hello]));
        s.command(Command::Find(String::new()), Instant::now());
        live(s);
        assert!(s.overlay().found_now.is_empty());

        let (y, end) = (hello.y + hello.height / 2.0, hello.right() - 1.0);
        mouse(s, MouseKind::Move, (hello.x + 1.0, y));
        mouse(s, MouseKind::Down(0), (hello.x + 1.0, y));
        mouse(s, MouseKind::Move, (end, y));
        mouse(s, MouseKind::Up(0), (end, y));
        live(s);
        let chosen = s.overlay().selection;
        assert!(chosen.len() == 1 && (chosen[0].width - hello.width).abs() < 1.0, "{chosen:?}");
        assert_eq!(copied(s), "Hello");
        // On to the second page, from beside what is selected: that would be dragged.
        mouse(s, MouseKind::Down(0), (hello.right() + 1.0, y));
        mouse(s, MouseKind::Move, (end, y + 400.0));
        mouse(s, MouseKind::Up(0), (end, y + 400.0));
        let text = copied(s);
        assert!(text.starts_with(" wide world\nA W"), "{text:?}");
        // A click ends it.
        std::thread::sleep(Duration::from_millis(600));
        mouse(s, MouseKind::Down(0), (hello.x, y));
        mouse(s, MouseKind::Up(0), (hello.x, y));
        assert!(s.overlay().selection.is_empty());
    });
}

#[test]
fn links_lead_to_pages_and_to_the_web() {
    let _alone = alone();
    read("/text.pdf", |s| {
        assert_eq!(finds(s, "hello"), 1);
        let hello = marks(s, 1).0[0];
        s.command(Command::Find(String::new()), Instant::now());
        // The text is 20 from the left and up to 168.5 from below, in points.
        let place = |x: f32, y: f32| (hello.x + (x - 20.0) * 96.0 / 72.0, hello.y + (168.5 - y) * 96.0 / 72.0);
        let link = |s: &mut PageSession, x: f32| {
            mouse(s, MouseKind::Move, place(x, 35.0));
            mouse(s, MouseKind::Move, place(x + 1.0, 35.0));
            let updates = live(s);
            updates.into_iter().rev().find_map(|u| match u {
                Update::Hover { link, .. } => Some(link),
                _ => None,
            })
        };
        assert!(link(s, 40.0).flatten().is_some_and(|l| l.ends_with("/text.pdf#page=2")));
        mouse(s, MouseKind::Down(0), place(41.0, 35.0));
        mouse(s, MouseKind::Up(0), place(41.0, 35.0));
        let url = until(s, "the second page", |u| match u {
            Update::SameDocument { url, .. } => Some(url.clone()),
            _ => None,
        });
        assert!(url.ends_with("#page=2"));
        // No script is offered, and a click does nothing.
        assert_eq!(link(s, 200.0), Some(None));
        mouse(s, MouseKind::Down(0), place(201.0, 35.0));
        mouse(s, MouseKind::Up(0), place(201.0, 35.0));
        assert!(!live(s).iter().any(|u| matches!(u, Update::Navigate { .. } | Update::SameDocument { .. })));
        assert_eq!(link(s, 120.0).flatten().as_deref(), Some("http://127.0.0.1:1/there"));
        mouse(s, MouseKind::Down(0), place(121.0, 35.0));
        mouse(s, MouseKind::Up(0), place(121.0, 35.0));
        let to = until(s, "the link", |u| match u {
            Update::Navigate { to, new_tab, .. } => Some((to.url.clone(), *new_tab, to.initiator.is_some())),
            _ => None,
        });
        assert_eq!(to, ("http://127.0.0.1:1/there".into(), false, true));
    });
}

#[test]
fn a_link_leads_to_a_place_on_a_page_and_mail_to_nowhere() {
    let _alone = alone();
    let base = serve();
    read("/text.pdf", |s| {
        assert_eq!(finds(s, "hello"), 1);
        let hello = marks(s, 1).0[0];
        s.command(Command::Find(String::new()), Instant::now());
        let place = |x: f32, y: f32| (hello.x + (x - 20.0) * 96.0 / 72.0, hello.y + (168.5 - y) * 96.0 / 72.0);
        let click = |s: &mut PageSession, at: (f32, f32)| {
            [MouseKind::Move, MouseKind::Down(0), MouseKind::Up(0)].into_iter().for_each(|kind| mouse(s, kind, at));
        };
        click(s, place(40.0, 75.0));
        let url = until(s, "the place", |u| match u {
            Update::SameDocument { url, .. } => Some(url.clone()),
            _ => None,
        });
        assert!(url.ends_with("#page=2&down=32768"), "{url}");
        // As on any other page.
        click(s, place(120.0, 75.0));
        assert!(!live(s).iter().any(|u| matches!(u, Update::Navigate { .. } | Update::SameDocument { .. })));
    });
    // The middle of the second page, also for a new document. Others are pages that there are not.
    let place = |fragment: &str| visit(&format!("{base}/text.pdf#{fragment}"), |s| s.anchor());
    let (first, second) = (place("page=1&down=0").unwrap(), place("page=2&down=0").unwrap());
    assert!(second > first + 266.0);
    assert!((place("page=2&down=32768").unwrap() - second - 133.3).abs() < 1.0);
    for bad in ["page=0&down=1", "page=9&down=1", "page=2&down=70000", "page=2&down=-1", "page=&down="] {
        assert_eq!(place(bad), None, "{bad}");
    }
}

#[test]
fn matches_go_over_ends_and_all_can_be_selected() {
    let _alone = alone();
    read("/lines.pdf", |s| {
        assert_eq!(finds(s, "long example of"), 1);
        assert_eq!(marks(s, 2).0.len(), 2);
        assert_eq!(finds(s, "first page"), 1);
        let (parts, _) = marks(s, 2);
        assert!(parts[1].y > parts[0].y + 200.0, "{parts:?}");
        assert_eq!(finds(s, "page"), 2);
        assert_eq!(finds(s, "here page ends"), 1);
        s.command(Command::Find(String::new()), Instant::now());
        let mods = Mods { meta: cfg!(target_os = "macos"), ctrl: !cfg!(target_os = "macos"), ..Mods::default() };
        s.command(Command::Key { key: Key::Text("a".into()), mods, down: true, paste: None }, Instant::now());
        // The words of a page are read when they are to be seen.
        let start = Instant::now();
        while s.overlay().selection.len() < 4 {
            assert!(start.elapsed() < Duration::from_secs(20), "{:?}", s.overlay().selection);
            live(s);
        }
        let text = copied(s);
        assert!(text.starts_with("A long") && text.matches("page ends here").count() == 2, "{text:?}");
    });
}

/// The document moves on while the pointer rests below the window.
#[test]
fn selecting_scrolls_the_file() {
    let _alone = alone();
    visit(&format!("{}/lines.pdf", serve()), |s| {
        let most = s.paint(|layout, _, _| layout.content_size().height).unwrap() - 400.0;
        assert!(most > 100.0);
        assert_eq!(finds(s, "long"), 1);
        let long = marks(s, 1).0[0];
        s.command(Command::Find(String::new()), Instant::now());
        let at = (long.x + 1.0, long.y + long.height / 2.0);
        for (kind, at) in [(MouseKind::Move, at), (MouseKind::Down(0), at), (MouseKind::Move, (300.0, 500.0))] {
            mouse(s, kind, at);
        }
        let start = Instant::now();
        while s.scroll().1 < most - 1.0 {
            live(s);
            assert!(start.elapsed() < Duration::from_secs(20), "{:?}", s.scroll());
        }
        mouse(s, MouseKind::Up(0), (300.0, 500.0));
        let text = copied(s);
        assert!(text.starts_with("long") && text.contains("page ends"), "{text:?}");
    });
}

#[test]
fn press_tab_type_and_print_a_filled_copy() {
    let _guard = alone();
    visit(&format!("{}/form.pdf", serve()), |s| {
        for kind in [MouseKind::Move, MouseKind::Down(0), MouseKind::Up(0)] {
            mouse(s, kind, (300.0, 150.0));
        }
        for key in [Key::Text("abc".into()), Key::Text("Z".into()), Key::Tab, Key::Text("D".into())] {
            s.command(Command::Key { key, mods: Mods::default(), down: true, paste: None }, Instant::now());
        }
        s.command(Command::Print { keep: true }, Instant::now());
        let (name, _, printed) = taken(live(s)).unwrap();
        assert_eq!(name, "form-filled.pdf");
        let original = file("/form.pdf").1;
        let revision = String::from_utf8_lossy(printed.strip_prefix(original.as_slice()).unwrap());
        assert!(revision.contains("/V <FEFF006100620063>"));
        assert!(revision.contains("/V <FEFF0044>"));
        let (name, _, copy) = saved(s).unwrap();
        assert!(name == "form-filled.pdf" && copy.starts_with(&original));
    });
}

#[test]
fn the_browser_asks_before_values_are_lost() {
    let _guard = alone();
    // Its policy forbids styles, but not those of the browser.
    visit(&format!("{}/strict-form.pdf", serve()), |s| {
        for kind in [MouseKind::Move, MouseKind::Down(0), MouseKind::Up(0)] {
            mouse(s, kind, (300.0, 150.0));
        }
        let unload = |all: Vec<Update>| all.into_iter().filter_map(|u| if let Update::Listens(l) = u { Some(l.unload) } else { None }).last();
        assert_ne!(unload(live(s)), Some(true));
        s.command(Command::Key { key: Key::Text("a".into()), mods: Mods::default(), down: true, paste: None }, Instant::now());
        assert_eq!(unload(live(s)), Some(true));
        s.command(Command::Print { keep: true }, Instant::now());
        let printed = taken(live(s)).unwrap().2;
        assert!(String::from_utf8_lossy(&printed).contains("/V <FEFF0061>"));
    });
}
