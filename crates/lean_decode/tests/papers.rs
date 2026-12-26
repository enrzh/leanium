//! PDF files, with the real program, which cargo builds for this test.
#![cfg(target_os = "macos")]

use std::process::Command;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use lean_decode::end_idle;
use lean_decode::papers::{Paper, Refused};
use lean_sys::papers::Cut;

/// `end_idle` is for all processes of this one.
fn alone() -> MutexGuard<'static, ()> {
    static ALONE: Mutex<()> = Mutex::new(());
    ALONE.lock().unwrap_or_else(PoisonError::into_inner)
}

/// A file with a page of 300 x 200 points for each of these drawings.
fn pdf(pages: &[&str], trailer: &str) -> Arc<[u8]> {
    let kids: String = (0..pages.len()).map(|i| format!("{} 0 R ", 3 + 2 * i)).collect();
    let mut objects = vec!["<< /Type /Catalog /Pages 2 0 R >>".to_owned(), format!("<< /Type /Pages /Kids [{kids}] /Count {} >>", pages.len())];
    for (i, drawing) in pages.iter().enumerate() {
        objects.push(format!("<< /Type /Page /Parent 2 0 R /MediaBox [0 0 300 200] /Contents {} 0 R >>", 4 + 2 * i));
        objects.push(format!("<< /Length {} >>\nstream\n{drawing}\nendstream", drawing.len()));
    }
    let (mut out, mut places) = ("%PDF-1.4\n".to_owned(), String::new());
    for (i, object) in objects.iter().enumerate() {
        places += &format!("{:010} 00000 n \n", out.len());
        out += &format!("{} 0 obj\n{object}\nendobj\n", i + 1);
    }
    let (at, count) = (out.len(), objects.len() + 1);
    out += &format!("xref\n0 {count}\n0000000000 65535 f \n{places}trailer\n<< /Size {count} /Root 1 0 R {trailer}>>\nstartxref\n{at}\n%%EOF\n");
    out.into_bytes().into()
}

const RED: &str = "1 0 0 rg 0 0 300 200 re f";
const BLUE: &str = "0 0 1 rg 0 0 300 200 re f";
const SMALL: Cut = Cut { page: (30.0, 20.0), corner: (0.0, 0.0), size: (30, 20) };

/// The colour in the middle of a page.
fn color(paper: &Paper, page: u32) -> Option<[u8; 4]> {
    let pixels = paper.draw(page, &SMALL)?;
    let at = (10 * 30 + 15) * 4;
    pixels.get(at..at + 4)?.try_into().ok()
}

fn end(process: u32) {
    assert!(Command::new("/bin/kill").args(["-9", &process.to_string()]).status().unwrap().success());
    std::thread::sleep(Duration::from_millis(200));
}

#[test]
fn pages_are_drawn_and_the_process_comes_and_goes() {
    let _alone = alone();
    let paper = Paper::open(pdf(&[RED, BLUE, ""], "")).unwrap();
    assert_eq!((paper.count(), paper.sizes()), (3, &[(300.0, 200.0); 3][..]));
    let colors = || [0, 1, 2].map(|n| color(&paper, n).unwrap());
    let good = [[255, 0, 0, 255], [0, 0, 255, 255], [255; 4]];
    assert_eq!(colors(), good);
    let first = paper.process().unwrap();
    // Without work it ends, and there is another one for the next page.
    end_idle();
    assert_eq!(paper.process(), None);
    assert_eq!(colors(), good);
    let second = paper.process().unwrap();
    assert_ne!(first, second);
    // One that is killed is not the fault of the page.
    end(second);
    assert_eq!(colors(), good);
    assert_eq!((paper.failed(), paper.is_lost()), (0, false));
    // A page that there is not, and more pixels than allowed.
    assert!(paper.draw(3, &SMALL).is_none());
    assert!(paper.draw(0, &Cut { page: (1e5, 1e5), corner: (0.0, 0.0), size: (10_000, 10_000) }).is_none());
    // A piece from the middle of a large page.
    let piece = paper.draw(1, &Cut { page: (6000.0, 4000.0), corner: (-2048.0, -1024.0), size: (1024, 1024) }).unwrap();
    assert!(piece.as_chunks::<4>().0.iter().all(|p| *p == [0, 0, 255, 255]));
}

#[test]
fn files_that_are_refused() {
    let _alone = alone();
    let bytes = |c: &str| format!("<{}>", c.repeat(32));
    let locked = format!("/Encrypt << /Filter /Standard /V 1 /R 2 /P -4 /O {} /U {} >> /ID [<01> <01>] ", bytes("41"), bytes("42"));
    let why = |bytes: Arc<[u8]>| Paper::open(bytes).err();
    assert_eq!(why(pdf(&[RED], &locked)), Some(Refused::Locked));
    assert_eq!(why(Arc::from(&b"%PDF-1.4 bill"[..])), Some(Refused::Damaged));
    assert_eq!(why(Arc::from(&b""[..])), Some(Refused::Damaged));
    assert_eq!(why(vec![b' '; lean_ipc::media::MAX_PAPER + 1].into()), Some(Refused::Large));
}

/// Kills every process that there is for these files while `f` runs.
fn hunted<R>(f: impl FnOnce() -> R) -> R {
    let over = Arc::new(AtomicU32::new(0));
    let theirs = over.clone();
    let hunt = move || {
        let own = std::process::id().to_string();
        while theirs.load(Ordering::Acquire) == 0 {
            let _ = Command::new("/usr/bin/pkill").args(["-9", "-P", &own, "-f", "leanium-decode papers"]).status();
            std::thread::sleep(Duration::from_millis(1));
        }
    };
    let hunters: Vec<_> = (0..8).map(|_| std::thread::spawn(hunt.clone())).collect();
    let result = f();
    over.store(1, Ordering::Release);
    hunters.into_iter().for_each(|h| h.join().unwrap());
    result
}

#[test]
fn a_file_that_ends_its_process_again_and_again_is_given_up() {
    let _alone = alone();
    // Else a page may be drawn before anybody has found its process.
    let slow = format!("{RED}\n").repeat(20_000);
    let paper = Paper::open(pdf(&[slow.as_str(); 6], "")).unwrap();
    let rung = Arc::new(AtomicU32::new(0));
    let theirs = rung.clone();
    paper.watch(move || {
        theirs.fetch_add(1, Ordering::Relaxed);
    });
    end_idle();
    let drawn = hunted(|| (0..6).filter(|n| paper.draw(*n, &SMALL).is_some()).count());
    assert_eq!(drawn, 0);
    assert!(paper.is_lost());
    assert_eq!((paper.failed(), rung.load(Ordering::Relaxed)), (3, 3));
    // It stays so.
    assert!(color(&paper, 5).is_none());
    assert_eq!(paper.process(), None);
}
