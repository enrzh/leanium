//! A dropped document gives its memory back. Own file, so it runs in its own
//! process and nothing else moves the footprint.
#![cfg(target_os = "macos")]

use std::fmt::Write;

use lean_dom::parse_html;

fn page(elements: usize, salt: usize) -> String {
    let mut s = String::from("<!DOCTYPE html><body>");
    for i in 0..elements / 4 {
        write!(
            s,
            "<div class=\"row c{salt}-{}\" id=\"r{salt}-{i}\"><a href=\"/item/{i}\">Item {i}</a> <span class=score>{salt}</span><br></div>",
            i % 10
        )
        .unwrap();
    }
    s
}

#[test]
fn dropped_documents_leave_nothing_behind() {
    let footprint = || lean_sys::memory().footprint_bytes.unwrap_or(0) as i64;
    let pages: Vec<String> = (0..20)
        .map(|i| page([100_000, 4_000, 30_000, 400][i % 4], i))
        .collect();
    drop(parse_html(pages[3].as_bytes(), None));
    let base = footprint();
    let doc = parse_html(pages[0].as_bytes(), None);
    let alive = footprint() - base;
    assert!(alive > 8 << 20, "{alive}");
    drop(doc);
    let after = footprint() - base;
    assert!(after < 1 << 20, "{after} of {alive} bytes stay");
    for (i, page) in pages.iter().enumerate() {
        drop(parse_html(page.as_bytes(), None));
        let after = footprint() - base;
        assert!(after < 2 << 20, "{after} bytes stay after cycle {i}");
    }
}
