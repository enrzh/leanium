//! Review of the lossy WebP decoder: broken and unusual streams, next to the
//! decoder of the `image-webp` crate. `REVIEW30_ROUNDS` sets how many files.

#[path = "../src/vp8/mod.rs"]
#[allow(dead_code)]
mod vp8;
#[path = "../src/vp8/tables.rs"]
#[allow(dead_code)]
mod tables;

use tables::UPDATES;
use image_webp::vp8::Vp8Decoder;
use std::alloc::{GlobalAlloc, Layout, System};
use std::cell::Cell;
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::time::{Duration, Instant};

/// Counts the bytes that this thread holds.
struct Counting;
thread_local! {
    static NOW: Cell<isize> = const { Cell::new(0) };
    static PEAK: Cell<isize> = const { Cell::new(0) };
}
fn count(by: isize) {
    let _ = NOW.try_with(|n| {
        n.set(n.get() + by);
        let _ = PEAK.try_with(|p| p.set(p.get().max(n.get())));
    });
}
// SAFETY: all goes on to the allocator of the system.
unsafe impl GlobalAlloc for Counting {
    unsafe fn alloc(&self, l: Layout) -> *mut u8 {
        count(l.size() as isize);
        System.alloc(l)
    }
    unsafe fn dealloc(&self, p: *mut u8, l: Layout) {
        count(-(l.size() as isize));
        System.dealloc(p, l)
    }
}
#[global_allocator]
static ALLOCATOR: Counting = Counting;

struct Dice(u64);
impl Dice {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0.wrapping_mul(0x2545_f491_4f6c_dd1d) >> 16
    }
    fn roll(&mut self, sides: usize) -> usize {
        (self.next() % sides as u64) as usize
    }
    fn bytes(&mut self, n: usize) -> Vec<u8> {
        let mut v: Vec<u8> = (0..n.div_ceil(4)).flat_map(|_| (self.next() as u32).to_le_bytes()).collect();
        v.truncate(n);
        v
    }
}

/// The encoder of RFC 6386, section 7.3.
struct Writer {
    out: Vec<u8>,
    range: u32,
    bottom: u32,
    left: i32,
}
impl Writer {
    fn new() -> Self {
        Self { out: Vec::new(), range: 255, bottom: 0, left: 24 }
    }
    fn bit(&mut self, chance: u8, one: bool) {
        let split = 1 + (((self.range - 1) * u32::from(chance)) >> 8);
        if one {
            let (b, over) = self.bottom.overflowing_add(split);
            self.bottom = b;
            assert!(!over);
            self.range -= split;
        } else {
            self.range = split;
        }
        while self.range < 128 {
            self.range <<= 1;
            if self.bottom & 1 << 31 != 0 {
                for b in self.out.iter_mut().rev() {
                    *b = b.wrapping_add(1);
                    if *b != 0 {
                        break;
                    }
                }
            }
            self.bottom <<= 1;
            self.left -= 1;
            if self.left == 0 {
                self.out.push((self.bottom >> 24) as u8);
                self.bottom &= 0xff_ffff;
                self.left = 8;
            }
        }
    }
    fn number(&mut self, bits: u32, v: u32) {
        (0..bits).rev().for_each(|i| self.bit(128, v >> i & 1 == 1));
    }
    fn change(&mut self, bits: u32, d: &mut Dice) {
        let on = d.roll(3) > 0;
        self.bit(128, on);
        if on {
            let most = (1usize << bits) - 1;
            let v = [0, 1, most, d.roll(most + 1)][d.roll(4)];
            self.number(bits, v as u32);
            self.bit(128, d.roll(2) == 0);
        }
    }
    fn end(mut self) -> Vec<u8> {
        (0..32).for_each(|_| self.bit(128, false));
        self.out
    }
}

/// A `VP8 ` chunk with every field of the head at random, extremes included,
/// and random symbols for all blocks.
fn made(d: &mut Dice) -> Vec<u8> {
    let side = |d: &mut Dice| match d.roll(8) {
        0 => 1 + d.roll(3),
        1 => 16 * (1 + d.roll(4)),
        2 => 16 * (1 + d.roll(4)) + 1,
        _ => 1 + d.roll(90),
    };
    let (w, h) = (side(d), side(d));
    let blocks = w.div_ceil(16) * h.div_ceil(16);
    let mut b = Writer::new();
    b.bit(128, false);
    b.bit(128, d.roll(2) == 0);
    let segmented = d.roll(2) == 0;
    b.bit(128, segmented);
    if segmented {
        let (map, data) = (d.roll(4) > 0, d.roll(4) > 0);
        b.bit(128, map);
        b.bit(128, data);
        if data {
            b.bit(128, d.roll(2) == 0);
            (0..4).for_each(|_| b.change(7, d));
            (0..4).for_each(|_| b.change(6, d));
        }
        if map {
            for _ in 0..3 {
                let on = d.roll(3) > 0;
                b.bit(128, on);
                if on {
                    b.number(8, [0, 1, 128, 255, d.roll(256)][d.roll(5)] as u32);
                }
            }
        }
    }
    b.bit(128, d.roll(3) == 0);
    b.number(6, [0, 1, 14, 15, 39, 40, 63, d.roll(64)][d.roll(8)] as u32);
    b.number(3, d.roll(8) as u32);
    let deltas = d.roll(2) == 0;
    b.bit(128, deltas);
    if deltas {
        let update = d.roll(5) > 0;
        b.bit(128, update);
        if update {
            (0..8).for_each(|_| b.change(6, d));
        }
    }
    let parts = d.roll(4);
    b.number(2, parts as u32);
    b.number(7, [0, 1, 126, 127, d.roll(128)][d.roll(5)] as u32);
    (0..5).for_each(|_| b.change(4, d));
    b.bit(128, d.roll(2) == 0);
    let often = d.roll(30) == 0;
    for u in UPDATES.as_flattened().as_flattened().as_flattened() {
        let on = if often { d.roll(3) == 0 } else { d.roll(400) == 0 };
        b.bit(*u, on);
        if on {
            b.number(8, [0, 1, 255, d.roll(256)][d.roll(4)] as u32);
        }
    }
    let skips = d.roll(3) > 0;
    b.bit(128, skips);
    if skips {
        b.number(8, [0, 1, 255, 128, d.roll(256)][d.roll(5)] as u32);
    }
    // Any bits are modes of blocks.
    let kind = d.roll(6);
    let most = blocks * [1, 4, 20, 20, 20, 20][d.roll(6)];
    for _ in 0..most * 4 {
        let one = match kind {
            0 => false,
            1 => true,
            2 => d.roll(8) == 0,
            _ => d.roll(2) == 0,
        };
        b.bit(128, one);
    }
    let first = b.end();
    let mut out = Vec::new();
    let tag = 0x10 | (d.roll(4) as u32) << 1 | (first.len() as u32) << 5;
    out.extend(&tag.to_le_bytes()[..3]);
    out.extend([0x9d, 0x01, 0x2a]);
    // The upper two bits scale, which nobody does.
    out.extend(((w | d.roll(4) << 14) as u16).to_le_bytes());
    out.extend(((h | d.roll(4) << 14) as u16).to_le_bytes());
    out.extend(&first);
    let count = 1 << parts;
    let data: Vec<Vec<u8>> = (0..count)
        .map(|_| {
            let n = match d.roll(10) {
                0 => d.roll(10),
                _ => blocks * 900 / count + 40,
            };
            match d.roll(12) {
                0 => vec![0; n],
                1 => vec![255; n],
                _ => d.bytes(n),
            }
        })
        .collect();
    for p in &data[..count - 1] {
        let len = if d.roll(60) == 0 { d.roll(1 << 24) } else { p.len() };
        out.extend(&(len as u32).to_le_bytes()[..3]);
    }
    data.iter().for_each(|p| out.extend(p));
    out
}

fn encoded(d: &mut Dice, w: u32, h: u32, quality: u8) -> Vec<u8> {
    let noise = 1 + d.roll(255);
    let rgb: Vec<u8> = (0..w * h * 3).map(|i| (i / 3 % w * 3 + i / 3 / w * 2 + i % 3 * 40) as u8 ^ d.roll(noise) as u8).collect();
    let mut out = Vec::new();
    let mut e = image_webp::WebPEncoder::new(&mut out);
    let mut params = image_webp::EncoderParams::default();
    (params.use_lossy, params.lossy_quality) = (true, quality);
    e.set_params(params);
    e.encode(&rgb, w, h, image_webp::ColorType::Rgb8).unwrap();
    out.split_off(20)
}

#[derive(Default, Debug)]
struct Tally {
    same: usize,
    /// Theirs is an error and there are all lines, some, or none here.
    all: usize,
    some: usize,
    none: usize,
    /// Theirs panics.
    theirs: usize,
    slowest: Duration,
    /// Bytes besides a fixed amount, per column.
    peak: f64,
}

/// Decodes with both. Panics if they differ or a limit is passed.
fn compare(data: &[u8], tally: &mut Tally) {
    let whole = catch_unwind(|| Vp8Decoder::decode_frame(data));
    let start = Instant::now();
    let before = NOW.get();
    PEAK.set(before);
    let mut lines: Vec<u8> = Vec::new();
    let mut size = (0, 0);
    let mut held = 0;
    let count = vp8::Decoder::new(data).map(|d| {
        size = (d.width, d.height);
        held = PEAK.get() - before;
        d.lines(|l| {
            assert_eq!(l.luma.len(), size.0);
            for c in l.blue.iter().chain(&l.red) {
                assert_eq!(c.len(), size.0.div_ceil(16) * 8);
            }
            lines.extend(l.luma);
            [l.blue[0], l.blue[1], l.red[0], l.red[1]].iter().for_each(|c| lines.extend(*c));
        })
    });
    let took = start.elapsed();
    tally.slowest = tally.slowest.max(took);
    if size.0 > 0 {
        tally.peak = tally.peak.max((held as f64 - 6000.0) / size.0.next_multiple_of(16) as f64);
    }
    let whole = match whole {
        Ok(Ok(whole)) => whole,
        other => {
            tally.theirs += usize::from(other.is_err());
            match count {
                Some(n) if n == size.1 => tally.all += 1,
                Some(1..) => tally.some += 1,
                _ => tally.none += 1,
            }
            return;
        }
    };
    let (w, h) = (usize::from(whole.width), usize::from(whole.height));
    if w == 0 || h == 0 {
        // They give an empty picture, but `size` refuses it before.
        assert_eq!(count, None);
        return;
    }
    assert_eq!((size, count), ((w, h), Some(h)));
    let stride = w.next_multiple_of(16);
    let len = w + 2 * stride;
    for (y, line) in lines.chunks(len).enumerate() {
        assert!(line[..w] == whole.ybuf[y * stride..][..w], "luma {y}");
        let far = if y % 2 == 0 { (y / 2).max(1) - 1 } else { (y / 2 + 1).min(h.div_ceil(2) - 1) };
        for (i, (plane, at)) in [(&whole.ubuf, y / 2), (&whole.ubuf, far), (&whole.vbuf, y / 2), (&whole.vbuf, far)].into_iter().enumerate() {
            assert!(line[w + i * stride / 2..][..stride / 2] == plane[at * stride / 2..][..stride / 2], "colour {i} {y}");
        }
    }
    tally.same += 1;
}

fn rounds(small: usize) -> usize {
    std::env::var("REVIEW30_ROUNDS").ok().and_then(|v| v.parse().ok()).unwrap_or(small)
}

/// Runs `make` on a few threads and stops at the first file that fails.
fn run(name: &str, rounds: usize, make: impl Fn(&mut Dice) -> Vec<u8> + Sync) -> Tally {
    std::panic::set_hook(Box::new(|i| {
        if i.location().is_some_and(|l| !l.file().contains("image-webp")) {
            eprintln!("{i}");
        }
    }));
    let make = &make;
    let one = |thread: usize| {
        let mut t = Tally::default();
        for n in (thread..rounds).step_by(3) {
            let mut d = Dice(0x9e37_79b9_7f4a_7c15u64.wrapping_mul(n as u64 + 1) | 1);
            let data = make(&mut d);
            if catch_unwind(AssertUnwindSafe(|| compare(&data, &mut t))).is_err() {
                let path = std::env::temp_dir().join(format!("review30-{name}-{n}.vp8"));
                std::fs::write(&path, &data).unwrap();
                panic!("{name} {n}: {path:?}");
            }
            assert!(t.slowest < Duration::from_secs(5), "{name} {n}");
        }
        t
    };
    let t = std::thread::scope(|s| {
        let all: Vec<_> = (0..3).map(|i| s.spawn({
            let one = &one;
            move || one(i)
        })).collect();
        all.into_iter().map(|h| h.join().unwrap()).fold(Tally::default(), |a, b| Tally {
            same: a.same + b.same,
            all: a.all + b.all,
            some: a.some + b.some,
            none: a.none + b.none,
            theirs: a.theirs + b.theirs,
            slowest: a.slowest.max(b.slowest),
            peak: a.peak.max(b.peak),
        })
    });
    println!("{name}: {rounds} files, {t:?}");
    assert!(t.peak < 80.0);
    t
}

#[test]
fn made_heads_and_random_blocks() {
    let t = run("made", rounds(3000), made);
    assert!(t.same > t.none);
}

#[test]
fn mutated_files() {
    let mut d = Dice(77);
    let mut good: Vec<Vec<u8>> = (0..60).map(|_| made(&mut d)).collect();
    for _ in 0..60 {
        let (w, h, q) = (1 + d.roll(100) as u32, 1 + d.roll(80) as u32, d.roll(101) as u8);
        good.push(encoded(&mut d, w, h, q));
    }
    run("mutated", rounds(6000), |d| {
        let mut data = good[d.roll(good.len())].clone();
        for _ in 0..1 + d.roll(6) {
            let n = data.len();
            if n < 12 {
                break;
            }
            let head = d.roll(3) == 0;
            let at = if head { d.roll(n.min(60)) } else { d.roll(n) };
            // A size of its own costs time in both, so mostly as it is.
            if (6..10).contains(&at) && d.roll(20) > 0 {
                continue;
            }
            match d.roll(8) {
                0..3 => data[at] ^= 1 << d.roll(8),
                3 => data[at] = [0, 1, 127, 128, 255][d.roll(5)],
                4 => data[at] = d.roll(256) as u8,
                5 => data.truncate(at.max(10)),
                6 => {
                    let end = (at + d.roll(40)).min(n);
                    data[at..end].fill([0, 255][d.roll(2)]);
                }
                _ => {
                    let len = 1 + d.roll(20);
                    let more = d.bytes(len);
                    data.splice(at.max(10).min(n)..at.max(10).min(n), more);
                }
            }
        }
        data
    });
}

/// Every size up to 40 and some large ones, at many qualities.
#[test]
fn encoded_sizes_and_qualities() {
    let mut sizes: Vec<(u32, u32)> = (1..=40).flat_map(|w| (1..=40).map(move |h| (w, h))).collect();
    sizes.extend([(16_383, 1), (1, 16_383), (16_383, 17), (17, 16_383), (1023, 767), (1025, 513), (16_368, 3)]);
    let t = run("encoded", sizes.len(), |d| {
        let n = d.0;
        // `run` gives each file its own seed; find the place again by it.
        let at = (0..sizes.len()).find(|i| 0x9e37_79b9_7f4a_7c15u64.wrapping_mul(*i as u64 + 1) | 1 == n).unwrap();
        let q = d.roll(101) as u8;
        encoded(d, sizes[at].0, sizes[at].1, q)
    });
    assert_eq!(t.same, sizes.len());
}

/// Each length of some files: no panic, lines only ever get more, and those
/// that come are, but for the last blocks, those of the whole file.
#[test]
fn cut_off_at_every_byte() {
    let mut d = Dice(5);
    let mut files: Vec<Vec<u8>> = (0..12).map(|_| made(&mut d)).filter(|f| f.len() < 40_000).collect();
    files.extend([(1, 1), (17, 33), (64, 64), (90, 70)].map(|(w, h)| encoded(&mut d, w, h, 60)));
    let lines = |data: &[u8]| {
        let mut out: Vec<Vec<u8>> = Vec::new();
        let n = vp8::Decoder::new(data).map(|d| d.lines(|l| out.push([l.luma, l.blue[0], l.red[1]].concat())));
        assert_eq!(n.unwrap_or(0), out.len());
        out
    };
    let (mut cuts, mut other, mut fewer) = (0, 0, 0);
    for f in &files {
        let whole = lines(f);
        let mut last = 0;
        for len in 0..f.len() {
            let some = lines(&f[..len]);
            assert!(some.len() <= whole.len(), "{len} of {}", f.len());
            // Fewer lines from more data: the zero that may be missing at the
            // end can stand for cheaper blocks than the true byte.
            fewer += usize::from(some.len() < last);
            last = some.len();
            cuts += 1;
            // The last row of blocks may have used the one zero that is allowed.
            let sure = some.len().saturating_sub(27);
            assert!(some[..sure] == whole[..sure], "{len} of {}", f.len());
            other += usize::from(some[..] != whole[..some.len()]);
        }
    }
    println!("{cuts} cuts, {other} with another last row, {fewer} with fewer lines than one byte before");
}

/// 16383 x 16383 from a file that is as small as possible.
#[test]
#[ignore = "takes long without optimization"]
fn the_largest_size() {
    for blocks in [false, true] {
        let mut b = Writer::new();
        (0..3).for_each(|_| b.bit(128, false));
        b.bit(128, false);
        b.number(9, 63 << 3);
        b.bit(128, false);
        b.number(2, 0);
        b.number(7, 10);
        (0..6).for_each(|_| b.bit(128, false));
        UPDATES.as_flattened().as_flattened().as_flattened().iter().for_each(|u| b.bit(*u, false));
        b.bit(128, true);
        b.number(8, 1);
        // Without coefficients, each block the cheapest way: 4 zeros of `B_DC`
        // would cost more than one whole vertical prediction.
        let columns = 1024 * if blocks { 1024 } else { 1 };
        for _ in 0..columns {
            b.bit(1, true);
            b.bit(145, true);
            b.bit(156, false);
            b.bit(163, false);
            b.bit(142, false);
        }
        let first = b.end();
        assert!(first.len() < 1 << 19, "{}", first.len());
        let mut data = ((first.len() as u32) << 5 | 0x10).to_le_bytes()[..3].to_vec();
        data.extend([0x9d, 1, 0x2a, 0xff, 0x3f, 0xff, 0x3f]);
        data.extend(&first);
        data.extend([0; 1000]);
        let start = Instant::now();
        let n = vp8::Decoder::new(&data).map(|d| d.lines(|_| ()));
        println!("{} bytes: {n:?} lines in {:?}", data.len(), start.elapsed());
        let start = Instant::now();
        let theirs = Vp8Decoder::decode_frame(&*data).is_ok();
        println!("  image-webp: {theirs} in {:?}", start.elapsed());
    }
}

/// Writes streams as files with their planes next to them, for a comparison
/// with a third decoder: `ffmpeg -i N.webp -f rawvideo -pix_fmt yuv420p -`.
/// Files in `REVIEW30_FILES` (separated by colons) are timed as well.
#[test]
#[ignore = "writes files for another program"]
fn for_a_third_decoder() {
    let dir = std::path::PathBuf::from(std::env::var("REVIEW30_OUT").expect("a directory"));
    let mut d = Dice(4242);
    let mut files: Vec<Vec<u8>> = (0..150).map(|_| made(&mut d)).collect();
    for _ in 0..50 {
        let (w, h, q) = (1 + d.roll(200) as u32, 1 + d.roll(200) as u32, d.roll(101) as u8);
        files.push(encoded(&mut d, w, h, q));
    }
    for path in std::env::var("REVIEW30_FILES").unwrap_or_default().split(':').filter(|p| !p.is_empty()) {
        let data = std::fs::read(path).unwrap();
        let at = data.windows(4).position(|w| w == b"VP8 ").unwrap();
        files.push(data[at + 8..].to_vec());
        let time = |f: &dyn Fn()| (0..10).map(|_| { let s = Instant::now(); f(); s.elapsed() }).min();
        let ours = time(&|| { vp8::Decoder::new(&data[at + 8..]).map(|d| d.lines(|_| ())); });
        let theirs = time(&|| drop(Vp8Decoder::decode_frame(&data[at + 8..])));
        println!("{path}: {ours:?}, image-webp {theirs:?}");
        compare(&data[at + 8..], &mut Tally::default());
    }
    for (n, f) in files.iter().enumerate() {
        let (mut y, mut u, mut v, mut size) = (Vec::new(), Vec::new(), Vec::new(), (0, 0));
        let count = vp8::Decoder::new(f).map(|d| {
            size = (d.width, d.height);
            let mut i = 0;
            d.lines(|l| {
                y.extend(l.luma);
                if i % 2 == 0 {
                    u.extend(&l.blue[0][..size.0.div_ceil(2)]);
                    v.extend(&l.red[0][..size.0.div_ceil(2)]);
                }
                i += 1;
            })
        });
        if count != Some(size.1) || Vp8Decoder::decode_frame(&f[..]).is_err() {
            continue;
        }
        let mut riff = b"RIFF".to_vec();
        let even = f.len().next_multiple_of(2);
        riff.extend((even as u32 + 12).to_le_bytes());
        riff.extend(b"WEBPVP8 ");
        riff.extend((f.len() as u32).to_le_bytes());
        riff.extend(f);
        riff.resize(20 + even, 0);
        // Without a scale, which the other program might apply.
        riff[27] &= 0x3f;
        riff[29] &= 0x3f;
        std::fs::write(dir.join(format!("{n}.webp")), riff).unwrap();
        std::fs::write(dir.join(format!("{n}.yuv")), [y, u, v].concat()).unwrap();
    }
}
