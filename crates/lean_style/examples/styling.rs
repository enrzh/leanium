//! Styles a saved page with its style sheets inside again and again, to count
//! instructions: `/usr/bin/time -l target/release/examples/styling PAGE [rounds [clock]]`
//! With `clock`, animations and transitions are on.

use lean_style::{compute_styles, StyleContext};

fn main() {
    let mut args = std::env::args().skip(1);
    let page = std::fs::read(args.next().expect("a page")).expect("a file");
    let rounds: usize = args.next().map_or(1, |n| n.parse().expect("a number"));
    let doc = lean_dom::parse_html(&page, None);
    let mut cx = StyleContext::new(1280.0, 720.0);
    cx.now = args.next().map(|_| 0.0);
    let mut last = None;
    for _ in 0..rounds {
        last = Some(compute_styles(&doc, &cx));
    }
    let map = last.expect("a round");
    let mut hash = 0u64;
    for n in doc.descendants(doc.root()) {
        if let Some(s) = map.get(n) {
            for b in format!("{:?}{:?}", s.text, s.visual).bytes() {
                hash = (hash ^ b as u64).wrapping_mul(0x100_0000_01b3);
            }
        }
    }
    println!("{} styles, {hash:x}", map.styles().len());
}
