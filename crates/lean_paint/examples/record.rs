//! Time to record commands, per command.
//! `cargo run --release -p lean_paint --example record`
use lean_paint::*;
use std::time::Instant;

fn best(name: &str, count: usize, mut f: impl FnMut() -> DisplayList) {
    let mut time = f64::INFINITY;
    for _ in 0..200 {
        let t = Instant::now();
        let list = f();
        time = time.min(t.elapsed().as_secs_f64() * 1e9);
        drop(list);
    }
    println!("{name}: {:.1} ns", time / count as f64);
}

fn main() {
    let fonts = FontContext::new();
    let request = FontRequest::new([FontFamily::Generic(GenericFamily::SansSerif)]);
    let n = 20_000;
    for len in [1usize, 5, 40, 120] {
        let text: String = "The quick brown fox jumps over the lazy dog. ".chars().cycle().take(len).collect();
        let runs = fonts.shape(&text, &request, 16.0);
        best(&format!("text run of {len}"), n, || {
            let mut list = DisplayList::new();
            for i in 0..n {
                list.shaped_run(&runs[0], Point::new(8.0, i as f32), Color::BLACK, None);
            }
            list
        });
    }
    let r = |i: usize| Rect::new(8.0, i as f32, 100.0, 20.0);
    best("fill", n, || {
        let mut list = DisplayList::new();
        for i in 0..n {
            list.fill_rect(r(i), Color::BLACK);
        }
        list
    });
    let side = BorderSide::new(1.0, Color::BLACK, LineStyle::Solid);
    best("border", n, || {
        let mut list = DisplayList::new();
        for i in 0..n {
            list.border(Border { rect: r(i), radii: CornerRadii::ZERO, sides: [side; 4] });
        }
        list
    });
}
