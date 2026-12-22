//! What memory pressure gives back on a live page, step by step.
//!
//! `cargo run --release -p lean_shell --example relief -- URL [critical]`

use std::sync::Arc;
use std::time::{Duration, Instant};

use lean_mem::MemoryPressure;
use lean_net::{Client, ClientConfig};
use lean_shell::relieve_with;
use lean_shell::session::{Arrived, Cancel, Command, Navigation, PageSession, SessionOptions};

fn mb(bytes: u64) -> f64 {
    bytes as f64 / 1048576.0
}

fn footprint() -> u64 {
    lean_sys::release_free_memory();
    lean_sys::memory().footprint_bytes.unwrap_or(0)
}

/// Paints what is on screen, as pictures are decoded and glyphs made then.
fn paint(s: &PageSession) -> Duration {
    let t = Instant::now();
    s.paint(|layout, fonts, images| {
        let list = layout.display_list(fonts, lean_paint::Rect::new(0.0, 0.0, 1280.0, 720.0));
        let _ = lean_paint::render(&list, images, fonts, 1280, 720, 1.0, lean_paint::Color::WHITE);
    });
    t.elapsed()
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let Some(url) = args.first() else { return eprintln!("usage: relief URL [critical]") };
    let level = if args.get(1).is_some_and(|a| a == "critical") { MemoryPressure::Critical } else { MemoryPressure::Moderate };
    let client = Arc::new(Client::new(ClientConfig::default()));
    let mut arrived = Arrived::fetch(&client, &Navigation::to(url.as_str()), SessionOptions::default()).expect("the document");
    let mut s = PageSession::open(&mut arrived, None, None, true, &Cancel::default()).expect("a page");
    let start = Instant::now();
    while start.elapsed() < Duration::from_secs(3) {
        let now = Instant::now();
        if s.wake_at(now).is_some_and(|t| t <= now) {
            s.run(now);
        }
        s.animate();
        s.refresh();
        std::thread::sleep(Duration::from_millis(5));
    }
    paint(&s);
    let mut last = footprint();
    println!("{level:?}: {:.1} MB, {:?}", mb(last), s.memory());
    println!("whole layouts: {:?}", s.rebuilt());
    let mut rows = Vec::new();
    let relief = relieve_with(level, Some(&client), Some(&mut s), |step| {
        let now = footprint();
        rows.push((step, last as f64 - now as f64));
        last = now;
    });
    for ((step, footprint), (_, own)) in rows.iter().zip(&relief.steps) {
        println!("{step:?}: {:.2} MB by its own account, footprint {:+.2} MB", mb(*own as u64), -footprint / 1048576.0);
    }
    println!("{} connections closed; {:.1} MB left", relief.connections, mb(last));
    let first = paint(&s);
    let t = Instant::now();
    s.command(Command::Eval("document.body.className += ' x'; document.body.offsetHeight".into()), t);
    s.refresh();
    println!("next paint {first:?} (then {:?}), next change {:?}, {:.1} MB", paint(&s), t.elapsed(), mb(footprint()));
}
