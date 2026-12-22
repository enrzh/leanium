//! Lists the CSS of saved pages that has no effect:
//! `cargo run -p lean_style --example dropped page.html...`
//!
//! Sheets are looked up below the page's directory, as in the snapshots of
//! `tools/corpus`.

use std::path::Path;

use lean_style::{compute_styles, LoadedCss, StyleContext};

fn main() {
    for page in std::env::args().skip(1) {
        let Ok(html) = std::fs::read(&page) else {
            eprintln!("cannot read {page}");
            continue;
        };
        let dir = Path::new(&page).parent().unwrap_or(Path::new("."));
        let load = |url: &str| {
            let path = url.strip_prefix("http://page/")?.split(['?', '#']).next()?;
            if path.split('/').any(|p| p == "..") {
                return None;
            }
            let bytes = std::fs::read(dir.join(path)).ok()?;
            Some(LoadedCss {
                text: String::from_utf8_lossy(&bytes).into_owned(),
                final_url: None,
            })
        };
        let doc = lean_dom::parse_html(&html, None);
        let cx = StyleContext::new(1280.0, 720.0)
            .with_base_url("http://page/")
            .with_loader(&load);
        let d = compute_styles(&doc, &cx).dropped_css();
        println!(
            "{page}: {} rules, {} at-rules, {} declarations",
            d.rules, d.at_rules, d.declarations
        );
        for (reason, n) in d.reasons.iter().take(25) {
            println!("{n:6}  {reason}");
        }
    }
}
