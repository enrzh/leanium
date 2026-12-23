//! Lossy WebP pictures, a few rows at a time.
//!
//! They are single key frames of VP8 (RFC 6386). A picture is decoded in rows
//! of blocks of 16 x 16 pixels. What a row needs of the one before is its last
//! line, before smoothing, for predictions, and eight lines after smoothing.
//! So this keeps 24 lines and not the whole picture, which would take one and
//! a half bytes per pixel.

mod smooth;
mod tables;

use smooth::Edges;
use tables::{AC_STEPS, BLOCK_MODES, COEFFICIENTS, DC_STEPS, UPDATES};

/// Finished lines that are kept for the next row, of each plane. Smoothing
/// changes three of them and reads four, and enlarging the colours needs one
/// more on each side.
const KEPT: usize = 8;

/// Reads bits of different likelihood (section 7).
struct Bits<'a> {
    data: &'a [u8],
    value: u64,
    range: u32,
    /// Bits in `value` besides the eight that are looked at.
    count: i32,
    /// Bytes that were read after the end.
    missing: u32,
}

impl<'a> Bits<'a> {
    fn new(data: &'a [u8]) -> Self {
        Self { data, value: 0, range: 255, count: -8, missing: 0 }
    }

    fn fill(&mut self) {
        if let Some((first, rest)) = self.data.split_first_chunk::<4>() {
            self.value = self.value << 32 | u64::from(u32::from_be_bytes(*first));
            self.count += 32;
            self.data = rest;
            return;
        }
        let byte = self.data.split_first();
        self.missing += u32::from(byte.is_none());
        self.value = self.value << 8 | byte.map_or(0, |(b, _)| u64::from(*b));
        self.data = byte.map_or(&[], |(_, rest)| rest);
        self.count += 8;
    }

    /// One zero after the end may still be meant.
    fn is_over(&self) -> bool {
        self.missing > 1
    }

    /// A bit that is 0 in `chance` of 256 cases.
    #[inline]
    fn bit(&mut self, chance: u8) -> bool {
        if self.count < 0 {
            self.fill();
        }
        let split = 1 + (((self.range - 1) * u32::from(chance)) >> 8);
        let big = u64::from(split) << self.count;
        let one = self.value >= big;
        if one {
            self.range -= split;
            self.value -= big;
        } else {
            self.range = split;
        }
        let shift = self.range.leading_zeros() - 24;
        self.range <<= shift;
        self.count -= shift as i32;
        one
    }

    fn flag(&mut self) -> bool {
        self.bit(128)
    }

    fn number(&mut self, bits: u32) -> i32 {
        (0..bits).fold(0, |n, _| n << 1 | i32::from(self.flag()))
    }

    /// A number with its sign, or 0 if there is none.
    fn change(&mut self, bits: u32) -> i32 {
        if !self.flag() {
            return 0;
        }
        let n = self.number(bits);
        if self.flag() {
            -n
        } else {
            n
        }
    }

    /// Follows a tree. Numbers above 0 are places in it, others results.
    fn tree(&mut self, tree: &[i8], chances: &[u8]) -> usize {
        let mut at = 0;
        loop {
            let next = tree[at + usize::from(self.bit(chances[at / 2]))];
            if next <= 0 {
                return usize::from(next.unsigned_abs());
            }
            at = next as usize;
        }
    }
}

/// How a block follows from the pixels around it. Those of whole blocks come
/// first; with `EACH`, each of the 16 blocks in it has its own.
const DC: usize = 0;
const TM: usize = 1;
const VE: usize = 2;
const HE: usize = 3;
const EACH: usize = 4;
const BLOCK_TREE: [i8; 18] = [0, 2, -1, 4, -2, 6, 8, 12, -3, 10, -5, -6, -4, 14, -7, 16, -8, -9];
const LUMA_TREE: [i8; 8] = [-(EACH as i8), 2, 4, 6, -(DC as i8), -(VE as i8), -(HE as i8), -(TM as i8)];
const CHROMA_TREE: [i8; 6] = [-(DC as i8), 2, -(VE as i8), 4, -(HE as i8), -(TM as i8)];
const SEGMENT_TREE: [i8; 6] = [2, 4, 0, -1, -2, -3];

/// Steps between the values of coefficients: of the constant part and others.
type Steps = [i32; 2];

#[derive(Clone, Copy, Default)]
struct Segment {
    quantizer: i32,
    level: i32,
    luma: Steps,
    /// Those of the constant parts of all luma blocks.
    second: Steps,
    chroma: Steps,
}

/// What the blocks below and to the right need to know of a large block.
#[derive(Clone, Copy, Default)]
struct Neighbour {
    /// Modes of its four outer blocks.
    modes: [u8; 4],
    /// Whether those have coefficients: four of luma, two each of blue and
    /// red, and one of the constant parts.
    filled: [u8; 9],
}

/// A large block without what it looks like.
#[derive(Clone, Copy, Default)]
struct Head {
    segment: u8,
    luma: u8,
    /// Whether there is anything to smooth inside of it.
    inner: bool,
}

/// One of the three planes. `size` is that of a large block in it.
struct Plane {
    size: usize,
    stride: usize,
    /// [`KEPT`] lines, then the lines of the row.
    lines: Vec<u8>,
    /// The last line of the row above as it is before smoothing.
    above: Vec<u8>,
    /// The corner and the column left of the next block, also before that.
    left: [u8; 17],
}

/// A block with the pixels around it: one line above with four more to the
/// right, and a column to the left.
const ROOM: usize = 1 + 16 + 4;
type Room = [u8; ROOM * 17];

impl Plane {
    fn new(size: usize, blocks: usize) -> Self {
        let stride = size * blocks;
        Self {
            size,
            stride,
            lines: vec![0; stride * (KEPT + size)],
            above: vec![127; stride],
            left: [129; 17],
        }
    }

    /// The block in column `x` with its surroundings. Outside of the picture
    /// all is 127 above and 129 to the left.
    fn room(&self, x: usize, top: bool) -> Room {
        let mut room = [0; ROOM * 17];
        let size = self.size;
        room[0] = match (top, x) {
            (true, _) => 127,
            (_, 0) => 129,
            _ => self.left[0],
        };
        let above = &self.above[x * size..];
        room[1..=size].copy_from_slice(&above[..size]);
        let more = above.get(size..size + 4);
        let more = more.map_or([above[size - 1]; 4], |m| [m[0], m[1], m[2], m[3]]);
        // The blocks further down look at the same ones.
        for line in [0, 4, 8, 12] {
            room[line * ROOM + size + 1..][..4].copy_from_slice(if top { &[127; 4] } else { &more });
        }
        for (line, l) in room.as_chunks_mut::<ROOM>().0.iter_mut().skip(1).zip(&self.left[1..]) {
            line[0] = if x == 0 { 129 } else { *l };
        }
        room
    }

    fn put(&mut self, x: usize, room: &Room) {
        let size = self.size;
        self.left[0] = room[size];
        for (y, line) in room.as_chunks::<ROOM>().0.iter().skip(1).take(size).enumerate() {
            self.left[y + 1] = line[size];
            self.lines[(KEPT + y) * self.stride + x * size..][..size].copy_from_slice(&line[1..=size]);
        }
        self.above[x * size..][..size].copy_from_slice(&room[size * ROOM + 1..][..size]);
    }

    /// A line of the picture while `row` is the last one that is decoded.
    fn line(&self, y: usize, row: usize) -> &[u8] {
        &self.lines[(y + KEPT - row * self.size) * self.stride..][..self.stride]
    }

    fn next_row(&mut self) {
        let end = self.lines.len() - KEPT * self.stride;
        self.lines.copy_within(end.., 0);
    }
}

/// A line of luma and the two of blue and red next to it, the nearer first.
pub(crate) struct Line<'a> {
    pub luma: &'a [u8],
    pub blue: [&'a [u8]; 2],
    pub red: [&'a [u8]; 2],
}

/// A picture that is being decoded.
pub(crate) struct Decoder<'a> {
    pub width: usize,
    pub height: usize,
    /// Large blocks.
    columns: usize,
    rows: usize,
    bits: Bits<'a>,
    parts: Vec<Bits<'a>>,
    segments: [Segment; 4],
    segment_chances: Option<[u8; 3]>,
    segmented: bool,
    chances: Box<[[[[u8; 11]; 3]; 8]; 4]>,
    /// How likely a block has coefficients, if some have none.
    full: Option<u8>,
    simple: bool,
    level: i32,
    sharpness: i32,
    /// Changes of the level for all blocks and for those with `EACH`.
    changes: [i32; 2],
    planes: [Plane; 3],
    heads: Vec<Head>,
    above: Vec<Neighbour>,
}

impl<'a> Decoder<'a> {
    /// Reads the head of a `VP8 ` chunk (section 9).
    pub fn new(data: &'a [u8]) -> Option<Self> {
        let (head, rest) = data.split_first_chunk::<10>()?;
        let tag = u32::from_le_bytes([head[0], head[1], head[2], 0]);
        // Only key frames stand alone.
        if tag & 1 != 0 || head[3..6] != [0x9d, 0x01, 0x2a] {
            return None;
        }
        let size = |at: usize| usize::from(u16::from_le_bytes([head[at], head[at + 1]]) & 0x3fff);
        let (width, height) = (size(6), size(8));
        if width == 0 || height == 0 {
            return None;
        }
        let (first, rest) = rest.split_at_checked((tag >> 5) as usize)?;
        let mut bits = Bits::new(first);
        if bits.flag() {
            // An unknown colour space.
            return None;
        }
        let _clamp = bits.flag();
        let segmented = bits.flag();
        let mut segments = [Segment::default(); 4];
        let mut segment_chances = None;
        let mut absolute = true;
        if segmented {
            let map = bits.flag();
            if bits.flag() {
                absolute = bits.flag();
                segments.iter_mut().for_each(|s| s.quantizer = bits.change(7));
                segments.iter_mut().for_each(|s| s.level = bits.change(6));
            }
            if map {
                segment_chances = Some([(); 3].map(|()| if bits.flag() { bits.number(8) as u8 } else { 255 }));
            }
        }
        let simple = bits.flag();
        let level = bits.number(6);
        let sharpness = bits.number(3);
        let mut changes = [0; 2];
        if bits.flag() && bits.flag() {
            // Only the first of each four is for key frames.
            let mut first = || [(); 4].map(|()| bits.change(6))[0];
            changes = [first(), first()];
        }
        let parts = 1 << bits.number(2);
        let (sizes, mut rest) = rest.split_at_checked(3 * (parts - 1))?;
        let mut all = Vec::with_capacity(parts);
        for s in sizes.as_chunks::<3>().0 {
            let len = u32::from_le_bytes([s[0], s[1], s[2], 0]) as usize;
            // Of a file that was cut off, the rest is empty.
            let (part, more) = rest.split_at(len.min(rest.len()));
            all.push(Bits::new(part));
            rest = more;
        }
        all.push(Bits::new(rest));

        let base = bits.number(7);
        let [luma_dc, second_dc, second_ac, chroma_dc, chroma_ac] = [(); 5].map(|()| bits.change(4));
        for s in &mut segments {
            let q = if segmented && absolute { s.quantizer } else { base + s.quantizer };
            let dc = |change: i32| i32::from(DC_STEPS[(q + change).clamp(0, 127) as usize]);
            let ac = |change: i32| i32::from(AC_STEPS[(q + change).clamp(0, 127) as usize]);
            s.luma = [dc(luma_dc), ac(0)];
            s.second = [dc(second_dc) * 2, (ac(second_ac) * 155 / 100).max(8)];
            s.chroma = [dc(chroma_dc).min(132), ac(chroma_ac)];
            s.level = if segmented && absolute { s.level } else { level + s.level }.clamp(0, 63);
        }
        let _keep = bits.flag();
        let mut chances = Box::new(COEFFICIENTS);
        let all_chances = chances.as_flattened_mut().as_flattened_mut().as_flattened_mut();
        let updates = UPDATES.as_flattened().as_flattened().as_flattened();
        for (chance, update) in all_chances.iter_mut().zip(updates) {
            if bits.bit(*update) {
                *chance = bits.number(8) as u8;
            }
        }
        let full = bits.flag().then(|| bits.number(8) as u8);
        if bits.is_over() {
            return None;
        }
        let (columns, rows) = (width.div_ceil(16), height.div_ceil(16));
        Some(Self {
            width,
            height,
            columns,
            rows,
            bits,
            parts: all,
            segments,
            segment_chances,
            segmented,
            chances,
            full,
            simple,
            level,
            sharpness,
            changes,
            planes: [16, 8, 8].map(|size| Plane::new(size, columns)),
            heads: vec![Head::default(); columns],
            above: vec![Neighbour::default(); columns],
        })
    }

    /// Decodes the picture and hands out its lines from the top. Returns how
    /// many there were: fewer than the height if the data ends too soon.
    pub fn lines(mut self, mut out: impl FnMut(Line)) -> usize {
        let half = self.height.div_ceil(2);
        let mut done = 0;
        for row in 0..self.rows {
            if self.row(row).is_none() {
                return done;
            }
            self.smooth(row);
            let last = row + 1 == self.rows;
            // The next row changes three lines of each plane.
            let end = if last { self.height } else { 16 * (row + 1) - 8 };
            for y in done..end {
                let near = y / 2;
                let far = if y % 2 == 0 { near.saturating_sub(1) } else { (near + 1).min(half - 1) };
                let [luma, blue, red] = &self.planes;
                out(Line {
                    luma: &luma.line(y, row)[..self.width],
                    blue: [near, far].map(|y| blue.line(y, row)),
                    red: [near, far].map(|y| red.line(y, row)),
                });
            }
            done = end;
            self.planes.iter_mut().for_each(Plane::next_row);
        }
        done
    }

    /// Decodes a row of large blocks up to the smoothing. `None` if the data
    /// ends in it.
    fn row(&mut self, row: usize) -> Option<()> {
        let part = row % self.parts.len();
        let mut left = Neighbour::default();
        let mut coefficients = Coefficients { values: [0; 384], used: [0; 24] };
        for x in 0..self.columns {
            let above = &mut self.above[x];
            let bits = &mut self.bits;
            let segment = self.segment_chances.map_or(0, |c| bits.tree(&SEGMENT_TREE, &c));
            let empty = self.full.is_some_and(|c| bits.bit(c));
            let luma = bits.tree(&LUMA_TREE, &[145, 156, 163, 128]);
            let mut modes = [luma as u8; 16];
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
            let chroma = bits.tree(&CHROMA_TREE, &[142, 114, 183]);
            if bits.is_over() {
                return None;
            }

            let whole = luma != EACH;
            let mut filled = false;
            if empty {
                // Whether the constant parts are filled says the last block
                // that has them on their own.
                above.filled[..8].fill(0);
                left.filled[..8].fill(0);
                if whole {
                    (above.filled[8], left.filled[8]) = (0, 0);
                }
            } else {
                let bits = &mut self.parts[part];
                coefficients.values.fill(0);
                coefficients.read(bits, &self.chances, &self.segments[segment], whole, above, &mut left);
                if bits.is_over() {
                    return None;
                }
                filled = coefficients.used.iter().any(|u| *u > 0);
            }
            self.heads[x] = Head { segment: segment as u8, luma: luma as u8, inner: !whole || filled };

            let mut room = self.planes[0].room(x, row == 0);
            if whole {
                predict(&mut room, 16, luma, row > 0, x > 0);
            }
            for (i, mode) in modes.iter().enumerate().filter(|_| filled || !whole) {
                let at = (1 + i / 4 * 4) * ROOM + 1 + i % 4 * 4;
                if !whole {
                    predict_small(&mut room, at, *mode);
                }
                if filled {
                    coefficients.add(i, &mut room, at);
                }
            }
            self.planes[0].put(x, &room);
            for (plane, first) in self.planes[1..].iter_mut().zip([16, 20]) {
                let mut room = plane.room(x, row == 0);
                predict(&mut room, 8, chroma, row > 0, x > 0);
                for i in (0..4).filter(|_| filled) {
                    coefficients.add(first + i, &mut room, (1 + i / 2 * 4) * ROOM + 1 + i % 2 * 4);
                }
                plane.put(x, &room);
            }
        }
        Some(())
    }

    /// Smooths the edges of blocks in a row and those to the row above.
    fn smooth(&mut self, row: usize) {
        if self.level == 0 {
            return;
        }
        for (x, head) in self.heads.iter().enumerate() {
            let mut level = if self.segmented { self.segments[usize::from(head.segment)].level } else { self.level };
            level += self.changes[0];
            if usize::from(head.luma) == EACH {
                level += self.changes[1];
            }
            let edges = Edges::new(level.clamp(0, 63), self.sharpness);
            let Some(edges) = edges else { continue };
            let planes = if self.simple { 1 } else { 3 };
            for plane in &mut self.planes[..planes] {
                let at = KEPT * plane.stride + x * plane.size;
                let near = (x > 0, row > 0);
                match (self.simple, plane.size) {
                    (true, _) => edges.simple(&mut plane.lines, at, plane.stride, near, head.inner),
                    (_, 16) => edges.normal::<16>(&mut plane.lines, at, plane.stride, near, head.inner),
                    _ => edges.normal::<8>(&mut plane.lines, at, plane.stride, near, head.inner),
                }
            }
        }
    }
}

/// The coefficients of a large block, 16 for each of its 24 small ones.
struct Coefficients {
    values: [i32; 384],
    /// 0 without any, 1 if only the first is there, 2 for more.
    used: [u8; 24],
}

impl Coefficients {
    fn read(
        &mut self,
        bits: &mut Bits,
        chances: &[[[[u8; 11]; 3]; 8]; 4],
        segment: &Segment,
        whole: bool,
        above: &mut Neighbour,
        left: &mut Neighbour,
    ) {
        // The constant parts of luma blocks are often coded on their own.
        if whole {
            let mut constant = [0; 16];
            let near = above.filled[8] + left.filled[8];
            let end = read_block(bits, &chances[1], 0, near, segment.second, &mut constant);
            (above.filled[8], left.filled[8]) = ((end > 0).into(), (end > 0).into());
            if end > 0 {
                spread(&mut constant);
                for (i, v) in constant.iter().enumerate() {
                    self.values[16 * i] = *v;
                }
            }
        }
        let (first, chances_of_luma) = if whole { (1, &chances[0]) } else { (0, &chances[3]) };
        let luma = (0..16).map(|i| (i, i % 4, i / 4));
        let chroma = (16..24).map(|i| (i, 4 + (i - 16) / 4 * 2 + i % 2, 4 + (i - 16) / 4 * 2 + i % 4 / 2));
        for (i, x, y) in luma.chain(chroma) {
            let (first, chances, steps) = match i {
                0..16 => (first, chances_of_luma, segment.luma),
                _ => (0, &chances[2], segment.chroma),
            };
            let near = above.filled[x] + left.filled[y];
            let Some((block, _)) = self.values[16 * i..].split_first_chunk_mut::<16>() else {
                return;
            };
            let end = read_block(bits, chances, first, near, steps, block);
            (above.filled[x], left.filled[y]) = ((end > first).into(), (end > first).into());
            self.used[i] = match end {
                _ if end > 1 => 2,
                _ => u8::from(end > first || block[0] != 0),
            };
        }
    }

    /// Adds a block to its prediction.
    fn add(&mut self, i: usize, room: &mut Room, at: usize) {
        let Some((block, _)) = self.values[16 * i..].split_first_chunk_mut::<16>() else {
            return;
        };
        match self.used[i] {
            0 => return,
            // All pixels change by the same.
            1 => *block = [(block[0] + 4) >> 3; 16],
            _ => transform(block),
        }
        for (y, change) in block.as_chunks::<4>().0.iter().enumerate() {
            for (p, c) in room[at + y * ROOM..][..4].iter_mut().zip(change) {
                *p = (i32::from(*p) + c).clamp(0, 255) as u8;
            }
        }
    }
}

/// Reads the coefficients of a small block (section 13) from number `first`
/// on. Returns the number after the last one.
fn read_block(bits: &mut Bits, chances: &[[[u8; 11]; 3]; 8], first: usize, near: u8, steps: Steps, out: &mut [i32; 16]) -> usize {
    const BANDS: [usize; 17] = [0, 1, 2, 3, 6, 4, 5, 6, 6, 6, 6, 6, 6, 6, 6, 7, 0];
    const PLACES: [usize; 16] = [0, 1, 4, 8, 5, 2, 3, 6, 9, 12, 13, 10, 7, 11, 14, 15];
    let mut i = first;
    let mut p = &chances[BANDS[i]][usize::from(near)];
    while i < 16 {
        if !bits.bit(p[0]) {
            return i;
        }
        // After a zero comes at least one more.
        while !bits.bit(p[1]) {
            i += 1;
            if i == 16 {
                return 16;
            }
            p = &chances[BANDS[i]][0];
        }
        let mut value = 1;
        let large = bits.bit(p[2]);
        if large {
            value = read_large(bits, p);
        }
        if bits.flag() {
            value = -value;
        }
        out[PLACES[i]] = value * steps[usize::from(i > 0)];
        i += 1;
        p = &chances[BANDS[i]][if large { 2 } else { 1 }];
    }
    16
}

/// A coefficient of 2 or more. Large ones have further bits.
fn read_large(bits: &mut Bits, p: &[u8; 11]) -> i32 {
    const MORE: [(i32, &[u8]); 6] = [
        (5, &[159]),
        (7, &[165, 145]),
        (11, &[173, 148, 140]),
        (19, &[176, 155, 140, 135]),
        (35, &[180, 157, 141, 134, 130]),
        (67, &[254, 254, 243, 230, 196, 177, 153, 140, 133, 130, 129]),
    ];
    if !bits.bit(p[3]) {
        return if bits.bit(p[4]) { 3 + i32::from(bits.bit(p[5])) } else { 2 };
    }
    let kind = if bits.bit(p[6]) {
        let high = usize::from(bits.bit(p[8]));
        2 + 2 * high + usize::from(bits.bit(p[9 + high]))
    } else {
        usize::from(bits.bit(p[7]))
    };
    let (least, chances) = MORE[kind];
    least + chances.iter().fold(0, |n, c| n << 1 | i32::from(bits.bit(*c)))
}

/// Gives the constant parts to their 16 blocks (section 14.3).
fn spread(block: &mut [i32; 16]) {
    let step = |a: i32, b: i32, c: i32, d: i32| {
        let (outer, inner, less, rest) = (a + d, b + c, b - c, a - d);
        [outer + inner, less + rest, outer - inner, rest - less]
    };
    for i in 0..4 {
        let column = step(block[i], block[4 + i], block[8 + i], block[12 + i]);
        (0..4).for_each(|k| block[4 * k + i] = column[k]);
    }
    for row in block.as_chunks_mut::<4>().0 {
        *row = step(row[0], row[1], row[2], row[3]).map(|v| (v + 3) >> 3);
    }
}

/// The inverse of the cosine transform (section 14.4).
fn transform(block: &mut [i32; 16]) {
    // By sqrt(2) times the sine and the cosine of an eighth of a turn. Values
    // of broken pictures need more than 32 bits.
    let sine = |v: i32| ((i64::from(v) * 35_468) >> 16) as i32;
    let cosine = |v: i32| v + ((i64::from(v) * 20_091) >> 16) as i32;
    let step = |a: i32, b: i32, c: i32, d: i32| {
        let (sum, rest) = (a + c, a - c);
        let (less, more) = (sine(b) - cosine(d), cosine(b) + sine(d));
        [sum + more, rest + less, rest - less, sum - more]
    };
    for i in 0..4 {
        let column = step(block[i], block[4 + i], block[8 + i], block[12 + i]);
        (0..4).for_each(|k| block[4 * k + i] = column[k]);
    }
    for row in block.as_chunks_mut::<4>().0 {
        *row = step(row[0], row[1], row[2], row[3]).map(|v| (v + 4) >> 3);
    }
}

/// Predicts a whole block (sections 12.2 and 12.3). `above` and `left` say
/// whether there are blocks.
fn predict(room: &mut Room, size: usize, mode: usize, above: bool, left: bool) {
    let mut top = [0; 16];
    top[..size].copy_from_slice(&room[1..=size]);
    let corner = i32::from(room[0]);
    let lines = room.as_chunks_mut::<ROOM>().0.iter_mut().skip(1).take(size);
    match mode {
        DC => {
            let column: u32 = lines.map(|l| u32::from(l[0])).sum();
            let row: u32 = top.iter().map(|v| u32::from(*v)).sum();
            let n = size as u32;
            let mean = match (above, left) {
                (true, true) => (row + column + n) / (2 * n),
                (true, false) => (row + n / 2) / n,
                (false, true) => (column + n / 2) / n,
                (false, false) => 128,
            };
            room.as_chunks_mut::<ROOM>().0.iter_mut().skip(1).take(size).for_each(|l| l[1..=size].fill(mean as u8));
        }
        VE => lines.for_each(|l| l[1..=size].copy_from_slice(&top[..size])),
        HE => lines.for_each(|l| {
            let v = l[0];
            l[1..=size].fill(v);
        }),
        _ => lines.for_each(|l| {
            let change = i32::from(l[0]) - corner;
            for (p, t) in l[1..=size].iter_mut().zip(&top) {
                *p = (i32::from(*t) + change).clamp(0, 255) as u8;
            }
        }),
    }
}

/// Predicts a block of 4 x 4 pixels at a place in the room.
fn predict_small(room: &mut Room, at: usize, mode: u8) {
    let two = |a: u8, b: u8| (u16::from(a) + u16::from(b)).div_ceil(2) as u8;
    let three = |a: u8, b: u8, c: u8| ((u16::from(a) + 2 * u16::from(b) + u16::from(c) + 2) / 4) as u8;
    // The line above with four more, and all from the lower left on.
    let a: [u8; 8] = std::array::from_fn(|i| room[at - ROOM + i]);
    let l: [u8; 4] = std::array::from_fn(|i| room[at + i * ROOM - 1]);
    let e = [l[3], l[2], l[1], l[0], room[at - ROOM - 1], a[0], a[1], a[2], a[3]];
    let of_two = |v: &[u8], i: usize| two(v[i], v[i + 1]);
    let of_three = |v: &[u8], i: usize| three(v[i], v[i + 1], v[i + 2]);
    let four = |first: usize, f: &dyn Fn(usize) -> u8| -> [u8; 4] { std::array::from_fn(|i| f(first + i)) };
    let lines: [[u8; 4]; 4] = match mode {
        // The mean of all.
        0 => {
            let sum: u16 = a[..4].iter().chain(&l).map(|v| u16::from(*v)).sum();
            [[((sum + 4) / 8) as u8; 4]; 4]
        }
        // As the gradient goes on.
        1 => std::array::from_fn(|y| {
            let change = i16::from(l[y]) - i16::from(e[4]);
            std::array::from_fn(|x| (i16::from(a[x]) + change).clamp(0, 255) as u8)
        }),
        // Down.
        2 => [[three(e[4], a[0], a[1]), of_three(&a, 0), of_three(&a, 1), of_three(&a, 2)]; 4],
        // To the right.
        3 => [three(e[4], l[0], l[1]), of_three(&l, 0), of_three(&l, 1), three(l[2], l[3], l[3])].map(|v| [v; 4]),
        // Down to the left.
        4 => std::array::from_fn(|y| four(y, &|i| if i < 6 { of_three(&a, i) } else { three(a[6], a[7], a[7]) })),
        // Down to the right.
        5 => std::array::from_fn(|y| four(3 - y, &|i| of_three(&e, i))),
        // Further down than to the right.
        6 => {
            let (even, odd) = (four(4, &|i| of_two(&e, i)), four(3, &|i| of_three(&e, i)));
            let next = |first: u8, line: [u8; 4]| [first, line[0], line[1], line[2]];
            [even, odd, next(of_three(&e, 2), even), next(of_three(&e, 1), odd)]
        }
        // Further down than to the left.
        7 => {
            let (even, odd) = (four(0, &|i| of_two(&a, i)), four(0, &|i| of_three(&a, i)));
            let next = |line: [u8; 4], last: u8| [line[1], line[2], line[3], last];
            [even, odd, next(even, of_three(&a, 4)), next(odd, of_three(&a, 5))]
        }
        // Further to the right than down.
        8 => {
            let mut lines = [[of_two(&e, 3), of_three(&e, 3), of_three(&e, 4), of_three(&e, 5)]; 4];
            for y in 1..4 {
                lines[y] = [of_two(&e, 3 - y), of_three(&e, 3 - y), lines[y - 1][0], lines[y - 1][1]];
            }
            lines
        }
        // To the right and up.
        _ => {
            let near = [two(l[0], l[1]), of_three(&l, 0), two(l[1], l[2]), of_three(&l, 1), two(l[2], l[3]), three(l[2], l[3], l[3])];
            std::array::from_fn(|y| four(2 * y, &|i| near.get(i).copied().unwrap_or(l[3])))
        }
    };
    for (y, line) in lines.iter().enumerate() {
        room[at + y * ROOM..][..4].copy_from_slice(line);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use image_webp::vp8::Vp8Decoder;

    /// Compares with a decoder that keeps the whole picture. Returns whether
    /// there is one at all.
    fn compare(data: &[u8], what: &dyn std::fmt::Display) -> bool {
        // It has asserts for some broken streams.
        let Ok(Ok(whole)) = std::panic::catch_unwind(|| Vp8Decoder::decode_frame(data)) else {
            return false;
        };
        let d = Decoder::new(data).unwrap_or_else(|| panic!("{what}: nothing"));
        let (w, h) = (d.width, d.height);
        assert_eq!((w, h), (whole.width.into(), whole.height.into()), "{what}");
        let stride = w.next_multiple_of(16);
        let mut y = 0;
        let count = d.lines(|l| {
            assert!(l.luma == &whole.ybuf[y * stride..][..w], "{what}: luma {y}");
            let far = if y % 2 == 0 { (y / 2).max(1) - 1 } else { (y / 2 + 1).min(h.div_ceil(2) - 1) };
            for (line, at) in [y / 2, far].into_iter().enumerate() {
                let row = at * stride / 2..(at + 1) * stride / 2;
                assert!(l.blue[line] == &whole.ubuf[row.clone()], "{what}: blue {y} {line}");
                assert!(l.red[line] == &whole.vbuf[row], "{what}: red {y} {line}");
            }
            y += 1;
        });
        assert_eq!((count, y), (h, h), "{what}");
        true
    }

    fn encoded(w: u32, h: u32, quality: u8, noise: u32) -> Vec<u8> {
        let mut seed = w * 31 + h;
        let mut roll = || {
            seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            seed >> 8
        };
        let rgb: Vec<u8> = (0..w * h * 3).map(|i| (i / 3 % w * 3 + i / 3 / w * 2 + i % 3 * 40 + roll() % noise) as u8).collect();
        let mut out = Vec::new();
        let mut e = image_webp::WebPEncoder::new(&mut out);
        let mut params = image_webp::EncoderParams::default();
        (params.use_lossy, params.lossy_quality) = (true, quality);
        e.set_params(params);
        e.encode(&rgb, w, h, image_webp::ColorType::Rgb8).unwrap();
        out.split_off(20)
    }

    #[test]
    fn rows_are_those_of_the_whole_picture() {
        for (w, h) in [(1, 1), (16, 16), (17, 8), (33, 49), (150, 97)] {
            for (quality, noise) in [(5, 1), (50, 60), (95, 255)] {
                assert!(compare(&encoded(w, h, quality, noise), &format!("{w} x {h}, {quality}")));
            }
        }
    }

    #[test]
    fn random_streams_give_the_same() {
        let (mut seed, mut same) = (5u32, 0);
        let mut roll = |sides: usize| {
            seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            (seed >> 8) as usize % sides
        };
        for round in 0..4000 {
            let good = encoded(20 + roll(50) as u32, 20 + roll(40) as u32, 30 + roll(60) as u8, 1 + roll(200) as u32);
            let mut data = good.clone();
            // Mostly the head, where the modes, filters and steps are.
            for _ in 0..1 + roll(3) {
                let most = if roll(4) == 0 { data.len() } else { 40.min(data.len()) };
                data[10 + roll(most - 10)] ^= 1 << roll(8);
            }
            // So that it does not end too soon.
            data.extend((0..4000).map(|_| roll(256) as u8));
            same += usize::from(compare(&data, &round));
        }
        assert!(same > 1000, "{same}");
    }
}
