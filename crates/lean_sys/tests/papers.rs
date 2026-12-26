//! PDF files that are made here.
#![cfg(target_os = "macos")]

use lean_sys::papers::{Cut, Paper, Refused};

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
