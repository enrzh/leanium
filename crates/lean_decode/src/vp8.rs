//! Films in VP8 (RFC 6386), which the system does not decode. Only the program
//! `leanium-decode` calls this, behind its fence.
//!
//! What a picture that stands alone needs is that of `lean_paint`, which has it for
//! WebP: the bits, the coefficients, the predictions and the smoothing. Here is
//! what comes on top for the pictures between: blocks that are taken from one of
//! three earlier pictures, moved by a quarter of a pixel or more. A picture is
//! decoded as a whole and then smoothed, as predictions inside of it want it
//! before that. Damaged data gives a wrong picture, never more.

use std::rc::Rc;

use lean_sys::video::fits;

#[path = "../../lean_paint/src/vp8/mod.rs"]
#[allow(dead_code)]
mod key;

use key::smooth::Edges;
use key::{predict, predict_small, Bits, Coefficients, Neighbour, Room, Segment};
use key::{AC_STEPS, BLOCK_MODES, BLOCK_TREE, CHROMA_TREE, COEFFICIENTS, DC, DC_STEPS, EACH, HE, LUMA_TREE, ROOM, SEGMENT_TREE, TM, UPDATES, VE};

/// Of a block that is taken from another picture: as that one is, moved like a
/// neighbour or anew, or each of its 16 blocks on its own.
const STILL: usize = 5;
const MOVED: usize = 6;
const SPLIT: usize = 7;

/// The trees of pictures between, whose results are those of the others.
const LUMA: [i8; 8] = [-(DC as i8), 2, 4, 6, -(VE as i8), -(HE as i8), -(TM as i8), -(EACH as i8)];
const PARTS: [i8; 6] = [-3, 2, -2, 4, 0, -1];
const SHORT: [i8; 14] = [2, 8, 4, 6, 0, -1, -2, -3, 10, 12, -4, -5, -6, -7];
/// Chances of the modes of small blocks there.
const SMALL: [u8; 9] = [120, 90, 79, 133, 87, 85, 80, 111, 151];
/// By how often the neighbours move alike.
const NEAR: [[u8; 4]; 6] = [[7, 1, 1, 143], [14, 18, 14, 107], [135, 64, 57, 68], [60, 56, 128, 65], [159, 134, 128, 34], [234, 188, 128, 28]];
/// How a small block moves, by the ones to the left and above.
const SUB: [[u8; 3]; 5] = [[147, 136, 18], [106, 145, 1], [179, 121, 1], [223, 1, 34], [208, 1, 1]];

/// Chances of the parts of a vector, down and to the right: whether it is long,
/// its sign, the tree of short ones, and the bits of long ones.
type Vectors = [[u8; 19]; 2];
const VECTORS: Vectors = [
    [162, 128, 225, 146, 172, 147, 214, 39, 156, 128, 129, 132, 75, 145, 178, 206, 239, 254, 254],
    [164, 128, 204, 170, 119, 235, 140, 230, 228, 128, 130, 130, 74, 148, 180, 203, 236, 254, 254],
];
const VECTOR_UPDATES: Vectors = [
    [237, 246, 253, 253, 254, 254, 254, 254, 254, 254, 254, 254, 254, 254, 250, 250, 252, 254, 254],
    [231, 243, 245, 253, 254, 254, 254, 254, 254, 254, 254, 254, 254, 254, 251, 251, 254, 254, 254],
];

/// Weights of six pixels for a place between the third and the fourth, in eighths.
const SIX: [[i32; 6]; 8] = [
    [0, 0, 128, 0, 0, 0],
    [0, -6, 123, 12, -1, 0],
    [2, -11, 108, 36, -8, 1],
    [0, -9, 93, 50, -6, 0],
    [3, -16, 77, 77, -16, 3],
    [0, -6, 50, 93, -9, 0],
    [1, -8, 36, 108, -11, 2],
    [0, -1, 12, 123, -6, 0],
];

/// Down and to the right, in quarters of a pixel.
type Vector = [i16; 2];

/// What is known of a large block, also for those after it and for the next
/// picture.
#[derive(Clone, Copy, Default)]
struct Block {
    /// 0 if it stands alone, else 1 to 3 for the picture it is taken from.
    from: u8,
    mode: u8,
    /// There is something to smooth inside of it.
    inner: bool,
    segment: u8,
    vectors: [Vector; 16],
}

/// One plane, in whole large blocks.
#[derive(Clone, Default)]
struct Plane {
    stride: usize,
    height: usize,
    data: Vec<u8>,
}

/// A decoded picture.
pub(crate) struct Frame {
    width: usize,
    height: usize,
    planes: [Plane; 3],
}

/// The chances that a picture can change for all after it.
#[derive(Clone)]
struct Chances {
    coefficients: Box<[[[[u8; 11]; 3]; 8]; 4]>,
    vectors: Vectors,
    luma: [u8; 4],
    chroma: [u8; 3],
}

impl Default for Chances {
    fn default() -> Chances {
        Chances { coefficients: Box::new(COEFFICIENTS), vectors: VECTORS, luma: [112, 86, 140, 37], chroma: [162, 101, 204] }
    }
}

/// What the head of a picture says for its blocks.
struct Head {
    key: bool,
    /// Pictures are taken from with six weights, else with two, and the colours
    /// only by whole pixels.
    six: bool,
    whole: bool,
    /// Reads the segments of the blocks.
    map: Option<[u8; 3]>,
    segments: [Segment; 4],
    simple: bool,
    level: i32,
    sharpness: i32,
    /// How likely a block has coefficients, if some have none.
    full: Option<u8>,
    alone: u8,
    last: u8,
    golden: u8,
}

/// Decodes the pictures of one film in their order.
pub(crate) struct Decoder {
    /// The size that pictures are given out at.
    size: (u32, u32),
    /// The last picture, the golden one and the other one.
    frames: [Option<Rc<Frame>>; 3],
    /// Vectors into the last two of those are the other way round.
    turned: [bool; 4],
    chances: Chances,
    /// Of the segments, as last told: whether there are any, whether they stand
    /// for themselves, and their quantizers and levels.
    segmented: bool,
    absolute: bool,
    quantizers: [i32; 4],
    levels: [i32; 4],
    /// Changes of the level by where a block is from and by its mode, if any.
    changes: Option<[[i32; 4]; 2]>,
    kept_changes: [[i32; 4]; 2],
    columns: usize,
    rows: usize,
    blocks: Vec<Block>,
}

/// A picture that is to be shown.
pub(crate) struct Picture {
    frame: Rc<Frame>,
    size: (u32, u32),
}

impl Decoder {
    /// The pictures are given out at `width` by `height`.
    pub fn open(width: u32, height: u32) -> Option<Decoder> {
        fits(width, height).then(|| Decoder {
            size: (width, height),
            frames: [None, None, None],
            turned: [false; 4],
            chances: Chances::default(),
            segmented: false,
            absolute: false,
            quantizers: [0; 4],
            levels: [0; 4],
            changes: None,
            kept_changes: [[0; 4]; 2],
            columns: 0,
            rows: 0,
            blocks: Vec::new(),
        })
    }

    /// The picture of one sample; `None` if it is damaged, or not to be shown.
    pub fn decode(&mut self, data: &[u8]) -> Option<Picture> {
        let (tag, rest) = data.split_first_chunk::<3>()?;
        let tag = u32::from_le_bytes([tag[0], tag[1], tag[2], 0]);
        let (key, version, shown) = (tag & 1 == 0, tag >> 1 & 7, tag >> 4 & 1 == 1);
        let mut rest = rest;
        if key {
            let (head, after) = rest.split_first_chunk::<7>()?;
            if head[..3] != [0x9d, 0x01, 0x2a] {
                return None;
            }
            let side = |at: usize| usize::from(u16::from_le_bytes([head[at], head[at + 1]]) & 0x3fff);
            self.begin(side(3), side(5))?;
            rest = after;
        }
        let last = self.frames[0].as_ref()?;
        let (width, height) = (last.width, last.height);
        let (first, rest) = rest.split_at_checked((tag >> 5) as usize)?;
        let mut bits = Bits::new(first);
        if key {
            // The colour space, and whether values may be out of bounds: they
            // are always kept in them here.
            bits.number(2);
        }
        let map = self.read_segments(&mut bits);
        let simple = bits.flag();
        let (level, sharpness) = (bits.number(6), bits.number(3));
        self.read_changes(&mut bits);
        let count = 1usize << bits.number(2);
        let (sizes, mut rest) = rest.split_at_checked(3 * (count - 1))?;
        let mut parts = Vec::with_capacity(count);
        for s in sizes.as_chunks::<3>().0 {
            let len = u32::from_le_bytes([s[0], s[1], s[2], 0]) as usize;
            let (part, more) = rest.split_at(len.min(rest.len()));
            parts.push(Bits::new(part));
            rest = more;
        }
        parts.push(Bits::new(rest));
        let segments = self.read_steps(&mut bits, level);

        // Which of the kept pictures this one takes the place of, and which of
        // them that of another one.
        let mut takes = [true; 3];
        let mut copies = [0; 2];
        if !key {
            takes[1] = bits.flag();
            takes[2] = bits.flag();
            for i in 0..2 {
                if !takes[i + 1] {
                    copies[i] = bits.number(2);
                }
            }
            self.turned[2] = bits.flag();
            self.turned[3] = bits.flag();
        }
        let before = (!bits.flag()).then(|| self.chances.clone());
        if !key {
            takes[0] = bits.flag();
        }
        let all = self.chances.coefficients.as_flattened_mut().as_flattened_mut().as_flattened_mut();
        for (chance, update) in all.iter_mut().zip(UPDATES.as_flattened().as_flattened().as_flattened()) {
            if bits.bit(*update) {
                *chance = bits.number(8) as u8;
            }
        }
        let full = bits.flag().then(|| bits.number(8) as u8);
        let mut head = Head {
            key,
            six: version == 0,
            whole: version == 3,
            map,
            segments,
            simple,
            level,
            sharpness,
            full,
            alone: 0,
            last: 0,
            golden: 0,
        };
        if !key {
            [head.alone, head.last, head.golden] = [(); 3].map(|()| bits.number(8) as u8);
            if bits.flag() {
                self.chances.luma = [(); 4].map(|()| bits.number(8) as u8);
            }
            if bits.flag() {
                self.chances.chroma = [(); 3].map(|()| bits.number(8) as u8);
            }
            for (chance, update) in self.chances.vectors.as_flattened_mut().iter_mut().zip(VECTOR_UPDATES.as_flattened()) {
                if bits.bit(*update) {
                    let n = bits.number(7) as u8;
                    *chance = if n == 0 { 1 } else { n << 1 };
                }
            }
        }
        if bits.is_over() {
            // Nothing of it is of use.
            if let Some(before) = before {
                self.chances = before;
            }
            return None;
        }

        let mut frame = Frame::new(width, height)?;
        self.fill(&head, &mut bits, &mut parts, &mut frame);
        self.smooth(&head, &mut frame);
        if let Some(before) = before {
            self.chances = before;
        }
        let frame = Rc::new(frame);
        let old = self.frames.clone();
        for (i, copy) in copies.into_iter().enumerate() {
            match copy {
                1 => self.frames[i + 1].clone_from(&old[0]),
                2 => self.frames[i + 1].clone_from(&old[2 - i]),
                _ => {}
            }
        }
        for (kept, _) in self.frames.iter_mut().zip(takes).filter(|k| k.1) {
            *kept = Some(frame.clone());
        }
        shown.then_some(Picture { frame, size: self.size })
    }

    /// Forgets all, for a picture that stands alone.
    fn begin(&mut self, width: usize, height: usize) -> Option<()> {
        if !fits(width as u32, height as u32) {
            return None;
        }
        let same = self.frames[0].as_ref().is_some_and(|f| (f.width, f.height) == (width, height));
        if !same {
            (self.columns, self.rows) = (width.div_ceil(16), height.div_ceil(16));
            self.blocks = vec![Block::default(); self.columns * self.rows];
            let empty = Rc::new(Frame { width, height, planes: Default::default() });
            self.frames = [Some(empty), None, None];
        }
        self.chances = Chances::default();
        (self.turned, self.absolute) = ([false; 4], false);
        (self.quantizers, self.levels, self.kept_changes) = ([0; 4], [0; 4], [[0; 4]; 2]);
        Some(())
    }

    /// What the head says of segments (section 9.3), and the chances of their
    /// numbers if those come with the blocks.
    fn read_segments(&mut self, bits: &mut Bits) -> Option<[u8; 3]> {
        self.segmented = bits.flag();
        if !self.segmented {
            return None;
        }
        let map = bits.flag();
        if bits.flag() {
            self.absolute = bits.flag();
            self.quantizers = [(); 4].map(|()| bits.change(7));
            self.levels = [(); 4].map(|()| bits.change(6));
        }
        map.then(|| [(); 3].map(|()| if bits.flag() { bits.number(8) as u8 } else { 255 }))
    }

    /// How the smoothing differs between blocks (section 9.6).
    fn read_changes(&mut self, bits: &mut Bits) {
        let some = bits.flag();
        if some && bits.flag() {
            for change in self.kept_changes.as_flattened_mut() {
                if bits.flag() {
                    let n = bits.number(6);
                    *change = if bits.flag() { -n } else { n };
                }
            }
        }
        self.changes = some.then_some(self.kept_changes);
    }

    /// The steps of the coefficients (section 9.6) and the levels.
    fn read_steps(&self, bits: &mut Bits, level: i32) -> [Segment; 4] {
        let base = bits.number(7);
        let [luma_dc, second_dc, second_ac, chroma_dc, chroma_ac] = [(); 5].map(|()| bits.change(4));
        std::array::from_fn(|i| {
            let mut s = Segment::default();
            let (q, l) = match (self.segmented, self.absolute) {
                (false, _) => (base, level),
                (_, true) => (self.quantizers[i], self.levels[i]),
                _ => (base + self.quantizers[i], level + self.levels[i]),
            };
            let q = q.clamp(0, 127);
            let dc = |change: i32| i32::from(DC_STEPS[(q + change).clamp(0, 127) as usize]);
            let ac = |change: i32| i32::from(AC_STEPS[(q + change).clamp(0, 127) as usize]);
            s.quantizer = q;
            s.luma = [dc(luma_dc), ac(0)];
            s.second = [dc(second_dc) * 2, (ac(second_ac) * 155 / 100).max(8)];
            s.chroma = [dc(chroma_dc).min(132), ac(chroma_ac)];
            s.level = l.clamp(0, 63);
            s
        })
    }

    /// Decodes all blocks up to the smoothing.
    fn fill(&mut self, head: &Head, bits: &mut Bits, parts: &mut [Bits], frame: &mut Frame) {
        let mut above = vec![Neighbour::default(); self.columns];
        let mut coefficients = Coefficients { values: [0; 384], used: [0; 24] };
        let count = parts.len();
        for y in 0..self.rows {
            let mut left = Neighbour::default();
            for (x, above) in above.iter_mut().enumerate() {
                let at = y * self.columns + x;
                let segment = match &head.map {
                    Some(chances) => bits.tree(&SEGMENT_TREE, chances) as u8,
                    None => self.blocks[at].segment,
                };
                let empty = head.full.is_some_and(|c| bits.bit(c));
                let mut block = Block { segment, ..Block::default() };
                let (mut modes, mut chroma) = ([0; 16], DC);
                if head.key {
                    chroma = read_key(bits, &mut block, &mut modes, above, &mut left);
                } else if bits.bit(head.alone) {
                    self.read_moved(head, bits, &mut block, x, y);
                } else {
                    block.mode = bits.tree(&LUMA, &self.chances.luma) as u8;
                    if usize::from(block.mode) == EACH {
                        modes = [(); 16].map(|()| bits.tree(&BLOCK_TREE, &SMALL) as u8);
                    }
                    chroma = bits.tree(&CHROMA_TREE, &self.chances.chroma);
                }

                let mode = usize::from(block.mode);
                let whole = mode != EACH && mode != SPLIT;
                let mut filled = false;
                if empty {
                    above.filled[..8].fill(0);
                    left.filled[..8].fill(0);
                    if whole {
                        (above.filled[8], left.filled[8]) = (0, 0);
                    }
                } else {
                    coefficients.values.fill(0);
                    let steps = &head.segments[if self.segmented { usize::from(segment & 3) } else { 0 }];
                    let part = &mut parts[y % count];
                    coefficients.read(part, &self.chances.coefficients, steps, whole, above, &mut left);
                    filled = coefficients.used.iter().any(|u| *u > 0) || whole && above.filled[8] > 0;
                }
                block.inner = !whole || filled;
                self.blocks[at] = block;
                let coefficients = filled.then_some(&mut coefficients);
                if block.from == 0 {
                    draw_alone(frame, x, y, mode, &modes, chroma, coefficients);
                } else if let Some(source) = &self.frames[usize::from(block.from) - 1] {
                    draw_moved(frame, source, head, &block, x, y);
                    if let Some(coefficients) = coefficients {
                        add(frame, x, y, coefficients);
                    }
                }
            }
        }
    }

    /// Reads where a block is taken from and how it has moved (sections 16.3 and
    /// 17).
    fn read_moved(&self, head: &Head, bits: &mut Bits, block: &mut Block, x: usize, y: usize) {
        block.from = match bits.bit(head.last) {
            false => 1,
            true => 2 + u8::from(bits.bit(head.golden)),
        };
        let outside = Block::default();
        let near = |dx: usize, dy: usize| match x >= dx && y >= dy {
            true => &self.blocks[(y - dy) * self.columns + x - dx],
            false => &outside,
        };
        let (above, left, corner) = (near(0, 1), near(1, 0), near(1, 1));
        // The vectors around it that differ, and how much speaks for each.
        let mut found = [[0i16; 2]; 4];
        let mut counts = [0usize; 4];
        let mut last = 0;
        for (other, weight) in [(above, 2), (left, 2), (corner, 1)] {
            if other.from == 0 {
                continue;
            }
            let mut v = other.vectors[15];
            if v == [0; 2] {
                counts[0] += weight;
                continue;
            }
            if self.turned[usize::from(other.from)] != self.turned[usize::from(block.from)] {
                v = v.map(i16::wrapping_neg);
            }
            if last == 0 || v != found[last] {
                last += 1;
                found[last] = v;
            }
            counts[last] += weight;
        }
        if counts[3] > 0 && found[3] == found[1] {
            counts[1] += 1;
        }
        let split = |b: &Block| usize::from(usize::from(b.mode) == SPLIT);
        counts[3] = (split(above) + split(left)) * 2 + split(corner);
        if counts[2] > counts[1] {
            counts.swap(1, 2);
            found.swap(1, 2);
        }
        if counts[1] >= counts[0] {
            found[0] = found[1];
        }
        // No further out than one block beside the picture.
        let bound = |v: i16, at: usize, count: usize| {
            let (at, count) = (at as i32, count as i32);
            i32::from(v).clamp(-64 * at - 64, 64 * (count - 1 - at) + 64) as i16
        };
        let bounded = |v: Vector| [bound(v[0], y, self.rows), bound(v[1], x, self.columns)];
        let chance = |i: usize| NEAR[counts[i].min(5)][i];
        let best = bounded(found[0]);
        block.mode = MOVED as u8;
        if !bits.bit(chance(0)) {
            block.mode = STILL as u8;
        } else if !bits.bit(chance(1)) {
            block.vectors = [bounded(found[1]); 16];
        } else if !bits.bit(chance(2)) {
            block.vectors = [bounded(found[2]); 16];
        } else if !bits.bit(chance(3)) {
            block.vectors = [self.read_vector(bits, best); 16];
        } else {
            block.mode = SPLIT as u8;
            self.read_split(bits, block, above, left, best);
        }
    }

    /// The vectors of a block whose parts move on their own.
    fn read_split(&self, bits: &mut Bits, block: &mut Block, above: &Block, left: &Block, best: Vector) {
        let how = bits.tree(&PARTS, &[110, 111, 150]);
        let part = |i: usize| match how {
            0 => i / 8,
            1 => i % 4 / 2,
            2 => i / 8 * 2 + i % 4 / 2,
            _ => i,
        };
        let mut known = [None; 16];
        for i in 0..16 {
            let v = known[part(i)].unwrap_or_else(|| {
                let left = if i % 4 == 0 { left.vectors[i + 3] } else { block.vectors[i - 1] };
                let above = if i < 4 { above.vectors[i + 12] } else { block.vectors[i - 4] };
                let near = match (left == above, left == [0; 2], above == [0; 2]) {
                    (true, true, _) => 4,
                    (true, ..) => 3,
                    (_, _, true) => 2,
                    (_, true, _) => 1,
                    _ => 0,
                };
                let chances = &SUB[near];
                if !bits.bit(chances[0]) {
                    left
                } else if !bits.bit(chances[1]) {
                    above
                } else if !bits.bit(chances[2]) {
                    [0; 2]
                } else {
                    self.read_vector(bits, best)
                }
            });
            known[part(i)] = Some(v);
            block.vectors[i] = v;
        }
    }

    fn read_vector(&self, bits: &mut Bits, best: Vector) -> Vector {
        let mut out = best;
        for (v, chances) in out.iter_mut().zip(&self.chances.vectors) {
            *v = v.wrapping_add(read_number(bits, chances));
        }
        out
    }

    /// Smooths the edges of all blocks (section 15).
    fn smooth(&self, head: &Head, frame: &mut Frame) {
        if head.level == 0 {
            return;
        }
        for (at, block) in self.blocks.iter().enumerate() {
            let (x, y) = (at % self.columns, at / self.columns);
            let mut level = head.segments[if self.segmented { usize::from(block.segment & 3) } else { 0 }].level;
            if let Some([by_source, by_mode]) = &self.changes {
                level += by_source[usize::from(block.from & 3)];
                level += match usize::from(block.mode) {
                    EACH => by_mode[0],
                    STILL => by_mode[1],
                    MOVED => by_mode[2],
                    SPLIT => by_mode[3],
                    _ => 0,
                };
            }
            let Some(edges) = Edges::new(level.clamp(0, 63), head.sharpness, head.key) else {
                continue;
            };
            let planes = if head.simple { 1 } else { 3 };
            for (i, plane) in frame.planes.iter_mut().take(planes).enumerate() {
                let size = if i == 0 { 16 } else { 8 };
                let place = y * size * plane.stride + x * size;
                let near = (x > 0, y > 0);
                match (head.simple, i) {
                    (true, _) => edges.simple(&mut plane.data, place, plane.stride, near, block.inner),
                    (_, 0) => edges.normal::<16>(&mut plane.data, place, plane.stride, near, block.inner),
                    _ => edges.normal::<8>(&mut plane.data, place, plane.stride, near, block.inner),
                }
            }
        }
    }
}

/// The modes of a block in a picture that stands alone. Returns that of the
/// colours.
fn read_key(bits: &mut Bits, block: &mut Block, modes: &mut [u8; 16], above: &mut Neighbour, left: &mut Neighbour) -> usize {
    let luma = bits.tree(&LUMA_TREE, &[145, 156, 163, 128]);
    block.mode = luma as u8;
    if luma == EACH {
        for (i, m) in modes.iter_mut().enumerate() {
            let (x, y) = (i % 4, i / 4);
            let chances = &BLOCK_MODES[usize::from(above.modes[x])][usize::from(left.modes[y])];
            let mode = bits.tree(&BLOCK_TREE, chances) as u8;
            (*m, above.modes[x], left.modes[y]) = (mode, mode, mode);
        }
    } else {
        (above.modes, left.modes) = ([luma as u8; 4], [luma as u8; 4]);
    }
    bits.tree(&CHROMA_TREE, &[142, 114, 183])
}

/// One part of a vector.
fn read_number(bits: &mut Bits, chances: &[u8; 19]) -> i16 {
    let mut n = 0i16;
    if bits.bit(chances[0]) {
        for i in [0, 1, 2, 9, 8, 7, 6, 5, 4] {
            n += i16::from(bits.bit(chances[9 + i])) << i;
        }
        // A long one has at least 8, so this need not be said without more.
        if n & !15 == 0 || bits.bit(chances[12]) {
            n += 8;
        }
    } else {
        n = bits.tree(&SHORT, &chances[2..9]) as i16;
    }
    if n != 0 && bits.bit(chances[1]) {
        n = -n;
    }
    n
}

impl Plane {
    fn new(stride: usize, height: usize) -> Option<Plane> {
        let mut data = Vec::new();
        data.try_reserve_exact(stride * height).ok()?;
        data.resize(stride * height, 0);
        Some(Plane { stride, height, data })
    }

    /// A block with what is around it, as in `lean_paint`: outside of the picture
    /// all is 127 above and 129 to the left.
    fn room(&self, x: usize, y: usize, size: usize) -> Room {
        let mut room = [0; ROOM * 17];
        let at = y * size * self.stride + x * size;
        let above = (y > 0).then(|| &self.data[at - self.stride..]);
        room[0] = match (y, x) {
            (0, _) => 127,
            (_, 0) => 129,
            _ => self.data[at - self.stride - 1],
        };
        match above {
            Some(above) => {
                room[1..=size].copy_from_slice(&above[..size]);
                let is_last = (x + 1) * size >= self.stride;
                let more: [u8; 4] = std::array::from_fn(|i| above[if is_last { size - 1 } else { size + i }]);
                for line in [0, 4, 8, 12] {
                    room[line * ROOM + size + 1..][..4].copy_from_slice(&more);
                }
            }
            None => {
                room[1..=size].fill(127);
                for line in [0, 4, 8, 12] {
                    room[line * ROOM + size + 1..][..4].fill(127);
                }
            }
        }
        for (i, line) in room.as_chunks_mut::<ROOM>().0.iter_mut().skip(1).take(size).enumerate() {
            line[0] = if x == 0 { 129 } else { self.data[at + i * self.stride - 1] };
        }
        room
    }

    fn put(&mut self, x: usize, y: usize, size: usize, room: &Room) {
        let at = y * size * self.stride + x * size;
        for (i, line) in room.as_chunks::<ROOM>().0.iter().skip(1).take(size).enumerate() {
            self.data[at + i * self.stride..][..size].copy_from_slice(&line[1..=size]);
        }
    }

    /// Takes `N` by `N` pixels from another picture, where a vector in eighths of a
    /// pixel leads from the place `x`, `y`, to that place. What lies outside is
    /// as the edge.
    fn take<const N: usize>(&mut self, from: &Plane, (x, y): (usize, usize), v: [i32; 2], six: bool) {
        // Two pixels before and three after.
        const SIDE: usize = 21;
        let (left, top) = (x as i32 + (v[1] >> 3) - 2, y as i32 + (v[0] >> 3) - 2);
        let part = [(v[0] & 7) as usize, (v[1] & 7) as usize];
        let need = N + 5;
        let mut near = [[0u8; SIDE]; SIDE];
        let (width, height) = (from.stride as i32, from.height as i32);
        if width == 0 || height == 0 {
            return;
        }
        let inside = left >= 0 && left + need as i32 <= width;
        for (i, line) in near.iter_mut().take(need).enumerate() {
            let row = (top + i as i32).clamp(0, height - 1) as usize * from.stride;
            if inside {
                line[..need].copy_from_slice(&from.data[row + left as usize..][..need]);
            } else {
                let row = &from.data[row..][..from.stride];
                for (k, p) in line.iter_mut().take(need).enumerate() {
                    *p = row[(left + k as i32).clamp(0, width - 1) as usize];
                }
            }
        }
        if part[1] != 0 {
            let w = weights(part[1], six);
            for line in near.iter_mut().take(need) {
                let old = *line;
                for k in 0..N {
                    line[k + 2] = mean([old[k], old[k + 1], old[k + 2], old[k + 3], old[k + 4], old[k + 5]], w);
                }
            }
        }
        for i in 0..N {
            let to = &mut self.data[(y + i) * self.stride + x..][..N];
            if part[0] == 0 {
                to.copy_from_slice(&near[i + 2][2..2 + N]);
                continue;
            }
            let w = weights(part[0], six);
            let lines: [&[u8; SIDE]; 6] = std::array::from_fn(|k| &near[i + k]);
            for (k, p) in to.iter_mut().enumerate() {
                *p = mean(lines.map(|l| l[k + 2]), w);
            }
        }
    }
}

fn weights(part: usize, six: bool) -> [i32; 6] {
    match six {
        true => SIX[part],
        false => [0, 0, 128 - 16 * part as i32, 16 * part as i32, 0, 0],
    }
}

#[inline]
fn mean(pixels: [u8; 6], weights: [i32; 6]) -> u8 {
    let mut sum = 64;
    for i in 0..6 {
        sum += i32::from(pixels[i]) * weights[i];
    }
    (sum >> 7).clamp(0, 255) as u8
}

impl Frame {
    fn new(width: usize, height: usize) -> Option<Frame> {
        let (columns, rows) = (width.div_ceil(16), height.div_ceil(16));
        let small = || Plane::new(columns * 8, rows * 8);
        Some(Frame { width, height, planes: [Plane::new(columns * 16, rows * 16)?, small()?, small()?] })
    }
}

/// Draws a block that needs no other picture.
fn draw_alone(frame: &mut Frame, x: usize, y: usize, luma: usize, modes: &[u8; 16], chroma: usize, mut coefficients: Option<&mut Coefficients>) {
    let [plane, colours @ ..] = &mut frame.planes;
    let mut room = plane.room(x, y, 16);
    if luma != EACH {
        predict(&mut room, 16, luma, y > 0, x > 0);
    }
    for (i, mode) in modes.iter().enumerate() {
        let at = (1 + i / 4 * 4) * ROOM + 1 + i % 4 * 4;
        if luma == EACH {
            predict_small(&mut room, at, *mode);
        }
        if let Some(c) = &mut coefficients {
            c.add(i, &mut room, at);
        }
    }
    plane.put(x, y, 16, &room);
    for (plane, first) in colours.iter_mut().zip([16, 20]) {
        let mut room = plane.room(x, y, 8);
        predict(&mut room, 8, chroma, y > 0, x > 0);
        if let Some(c) = &mut coefficients {
            (0..4).for_each(|i| c.add(first + i, &mut room, (1 + i / 2 * 4) * ROOM + 1 + i % 2 * 4));
        }
        plane.put(x, y, 8, &room);
    }
}

/// Takes a block from another picture.
fn draw_moved(frame: &mut Frame, source: &Frame, head: &Head, block: &Block, x: usize, y: usize) {
    let [luma, colours @ ..] = &mut frame.planes;
    let [from, from_colours @ ..] = &source.planes;
    let eighths = |v: Vector| v.map(|n| i32::from(n) * 2);
    // A pixel of colour is two of the others wide, so a quarter there is an
    // eighth here.
    let whole = |v: [i32; 2]| if head.whole { v.map(|n| n & !7) } else { v };
    if usize::from(block.mode) != SPLIT {
        let v = block.vectors[0];
        luma.take::<16>(from, (16 * x, 16 * y), eighths(v), head.six);
        for (plane, from) in colours.iter_mut().zip(from_colours) {
            plane.take::<8>(from, (8 * x, 8 * y), whole(v.map(i32::from)), head.six);
        }
        return;
    }
    for (i, v) in block.vectors.iter().enumerate() {
        luma.take::<4>(from, (16 * x + i % 4 * 4, 16 * y + i / 4 * 4), eighths(*v), head.six);
    }
    for i in 0..4 {
        // The mean of the four blocks that have the same place.
        let first = i / 2 * 8 + i % 2 * 2;
        let all = [first, first + 1, first + 4, first + 5].map(|k| block.vectors[k]);
        let mean = |side: usize| {
            let sum: i32 = all.iter().map(|v| i32::from(v[side])).sum();
            (if sum < 0 { sum - 2 } else { sum + 2 }) / 4
        };
        let v = whole([mean(0), mean(1)]);
        for (plane, from) in colours.iter_mut().zip(from_colours) {
            plane.take::<4>(from, (8 * x + i % 2 * 4, 8 * y + i / 2 * 4), v, head.six);
        }
    }
}

/// Adds what a block differs from where it was taken.
fn add(frame: &mut Frame, x: usize, y: usize, coefficients: &mut Coefficients) {
    for (plane, (size, first)) in frame.planes.iter_mut().zip([(16, 0), (8, 16), (8, 20)]) {
        let small = size / 4;
        if coefficients.used[first..first + small * small].iter().all(|u| *u == 0) {
            continue;
        }
        let mut room = plane.room(x, y, size);
        let at = y * size * plane.stride + x * size;
        for (i, line) in room.as_chunks_mut::<ROOM>().0.iter_mut().skip(1).take(size).enumerate() {
            line[1..=size].copy_from_slice(&plane.data[at + i * plane.stride..][..size]);
        }
        for i in 0..small * small {
            coefficients.add(first + i, &mut room, (1 + i / small * 4) * ROOM + 1 + i % small * 4);
        }
        plane.put(x, y, size, &room);
    }
}

impl Picture {
    /// Width, height and opaque RGBA rows from the top.
    pub fn rgba(&self) -> Option<(u32, u32, Vec<u8>)> {
        let frame = &*self.frame;
        let (width, height) = (self.size.0 as usize, self.size.1 as usize);
        let mut out = Vec::new();
        out.try_reserve_exact(width * height * 4).ok()?;
        let [luma, blue, red] = &frame.planes;
        let across = places(width, frame.width);
        let down = places(height, frame.height);
        let same = (width, height) == (frame.width, frame.height);
        for &(y, next, part) in &down {
            let line = |plane: &'_ Plane, y: usize| -> std::ops::Range<usize> { y * plane.stride..(y + 1) * plane.stride };
            let (upper, lower) = (&luma.data[line(luma, y)], &luma.data[line(luma, next)]);
            let (blues, reds) = (&blue.data[line(blue, y / 2)], &red.data[line(red, y / 2)]);
            for &(x, beside, share) in &across {
                let l = if same {
                    i32::from(upper[x])
                } else {
                    let mix = |a: u8, b: u8, part: i32| i32::from(a) * (256 - part) + i32::from(b) * part;
                    let (a, b) = (mix(upper[x], upper[beside], share), mix(lower[x], lower[beside], share));
                    (a * (256 - part) + b * part + (1 << 15)) >> 16
                };
                out.extend(pixel(l, blues[x / 2].into(), reds[x / 2].into()));
            }
        }
        Some((self.size.0, self.size.1, out))
    }
}

/// For each of `count` places the pixel of `have` that it is on, the next one, and
/// how far it is on the way there, in 256ths.
fn places(count: usize, have: usize) -> Vec<(usize, usize, i32)> {
    let last = have.saturating_sub(1);
    let place = |i: usize| {
        // The middle of one lies over the middle of the other.
        let at = ((2 * i as i64 + 1) * have as i64 * 128 / count.max(1) as i64 - 128).max(0) as usize;
        let first = (at / 256).min(last);
        (first, (first + 1).min(last), if first == last { 0 } else { (at % 256) as i32 })
    };
    (0..count).map(place).collect()
}

/// By BT.601, as VP8 has no other.
fn pixel(luma: i32, blue: i32, red: i32) -> [u8; 4] {
    let (l, b, r) = (76_309 * (luma - 16), blue - 128, red - 128);
    let to = |v: i32| ((v + (1 << 15)) >> 16).clamp(0, 255) as u8;
    [to(l + 104_597 * r), to(l - 25_675 * b - 53_279 * r), to(l + 132_201 * b), 255]
}

#[cfg(test)]
impl Picture {
    /// The planes one after the other, without what is beside the picture.
    fn planes(&self) -> Vec<u8> {
        let (w, h) = (self.frame.width, self.frame.height);
        let sizes = [(w, h), (w.div_ceil(2), h.div_ceil(2)), (w.div_ceil(2), h.div_ceil(2))];
        let planes = self.frame.planes.iter().zip(sizes);
        planes.flat_map(|(p, (w, h))| p.data.chunks(p.stride.max(1)).take(h).flat_map(move |l| &l[..w])).copied().collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 40 pictures of 100 x 76 pixels that move, in the container IVF.
    const FILM: &[u8] = include_bytes!("../tests/data/moves.ivf");
    /// Of all its planes, as FFmpeg decodes them.
    const FILM_SUM: u64 = 4_717_292_065_718_887_559;

    fn frames(film: &[u8]) -> Vec<&[u8]> {
        let mut rest = film.get(32..).unwrap_or_default();
        let mut out = Vec::new();
        while let Some((head, after)) = rest.split_first_chunk::<12>() {
            let len = u32::from_le_bytes([head[0], head[1], head[2], head[3]]) as usize;
            let (one, after) = after.split_at(len.min(after.len()));
            out.push(one);
            rest = after;
        }
        out
    }

    /// FNV-1a.
    fn sum(data: &[u8]) -> u64 {
        data.iter().fold(0xcbf2_9ce4_8422_2325, |h, b| (h ^ u64::from(*b)).wrapping_mul(0x100_0000_01b3))
    }

    /// Compares with another decoder: the film, and its pictures as raw planes,
    /// are named by the environment.
    #[test]
    fn as_another_decoder_has_it() {
        let (Ok(film), Ok(planes)) = (std::env::var("VP8_FILM"), std::env::var("VP8_PLANES")) else { return };
        let (film, planes) = (std::fs::read(film).unwrap(), std::fs::read(planes).unwrap());
        let mut decoder = Decoder::open(64, 64).unwrap();
        let (mut at, mut count) = (0, 0);
        let begun = std::time::Instant::now();
        for (i, data) in frames(&film).iter().enumerate() {
            let Some(picture) = decoder.decode(data) else { continue };
            let own = picture.planes();
            let other = &planes[at..at + own.len()];
            let wrong = own.iter().zip(other).position(|(a, b)| a != b);
            assert_eq!(wrong, None, "picture {i} of {} x {}", picture.frame.width, picture.frame.height);
            at += own.len();
            count += 1;
        }
        assert_eq!(at, planes.len());
        println!("{count} pictures, {:?}", begun.elapsed());
    }

    #[test]
    fn a_film_that_moves() {
        let mut decoder = Decoder::open(100, 76).unwrap();
        let mut all = Vec::new();
        for data in frames(FILM) {
            if let Some(picture) = decoder.decode(data) {
                all.extend(picture.planes());
            }
        }
        assert_eq!(all.len(), 40 * (100 * 76 + 2 * 50 * 38));
        assert_eq!(sum(&all), FILM_SUM);
    }

    #[test]
    fn pictures_are_made_larger_and_smaller() {
        for (w, h) in [(100, 76), (50, 38), (333, 7), (1, 1)] {
            let mut decoder = Decoder::open(w, h).unwrap();
            let (width, height, pixels) = decoder.decode(frames(FILM)[0]).unwrap().rgba().unwrap();
            assert_eq!((width, height, pixels.len()), (w, h, (w * h * 4) as usize));
            assert!(pixels.as_chunks::<4>().0.iter().all(|p| p[3] == 255));
        }
        assert_eq!(pixel(16, 128, 128), [0, 0, 0, 255]);
        assert_eq!(pixel(235, 128, 128), [255, 255, 255, 255]);
        assert_eq!(pixel(81, 90, 240), [254, 0, 0, 255]);
    }

    #[test]
    fn damage_never_panics() {
        let all = frames(FILM);
        assert!(Decoder::open(8, 8).unwrap().decode(all[1]).is_none(), "nothing to begin with");
        let mut seed = 7u64;
        let mut next = || {
            seed = seed.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1);
            (seed >> 33) as usize
        };
        for _ in 0..60 {
            let mut decoder = Decoder::open(64, 48).unwrap();
            for data in all.iter().take(12) {
                let mut data = data.to_vec();
                for _ in 0..next() % 4 {
                    let at = next() % data.len();
                    data[at] = next() as u8;
                }
                data.truncate(data.len() - next() % 20 * usize::from(next() % 3 == 0));
                if let Some(picture) = decoder.decode(&data) {
                    assert!(picture.rgba().is_some());
                }
            }
        }
    }
}
