use super::*;
use std::time::Duration;

const W: u32 = 16;
const H: u32 = 12;

/// A frame of a test animation: where it is, how it is disposed of, and its
/// pixels as indices into [`COLORS`] (7 is clear where the format has a clear
/// colour).
#[derive(Clone)]
pub struct Spec {
    x: u32,
    y: u32,
    w: u32,
    h: u32,
    dispose: Dispose,
    /// Drawn over what is below, not instead of it.
    pub over: bool,
    delay_ms: u32,
    cells: Vec<u8>,
}

const COLORS: [[u8; 3]; 8] =
    [[0, 0, 0], [255, 0, 0], [0, 255, 0], [0, 0, 255], [255, 255, 0], [0, 255, 255], [255, 0, 255], [9, 9, 9]];

fn rgba(i: u8, clear: bool) -> [u8; 4] {
    if clear && i == 7 {
        [0; 4]
    } else {
        let c = COLORS[usize::from(i)];
        [c[0], c[1], c[2], 255]
    }
}

/// Small deterministic numbers.
struct Lcg(u64);
impl Lcg {
    fn next(&mut self, below: u32) -> u32 {
        self.0 = self.0.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
        ((self.0 >> 33) as u32) % below
    }
}

pub fn specs(seed: u64, count: usize, first_whole: bool, clear: bool) -> Vec<Spec> {
    let mut r = Lcg(seed);
    (0..count)
        .map(|i| {
            let whole = i == 0 && first_whole;
            let (w, h) = if whole { (W, H) } else { (1 + r.next(W), 1 + r.next(H)) };
            let (x, y) = if whole { (0, 0) } else { (r.next(W - w + 1), r.next(H - h + 1)) };
            let colors = if clear { 8 } else { 7 };
            let cells = (0..w * h).map(|_| r.next(colors) as u8).collect();
            let dispose = [Dispose::Keep, Dispose::Background, Dispose::Previous][r.next(3) as usize];
            Spec { x, y, w, h, dispose, over: clear, delay_ms: 20 + r.next(300), cells }
        })
        .collect()
}

/// What each frame looks like, as RGBA with transparent black for nothing.
fn expected(specs: &[Spec], clear: bool) -> Vec<Vec<u8>> {
    let mut canvas = vec![[0u8; 4]; (W * H) as usize];
    let mut shown = Vec::new();
    for (i, s) in specs.iter().enumerate() {
        let before = canvas.clone();
        for y in 0..s.h {
            for x in 0..s.w {
                let px = rgba(s.cells[(y * s.w + x) as usize], clear);
                let at = ((s.y + y) * W + s.x + x) as usize;
                if !s.over || px[3] != 0 {
                    canvas[at] = px;
                }
            }
        }
        shown.push(canvas.as_flattened().to_vec());
        match s.dispose {
            Dispose::Keep => {}
            Dispose::Background => {
                for y in 0..s.h {
                    for x in 0..s.w {
                        canvas[((s.y + y) * W + s.x + x) as usize] = [0; 4];
                    }
                }
            }
            // The first frame has nothing before it.
            Dispose::Previous if i == 0 => canvas = vec![[0; 4]; (W * H) as usize],
            Dispose::Previous => canvas = before,
        }
    }
    shown
}

pub fn gif_file(specs: &[Spec], plays: Option<u16>, clear: bool) -> Vec<u8> {
    let mut out = Vec::new();
    let palette: Vec<u8> = COLORS.iter().flatten().copied().collect();
    {
        let mut e = ::gif::Encoder::new(&mut out, W as u16, H as u16, &palette).unwrap();
        if let Some(n) = plays {
            e.set_repeat(if n == 0 { ::gif::Repeat::Infinite } else { ::gif::Repeat::Finite(n - 1) }).unwrap();
        }
        for s in specs {
            let frame = ::gif::Frame {
                left: s.x as u16,
                top: s.y as u16,
                width: s.w as u16,
                height: s.h as u16,
                delay: (s.delay_ms / 10) as u16,
                dispose: match s.dispose {
                    Dispose::Keep => ::gif::DisposalMethod::Keep,
                    Dispose::Background => ::gif::DisposalMethod::Background,
                    Dispose::Previous => ::gif::DisposalMethod::Previous,
                },
                transparent: clear.then_some(7),
                buffer: std::borrow::Cow::Borrowed(&s.cells),
                ..::gif::Frame::default()
            };
            e.write_frame(&frame).unwrap();
        }
    }
    out
}

pub fn apng_file(specs: &[Spec], plays: u32) -> Vec<u8> {
    let mut out = Vec::new();
    {
        let mut e = ::png::Encoder::new(&mut out, W, H);
        e.set_color(::png::ColorType::Rgba);
        e.set_depth(::png::BitDepth::Eight);
        e.set_animated(specs.len() as u32, plays).unwrap();
        let mut w = e.write_header().unwrap();
        for s in specs {
            w.set_frame_delay((s.delay_ms) as u16, 1000).unwrap();
            w.set_frame_position(0, 0).unwrap();
            w.set_frame_dimension(s.w, s.h).unwrap();
            w.set_frame_position(s.x, s.y).unwrap();
            w.set_dispose_op(match s.dispose {
                Dispose::Keep => ::png::DisposeOp::None,
                Dispose::Background => ::png::DisposeOp::Background,
                Dispose::Previous => ::png::DisposeOp::Previous,
            })
            .unwrap();
            w.set_blend_op(if s.over { ::png::BlendOp::Over } else { ::png::BlendOp::Source }).unwrap();
            let data: Vec<u8> = s.cells.iter().flat_map(|i| rgba(*i, true)).collect();
            w.write_image_data(&data).unwrap();
        }
        w.finish().unwrap();
    }
    out
}

fn riff_chunk(out: &mut Vec<u8>, kind: &[u8; 4], body: &[u8]) {
    out.extend_from_slice(kind);
    out.extend_from_slice(&(body.len() as u32).to_le_bytes());
    out.extend_from_slice(body);
    if body.len() % 2 == 1 {
        out.push(0);
    }
}

pub fn webp_file(specs: &[Spec], plays: u16) -> Vec<u8> {
    let mut out = b"RIFF\0\0\0\0WEBP".to_vec();
    let mut head = vec![0x12, 0, 0, 0];
    head.extend_from_slice(&(W - 1).to_le_bytes()[..3]);
    head.extend_from_slice(&(H - 1).to_le_bytes()[..3]);
    riff_chunk(&mut out, b"VP8X", &head);
    let mut anim = vec![0; 4];
    anim.extend_from_slice(&plays.to_le_bytes());
    riff_chunk(&mut out, b"ANIM", &anim);
    for s in specs {
        let data: Vec<u8> = s.cells.iter().flat_map(|i| rgba(*i, true)).collect();
        let mut file = Vec::new();
        image_webp::WebPEncoder::new(&mut file).encode(&data, s.w, s.h, image_webp::ColorType::Rgba8).unwrap();
        // The VP8L chunk of that file.
        let at = file.windows(4).position(|w| w == b"VP8L").unwrap();
        let len = u32::from_le_bytes(file[at + 4..at + 8].try_into().unwrap()) as usize;
        let mut body = Vec::new();
        body.extend_from_slice(&(s.x / 2).to_le_bytes()[..3]);
        body.extend_from_slice(&(s.y / 2).to_le_bytes()[..3]);
        body.extend_from_slice(&(s.w - 1).to_le_bytes()[..3]);
        body.extend_from_slice(&(s.h - 1).to_le_bytes()[..3]);
        body.extend_from_slice(&s.delay_ms.to_le_bytes()[..3]);
        body.push(u8::from(s.dispose == Dispose::Background) | u8::from(!s.over) << 1);
        riff_chunk(&mut body, b"VP8L", &file[at + 8..at + 8 + len]);
        riff_chunk(&mut out, b"ANMF", &body);
    }
    let size = (out.len() - 8) as u32;
    out[4..8].copy_from_slice(&size.to_le_bytes());
    out
}

fn open(file: &[u8]) -> (Arc<Index>, Animation) {
    let index = Arc::new(Index::open(file).expect("is an animation"));
    let a = Animation::new(file.to_vec().into(), index.clone(), Scale::FULL);
    (index, a)
}

fn check(file: &[u8], specs: &[Spec], clear: bool, what: &str) {
    let want = expected(specs, clear);
    let (index, mut a) = open(file);
    assert_eq!(index.frames.len(), specs.len(), "{what}");
    // In order, so that frames build on each other.
    for (k, want) in want.iter().enumerate() {
        a.show(k);
        if a.canvas().data[..] != want[..] {
            let d: Vec<_> = (0..(W * H) as usize).filter(|i| a.canvas().data[i * 4..i * 4 + 4] != want[i * 4..i * 4 + 4]).map(|i| (i as u32 % W, i as u32 / W, a.canvas().data[i * 4..i * 4 + 4].to_vec(), want[i * 4..i * 4 + 4].to_vec())).collect();
            panic!("{what}: frame {k} in order: {d:?}\nframes {:?}", specs[..=k].iter().map(|s| (s.x, s.y, s.w, s.h, s.dispose)).collect::<Vec<_>>());
        }
    }
    // From anywhere to anywhere.
    let mut r = Lcg(7);
    for _ in 0..40 {
        let k = r.next(specs.len() as u32) as usize;
        a.show(k);
        assert!(a.canvas().data[..] == want[k][..], "{what}: frame {k} by jumping");
    }
}

#[test]
fn gifs_are_composed_like_the_format_says() {
    for seed in 1..=12 {
        for (first_whole, clear) in [(true, false), (true, true), (false, true), (false, false)] {
            let s = specs(seed, 14, first_whole, clear);
            check(&gif_file(&s, Some(0), clear), &s, clear, &format!("gif {seed} {first_whole} {clear}"));
        }
    }
}

#[test]
fn apngs_are_composed_like_the_format_says() {
    for seed in 1..=12 {
        let mut s = specs(seed, 14, true, true);
        // The format wants the first frame whole.
        s[0].over = false;
        check(&apng_file(&s, 0), &s, true, &format!("apng {seed}"));
    }
}

#[test]
fn webps_are_composed_like_the_format_says() {
    for seed in 1..=6 {
        let mut s = specs(seed, 10, false, true);
        // WebP knows no restoring, and places frames on even pixels.
        for f in &mut s {
            f.x &= !1;
            f.y &= !1;
            if f.dispose == Dispose::Previous {
                f.dispose = Dispose::Keep;
            }
        }
        check(&webp_file(&s, 0), &s, true, &format!("webp {seed}"));
    }
}

#[test]
fn frames_before_a_covering_frame_are_not_decoded() {
    // Frames 1 to 4 are partial; frame 5 replaces everything; then two more.
    let mut s = specs(3, 8, true, true);
    s[5] = Spec { x: 0, y: 0, w: W, h: H, dispose: Dispose::Keep, over: false, delay_ms: 50, cells: vec![2; (W * H) as usize] };
    let file = apng_file(&s, 0);
    let (index, mut a) = open(&file);
    assert!(index.frames[5].covers && !index.frames[4].covers);
    // Make the data of the skipped frames useless: only the rest is read.
    let mut damaged = file.clone();
    for f in &index.frames[1..5] {
        damaged[f.data.start + 20..f.data.end - 8].fill(0xff);
    }
    let (_, mut b) = open(&damaged);
    a.show(0);
    b.show(0);
    a.show(7);
    b.show(7);
    assert!(a.canvas().data[..] == b.canvas().data[..]);
    assert!(a.canvas().data[..] == expected(&s, true)[7][..]);
}

#[test]
fn time_goes_round_and_has_a_floor() {
    let mut s = specs(5, 3, true, false);
    for (f, ms) in s.iter_mut().zip([0, 10, 250]) {
        f.delay_ms = ms;
    }
    let (index, _) = open(&gif_file(&s, Some(0), false));
    // 0 and 10 ms count as 100 ms.
    assert_eq!(index.duration(), 450);
    assert_eq!(index.at(0), (0, Some(100), false));
    assert_eq!(index.at(99), (0, Some(100), false));
    assert_eq!(index.at(100), (1, Some(200), false));
    assert_eq!(index.at(449), (2, Some(450), false));
    assert_eq!(index.at(450), (0, Some(550), false));
    // An hour on, the same as without it.
    assert_eq!(index.at(3_600_000 + 120).0, 1);
    assert_eq!(index.at(3_600_000 + 120).1, Some(3_600_200));
}

#[test]
fn plays_are_counted_as_browsers_count_them() {
    let s = specs(5, 3, true, false);
    // No extension: once. Count n: n repeats after the first play.
    let once = open(&gif_file(&s, None, false)).0;
    assert_eq!(once.plays, Some(1));
    assert_eq!(once.at(10_000), (2, None, true));
    let twice = open(&gif_file(&s, Some(2), false)).0;
    assert_eq!(twice.plays, Some(2));
    let d = twice.duration();
    assert_eq!(twice.at(d + 1).0, 0);
    assert_eq!(twice.at(2 * d - 1), (2, None, true));
    assert_eq!(twice.at(2 * d), (2, None, true));
    assert_eq!(open(&gif_file(&s, Some(0), false)).0.plays, None);
    let mut s = specs(5, 3, true, true);
    s[0].over = false;
    assert_eq!(open(&apng_file(&s, 3)).0.plays, Some(3));
    assert_eq!(open(&apng_file(&s, 0)).0.plays, None);
    assert_eq!(open(&webp_file(&specs(5, 3, false, true), 2)).0.plays, Some(2));
}

#[test]
fn stills_and_one_frame_are_not_animations() {
    let s = specs(1, 1, true, false);
    assert!(Index::open(&gif_file(&s, Some(0), false)).is_none());
    assert!(Index::open(b"").is_none());
    assert!(Index::open(b"GIF89a").is_none());
    assert!(Index::open(b"\x89PNG\r\n\x1a\n").is_none());
    assert!(Index::open(b"RIFF\0\0\0\0WEBP").is_none());
}

#[test]
fn damage_and_hostile_files_do_not_panic_or_hang() {
    let s = specs(2, 6, true, true);
    let mut apng_s = s.clone();
    apng_s[0].over = false;
    let files = [gif_file(&s, Some(0), true), apng_file(&apng_s, 0), webp_file(&specs(2, 4, false, true), 0)];
    for good in files {
        let step = (good.len() / 400).max(1);
        for i in (0..good.len()).step_by(step) {
            let mut flipped = good.clone();
            flipped[i] ^= 1 << (i % 8);
            for data in [&good[..i], &flipped[..]] {
                if let Some(index) = Index::open(data) {
                    let index = Arc::new(index);
                    let mut a = Animation::new(data.to_vec().into(), index.clone(), Scale::new(1, 2));
                    for k in [index.frames.len() - 1, 0, index.frames.len() / 2] {
                        a.show(k);
                    }
                }
            }
        }
    }
}

#[test]
fn thousands_of_tiny_frames_with_no_delay_are_bounded() {
    let mut s = Vec::new();
    for i in 0..20_000u32 {
        s.push(Spec { x: i % W, y: 0, w: 1, h: 1, dispose: Dispose::Keep, over: false, delay_ms: 0, cells: vec![(i % 7) as u8] });
    }
    let file = gif_file(&s, Some(0), false);
    let index = Index::open(&file).unwrap();
    assert_eq!(index.frames.len(), MAX_FRAMES);
    // Every delay is 100 ms.
    assert_eq!(index.duration(), MAX_FRAMES as u64 * 100);
    let mut a = Animation::new(file.into(), Arc::new(index), Scale::FULL);
    let started = std::time::Instant::now();
    let last = a.show(MAX_FRAMES - 1);
    assert!(last.changed.is_some());
    assert!(started.elapsed() < Duration::from_secs(20));
}

#[test]
fn huge_declared_sizes_cost_nothing() {
    let s = specs(2, 3, true, true);
    let mut file = gif_file(&s, Some(0), true);
    // A screen of 65535 x 65535.
    file[6..10].copy_from_slice(&[0xff; 4]);
    if let Some(index) = Index::open(&file) {
        // Refused by the limit on sides, or shown small.
        assert!(index.width <= MAX_SIDE);
    }
    let size = (30_000, 30_000);
    let scale = scale_for(size, (100.0, 100.0));
    assert!(u64::from(scale.of(size.0)) * u64::from(scale.of(size.1)) * 4 <= MAX_CANVAS);
    let size = (32_767, 32_767);
    let scale = scale_for(size, (30_000.0, 30_000.0));
    assert!(u64::from(scale.of(size.0)) * u64::from(scale.of(size.1)) * 4 <= MAX_CANVAS);
}

#[test]
fn reduced_canvas_has_the_size_of_the_scale() {
    let s = specs(4, 6, true, true);
    let file = gif_file(&s, Some(0), true);
    let (_, mut a) = {
        let index = Arc::new(Index::open(&file).unwrap());
        (index.clone(), Animation::new(file.clone().into(), index, Scale::new(1, 2)))
    };
    for k in 0..6 {
        a.show(k);
        assert_eq!((a.canvas().width, a.canvas().height), (W / 2, H / 2));
    }
    assert!(a.bytes() < (W * H * 4) as usize);
}
