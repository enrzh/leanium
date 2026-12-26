//! Review of the index of installed fonts: damaged files in the font directory
//! of the user, families of the system, and names that do not exist.
#![cfg(target_os = "macos")]

#[path = "../src/installed.rs"]
#[allow(dead_code)]
mod installed;
#[path = "../src/fallback.rs"]
#[allow(dead_code)]
mod fallback;

/// What `installed.rs` takes from the crate.
mod glyphs {
    pub type QuickState = std::collections::hash_map::RandomState;
}

use installed::Installed;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};

static PANICS: AtomicUsize = AtomicUsize::new(0);

struct Dice(u64);
impl Dice {
    fn roll(&mut self, sides: usize) -> usize {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        ((self.0.wrapping_mul(0x2545_f491_4f6c_dd1d) >> 33) % sides as u64) as usize
    }
}

/// Runs tests of this file with a home directory of their own, each in another
/// process, since the others here look at the real one.
#[test]
fn with_other_home_directories() {
    for name in ["damaged_files_among_the_fonts", "odd_things_in_the_directory", "files_that_come_and_go"] {
        let home = std::env::temp_dir().join(format!("review30-{name}-{}", std::process::id()));
        std::fs::create_dir_all(home.join("Library/Fonts")).unwrap();
        let exe = std::env::current_exe().unwrap();
        let args = ["--ignored", "--exact", name, "--nocapture", "--test-threads", "1"];
        let out = std::process::Command::new(exe).args(args).env("HOME", &home).env("REVIEW30_HOME", "1").output().unwrap();
        std::fs::remove_dir_all(&home).unwrap();
        let text = String::from_utf8_lossy(&out.stdout).into_owned() + &String::from_utf8_lossy(&out.stderr);
        assert!(out.status.success() && text.contains("1 passed"), "{text}");
        text.lines().filter(|l| l.contains("review30:")).for_each(|l| println!("{l}"));
    }
}

/// Runs `f` with the font directory. Panics on other threads count.
fn at_home(f: impl FnOnce(&Path)) {
    if std::env::var_os("REVIEW30_HOME").is_none() {
        // Not started by the test above: the real directory stays as it is.
        return;
    }
    let dir = PathBuf::from(std::env::var_os("HOME").unwrap()).join("Library/Fonts");
    std::panic::set_hook(Box::new(|i| {
        PANICS.fetch_add(1, Ordering::Relaxed);
        eprintln!("{i}");
    }));
    f(&dir);
    assert_eq!(PANICS.load(Ordering::Relaxed), 0);
}

fn small_fonts() -> Vec<Vec<u8>> {
    let mut all: Vec<(u64, PathBuf)> = Vec::new();
    for dir in ["/System/Library/Fonts", "/System/Library/Fonts/Supplemental"] {
        for e in std::fs::read_dir(dir).unwrap().flatten() {
            let name = e.path();
            if name.extension().is_some_and(|e| e == "ttf" || e == "ttc" || e == "otf") {
                all.push((e.metadata().unwrap().len(), name));
            }
        }
    }
    all.sort();
    let ttc = all.iter().filter(|a| a.1.extension().is_some_and(|e| e == "ttc")).take(4);
    let others = all.iter().take(8);
    ttc.chain(others).map(|a| std::fs::read(&a.1).unwrap()).collect()
}

/// Changes at the places that the index reads: the head, the directory of
/// tables and the names.
#[test]
#[ignore = "started by with_other_home_directories"]
fn damaged_files_among_the_fonts() {
    let good = small_fonts();
    let rounds: usize = std::env::var("REVIEW30_ROUNDS").ok().and_then(|v| v.parse().ok()).unwrap_or(400);
    let mut d = Dice(3);
    let normal = Installed::new().names().count();
    let (mut left, mut slowest, mut opened) = (rounds, Duration::ZERO, 0);
    while left > 0 {
        let now = left.min(400);
        left -= now;
        at_home(|dir| {
            for i in 0..now {
                let mut f = good[d.roll(good.len())].clone();
                let names: Vec<usize> = (0..f.len().min(4000)).filter(|i| f[*i..].starts_with(b"name")).collect();
                for _ in 0..1 + d.roll(4) {
                    let n = f.len();
                    let at = match (d.roll(4), names.first()) {
                        (0, Some(p)) => p + d.roll(16),
                        (1, Some(p)) => {
                            let place = f.get(p + 8..p + 12).map_or([0; 4], |b| b.try_into().unwrap());
                            u32::from_be_bytes(place) as usize + d.roll(300)
                        }
                        (2, _) => d.roll(n.min(400)),
                        _ => d.roll(16),
                    };
                    if at >= n {
                        continue;
                    }
                    match d.roll(6) {
                        0 => f.truncate(at),
                        1 => f[at] = 255,
                        2 => f[at] = d.roll(256) as u8,
                        3 => {
                            let end = (at + 4).min(n);
                            f[at..end].fill(255);
                        }
                        _ => f[at] ^= 1 << d.roll(8),
                    }
                    if f.is_empty() {
                        break;
                    }
                }
                std::fs::write(dir.join(format!("{i}.ttf")), f).unwrap();
            }
            let start = Instant::now();
            let index = Installed::new();
            slowest = slowest.max(start.elapsed());
            let names: Vec<String> = index.names().map(str::to_owned).collect();
            // None of the system's is lost.
            assert!(names.len() >= normal, "{} of {normal}", names.len());
            assert!(index.by_name("Helvetica").is_some());
            for n in names.iter().filter(|n| d.roll(8) == 0 || n.contains('\u{fffd}')) {
                opened += usize::from(index.by_name(n).is_some());
            }
        });
    }
    println!("review30: {rounds} files, {opened} families opened, the slowest index took {slowest:?}");
}

/// Directories that are links to themselves, pipes, links to nothing.
#[test]
#[ignore = "started by with_other_home_directories"]
fn odd_things_in_the_directory() {
    at_home(|dir| {
        std::os::unix::fs::symlink(dir, dir.join("round")).unwrap();
        std::os::unix::fs::symlink("/nowhere", dir.join("nothing.ttf")).unwrap();
        assert!(std::process::Command::new("mkfifo").arg(dir.join("pipe.ttf")).status().unwrap().success());
        std::fs::write(dir.join("empty.ttf"), b"").unwrap();
        let start = Instant::now();
        let index = Installed::new();
        println!("review30: {} names in {:?}", index.names().count(), start.elapsed());
        assert!(start.elapsed() < Duration::from_secs(5));
    });
}

/// A font that goes away after it was found, and one that comes.
#[test]
#[ignore = "started by with_other_home_directories"]
fn files_that_come_and_go() {
    at_home(|dir| {
        let from = "/System/Library/Fonts/Supplemental/Arial.ttf";
        let mut data = std::fs::read(from).unwrap();
        // Another name of the same length.
        for wide in [true, false] {
            let name = |s: &str| -> Vec<u8> { s.bytes().flat_map(|b| if wide { vec![0, b] } else { vec![b] }).collect() };
            let (old, new) = (name("Arial"), name("Zrial"));
            for i in 0..data.len() - old.len() {
                if data[i..].starts_with(&old) {
                    data[i..i + new.len()].copy_from_slice(&new);
                }
            }
        }
        let path = dir.join("z.ttf");
        std::fs::write(&path, &data).unwrap();
        let index = Installed::new();
        std::fs::remove_file(&path).unwrap();
        assert!(index.by_name("Zrial").is_none(), "opened without a file");
        std::fs::write(&path, &data).unwrap();
        let index = Installed::new();
        let id = index.by_name("zRIAL").expect("there");
        std::fs::remove_file(&path).unwrap();
        let family = index.family(id).expect("known");
        assert!(family.fonts()[0].load(None).is_none());
    });
}

#[test]
fn names_that_do_not_exist_cost_nothing() {
    let index = Installed::new();
    let start = Instant::now();
    for i in 0..100_000 {
        assert!(index.by_name(&format!("No Such Font {i}")).is_none());
    }
    println!("100000 names in {:?}", start.elapsed());
    assert!(start.elapsed() < Duration::from_secs(5));
}

/// Every family that CoreText lists, and by each thread at once.
#[test]
fn families_of_core_text() {
    let index = Installed::new();
    let listed = lean_sys::font_families();
    let missing: Vec<Vec<&String>> = std::thread::scope(|s| {
        let look = || listed.iter().filter(|n| index.by_name(n).is_none()).collect::<Vec<_>>();
        let all: Vec<_> = (0..4).map(|_| s.spawn(look)).collect();
        all.into_iter().map(|h| h.join().unwrap()).collect()
    });
    println!("{} listed, missing {:?}", listed.len(), missing[0]);
    assert!(missing.iter().flatten().all(|n| n.starts_with("PingFang")));
}
