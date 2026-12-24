//! How long a tick takes with many animated elements, and with one on a page of
//! many: `target/release/examples/moving [elements [ticks [name]]]`

use std::time::Instant;

use lean_style::{collect_sheets, compute_styles_with, StyleContext, Tick};

fn main() {
    let mut args = std::env::args().skip(1);
    let mut number = |or| args.next().map_or(or, |n| n.parse().expect("a number"));
    let (n, ticks): (usize, usize) = (number(1000), number(1000));
    let only = std::env::args().nth(3);
    for (name, frames, all) in [
        ("nothing", "", false),
        ("one spinner", "to { transform: rotate(360deg) }", false),
        ("transform", "to { transform: rotate(360deg) }", true),
        ("opacity", "from { opacity: 0 }", true),
        (
            "matrices",
            "to { transform: matrix(2, 1, 0, 1, 5, 5) }",
            true,
        ),
        ("background", "to { background-color: red }", true),
        ("width", "to { width: 50% }", true),
        ("color", "to { color: red }", true),
        ("font-size", "to { font-size: 40px }", true),
        ("shadow", "to { box-shadow: 1px 2px 30px red }", true),
        (
            "steps",
            "to { transform: rotate(360deg); animation-timing-function: steps(8) }",
            true,
        ),
    ] {
        if only.as_ref().is_some_and(|o| o != name) {
            continue;
        }
        let mut html = format!(
            "<style>.a {{ width: 10px; animation: k 1s infinite; display: block }}\
             @keyframes k {{ {frames} }}</style>"
        );
        for i in 0..n {
            let class = if all || i == n / 2 { "a" } else { "b" };
            html += &format!("<div class={class}><b>{i}</b></div>");
        }
        let doc = lean_dom::parse_html(html.as_bytes(), None);
        let mut cx = StyleContext::new(1280.0, 720.0).with_now(0.0);
        let sheets = collect_sheets(&doc, &cx);
        let mut map = compute_styles_with(&doc, &cx, &sheets);
        let mut tick = Tick::default();
        let mut moved = 0;
        // The first ones make places for the styles.
        let mut began = Instant::now();
        for i in 0..ticks + 3 {
            if i == 3 {
                began = Instant::now();
                moved = 0;
            }
            cx.now = Some(i as f64 * 16.0 + 1.0);
            map.tick(&doc, &cx, &sheets, &[], &|_, _| true, &mut tick);
            moved += tick.changed.len() + tick.composited.len();
        }
        let time = began.elapsed().as_secs_f64() * 1e6 / ticks as f64;
        println!(
            "{name:12} {time:9.2} us per tick, {:7.1} changes, {} styles",
            moved as f64 / ticks as f64,
            map.styles().len()
        );
    }
}
