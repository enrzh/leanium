//! What dragging the edge of the window costs on saved pages:
//! `cargo run --release -p lean_layout --example resize -- PAGE...`
//!
//! A page is an HTML file with its style sheets inside.

use std::time::Instant;

use lean_layout::{layout_document, settle_containers, Change, NoImages, Size};
use lean_paint::FontContext;
use lean_style::{collect_sheets, compute_styles_with, StyleContext};

fn ms(t: Instant) -> f64 {
    t.elapsed().as_secs_f64() * 1e3
}

fn quantile(v: &mut [f64], q: f64) -> f64 {
    v.sort_by(f64::total_cmp);
    v.get(((v.len() - 1) as f64 * q) as usize).copied().unwrap_or(f64::NAN)
}

fn main() {
    let fonts = FontContext::new();
    let rounds = std::env::var("ROUNDS").ok().and_then(|r| r.parse().ok()).unwrap_or(1);
    for file in std::env::args().skip(1) {
        let html = std::fs::read(&file).expect("a file");
        let doc = lean_dom::parse_html(&html, None);
        let size = |i: usize| {
            // Back and forth, by odd steps as a hand does it.
            let w = 1280.0 - (i % 60).min(60 - i % 60) as f32 * 7.0;
            Size::new(w, 800.0)
        };
        let cx = |s: Size| StyleContext::new(s.width, s.height);
        let sheets = collect_sheets(&doc, &cx(size(0)));
        let mut styles = compute_styles_with(&doc, &cx(size(0)), &sheets);
        let mut page = layout_document(&doc, &styles, &fonts, &NoImages, size(0));
        let t = Instant::now();
        layout_document(&doc, &styles, &fonts, &NoImages, size(0));
        let full = ms(t);
        let (mut style, mut layout) = (Vec::new(), Vec::new());
        for i in 1..=60 * rounds {
            let cx = cx(size(i));
            let t = Instant::now();
            let done = styles.restyle(&doc, &cx, &sheets, &[]);
            let mut a = ms(t);
            let changes = Change::list(&[], &done);
            let t = Instant::now();
            page.resize(&doc, &styles, &fonts, &NoImages, size(i), &changes);
            let mut b = ms(t);
            settle_containers(
                &mut page,
                &mut styles,
                &fonts,
                |s, sizes| {
                    let t = Instant::now();
                    let r = s.resize_containers(&doc, &cx, &sheets, sizes);
                    a += ms(t);
                    r
                },
                |p, s, c| {
                    let t = Instant::now();
                    p.update(&doc, s, &fonts, &NoImages, c);
                    b += ms(t);
                },
            );
            if i > 1 {
                style.push(a);
                layout.push(b);
            }
            if std::env::var_os("LIST").is_some() {
                println!("{} {a:.2} {b:.2} {}", size(i).width, changes.len());
            }
        }
        println!(
            "{file}: full {full:.1} ms; a step: style {:.2} ms (most {:.2}), layout {:.2} ms (95% {:.2}, most {:.2})",
            quantile(&mut style, 0.5),
            quantile(&mut style, 1.0),
            quantile(&mut layout, 0.5),
            quantile(&mut layout, 0.95),
            quantile(&mut layout, 1.0),
        );
    }
}
