//! Parse-time benchmark for deep nesting: `cargo run --release -p lean_dom --example nest`.
use lean_dom::parse_html;
use std::time::Instant;
fn main() {
    for (name, open) in [("div", "<div>"), ("object", "<object>"), ("span", "<span>")] {
        for n in [10_000usize, 20_000, 40_000] {
            let src = open.repeat(n);
            let t = Instant::now();
            let d = parse_html(src.as_bytes(), None);
            println!("{n} nested <{name}>: {:?} nodes={}", t.elapsed(), d.node_count());
        }
    }
}
