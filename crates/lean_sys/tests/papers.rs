//! PDF files that are made here.
#![cfg(target_os = "macos")]

use lean_sys::papers::{Cut, Face, Goal, Paper, Refused};

/// A file with these objects, counted from 1. The first is the catalogue.
fn file(objects: &[String], trailer: &str) -> Vec<u8> {
    let mut out = "%PDF-1.4\n".to_owned();
    let mut places = String::new();
    for (i, object) in objects.iter().enumerate() {
        places += &format!("{:010} 00000 n \n", out.len());
        out += &format!("{} 0 obj\n{object}\nendobj\n", i + 1);
    }
    let (at, count) = (out.len(), objects.len() + 1);
    out += &format!("xref\n0 {count}\n0000000000 65535 f \n{places}trailer\n<< /Size {count} /Root 1 0 R {trailer}>>\nstartxref\n{at}\n%%EOF\n");
    out.into_bytes()
}

/// One page with these entries, on which this is drawn.
fn page(entries: &str, drawing: &str, trailer: &str) -> Vec<u8> {
    let objects = [
        "<< /Type /Catalog /Pages 2 0 R >>".to_owned(),
        "<< /Type /Pages /Kids [3 0 R] /Count 1 >>".to_owned(),
        format!("<< /Type /Page /Parent 2 0 R {entries} /Contents 4 0 R /Resources << /Font << /F << /Type /Font /Subtype /Type1 /BaseFont /Helvetica >> >> >> >>"),
        format!("<< /Length {} >>\nstream\n{drawing}\nendstream", drawing.len()),
    ];
    file(&objects, trailer)
}

/// Red at the lower left, blue above it, green at the upper right.
const CORNERS: &str = "1 0 0 rg 0 0 150 100 re f 0 0 1 rg 0 100 150 100 re f 0 1 0 rg 150 100 150 100 re f";
const RED: [u8; 4] = [255, 0, 0, 255];
const GREEN: [u8; 4] = [0, 255, 0, 255];
const BLUE: [u8; 4] = [0, 0, 255, 255];
const WHITE: [u8; 4] = [255; 4];

fn at(pixels: &[u8], width: u32, x: u32, y: u32) -> [u8; 4] {
    let i = ((y * width + x) * 4) as usize;
    pixels[i..i + 4].try_into().unwrap()
}

#[test]
fn a_page_is_seen_as_it_is_turned() {
    for (turn, size, [a, b, c, d]) in [
        (0, (300, 200), [BLUE, GREEN, RED, WHITE]),
        (90, (200, 300), [RED, BLUE, WHITE, GREEN]),
        (180, (300, 200), [WHITE, RED, GREEN, BLUE]),
        (-90, (200, 300), [GREEN, WHITE, BLUE, RED]),
    ] {
        let paper = Paper::open(&page(&format!("/MediaBox [0 0 300 200] /Rotate {turn}"), CORNERS, "")).unwrap();
        assert_eq!((paper.count(), paper.size(0), paper.size(1)), (1, Some((size.0 as f32, size.1 as f32)), None));
        let all = Cut { page: (size.0 as f32, size.1 as f32), corner: (0.0, 0.0), size };
        let p = paper.draw(0, &all).unwrap();
        let (w, right, low) = (size.0, size.0 - 3, size.1 - 3);
        assert_eq!([at(&p, w, 2, 2), at(&p, w, right, 2), at(&p, w, 2, low), at(&p, w, right, low)], [a, b, c, d], "{turn}");
    }
}

#[test]
fn a_piece_of_a_large_page() {
    // What is seen begins at 100, 100, and is turned.
    let drawing = "1 0 0 rg 0 0 250 200 re f 0 0 1 rg 0 200 250 700 re f 0 1 0 rg 250 200 900 700 re f";
    let paper = Paper::open(&page("/MediaBox [0 0 900 800] /CropBox [100 100 400 300] /Rotate 90", drawing, "")).unwrap();
    assert_eq!(paper.size(0), Some((200.0, 300.0)));
    let cut = Cut { page: (1000.0, 1500.0), corner: (-300.0, -600.0), size: (710, 910) };
    let p = paper.draw(0, &cut).unwrap();
    let at = |x, y| at(&p, 710, x, y);
    assert_eq!([at(2, 2), at(697, 2), at(2, 897), at(697, 897)], [RED, BLUE, WHITE, GREEN]);
    assert_eq!((at(705, 5), at(5, 905)), ([0; 4], [0; 4]), "outside of the page");
}

#[test]
fn text_without_a_font_of_its_own() {
    let paper = Paper::open(&page("/MediaBox [0 0 300 200]", "BT /F 60 Tf 20 50 Td (Hello) Tj ET", "")).unwrap();
    let p = paper.draw(0, &Cut { page: (300.0, 200.0), corner: (0.0, 0.0), size: (300, 200) }).unwrap();
    assert!(p.as_chunks::<4>().0.iter().filter(|c| c[0] < 100).count() > 500);
}

#[test]
fn what_is_not_opened() {
    let bytes = |c: &str| format!("<{}>", c.repeat(32));
    let locked = format!("/Encrypt << /Filter /Standard /V 1 /R 2 /P -4 /O {} /U {} >> /ID [<01> <01>] ", bytes("41"), bytes("42"));
    assert_eq!(Paper::open(&page("/MediaBox [0 0 300 200]", CORNERS, &locked)).err(), Some(Refused::Locked));
    for data in [&b""[..], b"%PDF-1.4 bill", b"<html>"] {
        assert_eq!(Paper::open(data).err(), Some(Refused::Damaged));
    }
    // A page without a size.
    let flat = Paper::open(&page("/MediaBox [0 0 0 0]", CORNERS, "")).unwrap();
    assert_eq!(flat.size(0), None);
    let good = Paper::open(&page("/MediaBox [0 0 300 200]", CORNERS, "")).unwrap();
    for cut in [
        Cut { page: (f32::NAN, 10.0), corner: (0.0, 0.0), size: (10, 10) },
        Cut { page: (10.0, 10.0), corner: (f32::INFINITY, 0.0), size: (10, 10) },
        Cut { page: (10.0, 10.0), corner: (0.0, 0.0), size: (0, 10) },
    ] {
        assert!(good.draw(0, &cut).is_none(), "{cut:?}");
    }
}

fn near(a: [f32; 4], b: [f32; 4]) -> bool {
    a.iter().zip(b).all(|(a, b)| (a - b).abs() < 0.02)
}

/// Two lines of Helvetica, in points from the lower left.
const LINES: &str = "BT /F 24 Tf 20 150 Td (Hello wide) Tj 0 -40 Td (world) Tj ET";

#[test]
fn text_and_where_it_is() {
    // The first character is 17 wide and at 20, 150; its line is 24 high.
    for (turn, first) in [
        (0, [0.067, 0.158, 0.125, 0.278]),
        (90, [0.722, 0.067, 0.842, 0.125]),
        (180, [0.875, 0.722, 0.933, 0.842]),
        (270, [0.158, 0.875, 0.278, 0.933]),
    ] {
        let paper = Paper::open(&page(&format!("/MediaBox [0 0 300 200] /Rotate {turn}"), LINES, "")).unwrap();
        let words = paper.words(0).unwrap();
        assert_eq!(words.text, "Hello wide\nworld");
        assert_eq!(words.boxes.len(), words.text.chars().count());
        assert!(near(words.boxes[0], first), "{turn}: {:?}", words.boxes[0]);
        assert!(words.links.is_empty() && paper.words(1).is_none());
    }
}

#[test]
fn only_the_text_in_sight() {
    let drawing = "BT /F 24 Tf 120 250 Td (in) Tj ET BT /F 24 Tf 600 600 Td (out) Tj ET";
    let paper = Paper::open(&page("/MediaBox [0 0 900 800] /CropBox [100 100 400 300]", drawing, "")).unwrap();
    let words = paper.words(0).unwrap();
    assert_eq!(words.text.trim_end(), "in");
    // 20 of 300 from the left, and up to 270 of 100 to 300.
    assert!((words.boxes[0][0] - 0.067).abs() < 0.01 && (words.boxes[0][1] - 0.158).abs() < 0.02, "{:?}", words.boxes[0]);
}

#[test]
fn links_to_the_web_and_to_pages() {
    let link = |x: u32, what: &str| format!("<< /Type /Annot /Subtype /Link /Rect [{x} 100 {} 120] {what} >>", x + 10);
    let action = |x: u32, what: &str| link(x, &format!("/A << {what} >>"));
    let links = [
        action(0, "/S /URI /URI (https://a.test/b?c=d)"),
        link(10, "/Dest [5 0 R /Fit]"),
        action(20, "/S /GoTo /D [3 0 R /XYZ 0 100 null]"),
        // Nothing else leads anywhere.
        action(30, "/S /URI /URI (javascript:alert\\(1\\))"),
        action(40, "/S /URI /URI (file:///etc/hosts)"),
        action(50, "/S /JavaScript /JS (app.alert\\(1\\))"),
        action(60, "/S /Launch /F (/bin/ls)"),
        action(70, "/S /GoToR /F (other.pdf) /D [0 /Fit]"),
        action(80, "/S /URI /URI (b.html)"),
        action(90, "/S /Named /N /NextPage"),
        action(110, "/S /URI /URI (mailto:a@b.test)"),
        "<< /Type /Annot /Subtype /Text /Rect [100 100 110 120] /Contents (note) >>".to_owned(),
    ];
    let objects = [
        "<< /Type /Catalog /Pages 2 0 R >>".to_owned(),
        "<< /Type /Pages /Kids [3 0 R 5 0 R] /Count 2 >>".to_owned(),
        format!("<< /Type /Page /Parent 2 0 R /MediaBox [0 0 300 200] /Contents 4 0 R /Annots [{}] >>", links.join(" ")),
        "<< /Length 0 >>\nstream\n\nendstream".to_owned(),
        "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 300 200] /Contents 4 0 R >>".to_owned(),
    ];
    let words = Paper::open(&file(&objects, "")).unwrap().words(0).unwrap();
    let goals: Vec<_> = words.links.iter().map(|l| l.1.clone()).collect();
    assert_eq!(goals, [Goal::Web("https://a.test/b?c=d".into()), Goal::Page(1, None), Goal::Page(0, Some(0.5)), Goal::Web("mailto:a@b.test".into())]);
    assert!(near(words.links[1].0, [0.033, 0.4, 0.067, 0.5]), "{:?}", words.links[1].0);
    assert_eq!(words.text, "");
}

#[test]
fn fields_are_drawn_where_they_are_on_a_page_that_is_turned() {
    // Black at the lower left of what is seen of the page before it is turned.
    let picture = "0 g 0 0 50 40 re f";
    for (turn, size, dark) in [(0, (300, 200), (25, 180)), (90, (200, 300), (20, 25)), (180, (300, 200), (275, 20)), (270, (200, 300), (180, 275))] {
        for (flags, shows) in [(4, true), (6, false)] {
            let objects = [
                "<< /Type /Catalog /Pages 2 0 R /AcroForm << /Fields [4 0 R] >> >>".to_owned(),
                "<< /Type /Pages /Kids [3 0 R] /Count 1 >>".to_owned(),
                format!("<< /Type /Page /Parent 2 0 R /MediaBox [0 0 400 300] /CropBox [20 10 320 210] /Rotate {turn} /Annots [4 0 R] >>"),
                format!("<< /Type /Annot /Subtype /Widget /F {flags} /T (a) /FT /Tx /Ff 1 /V (a) /Rect [20 10 70 50] /AP << /N 5 0 R >> >>"),
                format!("<< /Type /XObject /Subtype /Form /BBox [0 0 50 40] /Length {} >>\nstream\n{picture}\nendstream", picture.len()),
            ];
            let paper = Paper::open(&file(&objects, "")).unwrap();
            assert!(paper.has_form() && !paper.is_encrypted());
            let all = Cut { page: (size.0 as f32, size.1 as f32), corner: (0.0, 0.0), size };
            let pixels = paper.draw(0, &all).unwrap();
            assert_eq!(at(&pixels, size.0, dark.0, dark.1) == [0, 0, 0, 255], shows, "{turn} {flags}");
            assert_eq!(at(&pixels, size.0, size.0 / 2, size.1 / 2), WHITE, "{turn}");
        }
    }
}

#[test]
fn faces_are_pages_of_a_file() {
    let objects = [
        "<< /Type /Catalog /Pages 2 0 R /AcroForm << /Fields [4 0 R] >> >>".to_owned(),
        "<< /Type /Pages /Kids [3 0 R] /Count 1 >>".to_owned(),
        "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 300 200] /Annots [4 0 R] >>".to_owned(),
        "<< /Type /Annot /Subtype /Widget /T (a) /FT /Tx /Rect [20 10 120 50] >>".to_owned(),
    ];
    let paper = Paper::open(&file(&objects, "")).unwrap();
    let face = |right, text: &str| Face { page: 0, rect: [20.0, 10.0, right, 50.0], text: text.into() };
    let made = Paper::open(&paper.faces(&[face(120.0, "Grüße"), face(120.0, "Łódź")]).unwrap()).unwrap();
    assert_eq!((made.count(), made.size(0)), (2, Some((100.0, 40.0))));
    assert!(made.words(0).unwrap().text.contains("Grüße") && made.words(1).unwrap().text.contains("Łódź"));
    assert!(paper.faces(&[face(121.0, "")]).is_none());
    assert!(paper.faces(&[Face { page: 1, ..face(120.0, "") }]).is_none());
}

/// PDFKit draws the fields. It must neither go to the net nor do anything else that the file wants done.
#[test]
fn drawing_and_reading_run_no_action() {
    let server = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    server.set_nonblocking(true).unwrap();
    let url = format!("http://{}/", server.local_addr().unwrap());
    let picture = "0 g 0 0 50 40 re f";
    let made = |with: bool| {
        let act = |then: &str| match with {
            true => format!(
                "<< /S /Hide /T (a) /Next [<< /S /JavaScript /JS (this.getField\\('a'\\).display = display.hidden; app.launchURL\\('{url}js'\\);) >> \
                 << /S /ResetForm >> << /S /URI /URI ({url}uri) >> << /S /SubmitForm /F << /FS /URL /F ({url}form) >> /Fields [4 0 R] >> {then}] >>"
            ),
            false => "<< >>".to_owned(),
        };
        let (one, more) = (act(""), act("<< /S /Launch /F (/bin/ls) >>"));
        let on = |names: &str| names.split(' ').map(|n| format!("/{n} {one} ")).collect::<String>();
        let objects = [
            format!("<< /Type /Catalog /Pages 2 0 R /OpenAction {more} /AA << {} >> /AcroForm << /Fields [4 0 R] /CO [4 0 R] >> >>", on("WC WS DS WP DP")),
            "<< /Type /Pages /Kids [3 0 R] /Count 1 >>".to_owned(),
            format!("<< /Type /Page /Parent 2 0 R /MediaBox [0 0 300 200] /Annots [4 0 R] /AA << {} >> >>", on("O C")),
            format!(
                "<< /Type /Annot /Subtype /Widget /F 4 /T (a) /FT /Tx /V (kept) /DV (reset) /Rect [20 10 70 50] /AP << /N 5 0 R >> /A {one} /AA << {} >> >>",
                on("E X D U Fo Bl PO PC PV PI K F V C")
            ),
            format!("<< /Type /XObject /Subtype /Form /BBox [0 0 50 40] /Length {} >>\nstream\n{picture}\nendstream", picture.len()),
        ];
        let paper = Paper::open(&file(&objects, "")).unwrap();
        let all = Cut { page: (300.0, 200.0), corner: (0.0, 0.0), size: (300, 200) };
        let first = paper.draw(0, &all).unwrap();
        let text = paper.words(0).unwrap().text;
        (first, text, paper.draw(0, &all).unwrap())
    };
    let (with, without) = (made(true), made(false));
    assert_eq!(at(&with.0, 300, 30, 170), [0, 0, 0, 255]);
    assert!(with.0[..] == without.0[..] && with.0[..] == with.2[..] && with.1 == without.1);
    std::thread::sleep(std::time::Duration::from_millis(700));
    assert!(server.accept().is_err(), "somebody asked the server");
}
