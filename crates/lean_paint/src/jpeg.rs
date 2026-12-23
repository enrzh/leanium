//! JPEG at an eighth, a quarter or half of its size.
//!
//! A reduced picture only needs the low frequencies of each block, so the work
//! for the others, and for most of the pixels, is left out. Rows of blocks go
//! out as soon as they are complete, straight into a [`Shrink`].
//!
//! A sequential file is read once and needs memory for two rows of blocks. The
//! usual decoders keep every coefficient of a progressive file until its last
//! scan: more than 200 MB for a photo of 37 megapixels, whatever size is
//! wanted. This one keeps the low frequencies, and one bit for each of the
//! others, because the later scans depend on which of them are zero. At an
//! eighth it needs the DC coefficients alone and skips most of the file.
//!
//! Written from ITU-T T.81 (annexes B, F and G). Anything unusual or damaged
//! gives `None`; the caller has a general decoder for that.

use crate::images::Pixels;
use crate::shrink::{Scale, Shrink};
use lean_sys::PageVec;

/// Position in the block, row by row, of each coefficient of the file.
#[rustfmt::skip]
const ZIGZAG: [u8; 64] = [
    0, 1, 8, 16, 9, 2, 3, 10, 17, 24, 32, 25, 18, 11, 4, 5,
    12, 19, 26, 33, 40, 48, 41, 34, 27, 20, 13, 6, 7, 14, 21, 28,
    35, 42, 49, 56, 57, 50, 43, 36, 29, 22, 15, 23, 30, 37, 44, 51,
    58, 59, 52, 45, 38, 31, 39, 46, 53, 60, 61, 54, 47, 55, 62, 63,
];
/// Bits that are looked up at once.
const FAST: u32 = 9;

struct Huffman {
    /// Symbol and length for codes of up to `FAST` bits; length 0 for others.
    fast: Vec<(u8, u8)>,
    /// For each length: the first code after those of the length, aligned to 16
    /// bits, and what to add to a code to get the index of its symbol.
    ends: [u32; 17],
    shift: [i32; 17],
    symbols: Vec<u8>,
}

impl Huffman {
    fn new(counts: &[u8], symbols: &[u8]) -> Option<Huffman> {
        let mut t = Huffman { fast: vec![(0, 0); 1 << FAST], ends: [0; 17], shift: [0; 17], symbols: symbols.to_vec() };
        let (mut code, mut index) = (0u32, 0usize);
        for (len, &count) in (1u32..=16).zip(counts) {
            t.shift[len as usize] = index as i32 - code as i32;
            for _ in 0..count {
                if code >> len != 0 {
                    return None;
                }
                if len <= FAST {
                    let first = (code << (FAST - len)) as usize;
                    t.fast[first..first + (1 << (FAST - len))].fill((symbols[index], len as u8));
                }
                code += 1;
                index += 1;
            }
            t.ends[len as usize] = code << (16 - len);
            code <<= 1;
        }
        Some(t)
    }
}

/// Reads bits of one scan. After its end come zeros, which are counted.
struct Bits<'a> {
    data: &'a [u8],
    at: usize,
    buffer: u64,
    count: u32,
    /// Bits that were made up.
    beyond: u32,
}

impl<'a> Bits<'a> {
    fn new(data: &'a [u8], at: usize) -> Bits<'a> {
        Bits { data, at, buffer: 0, count: 0, beyond: 0 }
    }

    #[inline]
    fn fill(&mut self) {
        // Four bytes at once if none of them is special.
        if self.count <= 32 {
            if let Some(&next) = self.data.get(self.at..).and_then(|d| d.first_chunk::<4>()) {
                let v = u32::from_be_bytes(next);
                // A byte of ones is a zero in the complement.
                if (!v).wrapping_sub(0x0101_0101) & v & 0x8080_8080 == 0 {
                    self.buffer |= u64::from(v) << (32 - self.count);
                    self.count += 32;
                    self.at += 4;
                    return;
                }
            }
        }
        while self.count <= 56 {
            let byte = match self.data.get(self.at) {
                Some(0xff) if self.data.get(self.at + 1) == Some(&0) => {
                    self.at += 2;
                    0xff
                }
                Some(0xff) | None => {
                    self.beyond += 8;
                    0
                }
                Some(&b) => {
                    self.at += 1;
                    b
                }
            };
            self.buffer |= u64::from(byte) << (56 - self.count);
            self.count += 8;
        }
    }

    #[inline]
    fn drop(&mut self, n: u32) {
        self.buffer <<= n;
        self.count -= n;
    }

    /// The next `n` bits, up to 16.
    #[inline]
    fn take(&mut self, n: u32) -> u32 {
        if n == 0 {
            return 0;
        }
        if self.count < n {
            self.fill();
        }
        let v = (self.buffer >> (64 - n)) as u32;
        self.drop(n);
        v
    }

    #[inline]
    fn symbol(&mut self, t: &Huffman) -> Option<u8> {
        if self.count < 16 {
            self.fill();
        }
        let (symbol, len) = t.fast[(self.buffer >> (64 - FAST)) as usize];
        if len > 0 {
            self.drop(u32::from(len));
            return Some(symbol);
        }
        let code = (self.buffer >> 48) as u32;
        let len = (FAST + 1..=16).find(|&l| code < t.ends[l as usize])?;
        self.drop(len);
        let index = (code >> (16 - len)) as i32 + t.shift[len as usize];
        t.symbols.get(usize::try_from(index).ok()?).copied()
    }

    /// A signed number of `n` bits (figure F.12).
    #[inline]
    fn number(&mut self, n: u32) -> i32 {
        let v = self.take(n) as i32;
        if n > 0 && v < 1 << (n - 1) { v - (1 << n) + 1 } else { v }
    }

    /// Whether more was read than there is.
    fn overrun(&self) -> bool {
        self.beyond > self.count
    }

    /// Goes on behind a restart marker.
    fn restart(&mut self) -> Option<()> {
        if self.overrun() || self.data.get(self.at) != Some(&0xff) {
            return None;
        }
        while self.data.get(self.at) == Some(&0xff) {
            self.at += 1;
        }
        if !matches!(self.data.get(self.at), Some(0xd0..=0xd7)) {
            return None;
        }
        *self = Bits::new(self.data, self.at + 1);
        Some(())
    }
}

struct Component {
    id: u8,
    /// Sampling factors.
    h: usize,
    v: usize,
    /// The number of its quantisation table, and that table once a scan has
    /// used it.
    table: usize,
    steps: Option<[u16; 64]>,
    /// Blocks per row and column, in all MCUs and in the picture itself.
    all: (usize, usize),
    own: (usize, usize),
    /// The low frequencies of each block, row by row.
    low: PageVec<i16>,
    /// Which coefficients are not zero, in the order of the file.
    set: Vec<u64>,
    dc: i32,
}

struct Decoder<'a> {
    data: &'a [u8],
    size: (usize, usize),
    /// Coefficients kept per row and column of a block, which is also the
    /// number of pixels that come out.
    n: usize,
    /// Where each coefficient of the file is kept.
    place: [Option<u8>; 64],
    most: (usize, usize),
    parts: Vec<Component>,
    tables: [Option<[u16; 64]>; 4],
    dc: [Option<Huffman>; 4],
    ac: [Option<Huffman>; 4],
    interval: usize,
    /// The three components are red, green and blue.
    rgb: bool,
    /// All coefficients of a block come together.
    sequential: bool,
}

/// Decodes with `n` (1, 2 or 4) pixels for the eight of each block, and goes on
/// from there to `scale`. `limit` bounds the memory.
pub(crate) fn decode(data: &[u8], n: usize, scale: Scale, limit: usize) -> Option<Pixels> {
    if !matches!(n, 1 | 2 | 4) {
        return None;
    }
    let mut place = [None; 64];
    for (p, z) in place.iter_mut().zip(ZIGZAG) {
        let (x, y) = (usize::from(z) % 8, usize::from(z) / 8);
        *p = (x < n && y < n).then_some((y * n + x) as u8);
    }
    let mut d = Decoder {
        data,
        size: (0, 0),
        n,
        place,
        most: (1, 1),
        parts: Vec::new(),
        tables: [None; 4],
        dc: [const { None }; 4],
        ac: [const { None }; 4],
        interval: 0,
        rgb: false,
        sequential: false,
    };
    d.read(limit, scale)
}

fn number(b: &[u8]) -> usize {
    usize::from(b[0]) << 8 | usize::from(b[1])
}

impl Decoder<'_> {
    fn read(&mut self, limit: usize, scale: Scale) -> Option<Pixels> {
        let data = self.data;
        if !data.starts_with(&[0xff, 0xd8]) {
            return None;
        }
        let mut at = 2;
        loop {
            // The next marker; entropy-coded data in between is skipped.
            while !(data.get(at) == Some(&0xff) && !matches!(data.get(at + 1)?, 0 | 0xd0..=0xd7 | 0xff)) {
                at += 1 + data.get(at + 1..)?.iter().position(|&b| b == 0xff)?;
            }
            let marker = data[at + 1];
            at += 2;
            if marker == 0xd9 {
                break;
            }
            let len = number(data.get(at..at + 2)?);
            let body = data.get(at + 2..at + len)?;
            at += len;
            match marker {
                0xdb => self.quantisation(body)?,
                0xc4 => self.huffman(body)?,
                0xc0..=0xc2 if self.parts.is_empty() => {
                    self.sequential = marker != 0xc2;
                    self.frame(body, limit)?;
                }
                // Other kinds of coding, or a second frame.
                0xc0..=0xcf => return None,
                0xdd => self.interval = number(body.get(..2)?),
                0xee if body.starts_with(b"Adobe") && body.len() >= 12 => self.rgb = body[11] == 0,
                0xda if self.sequential => return self.stream(body, at, scale),
                0xda => {
                    at = self.scan(body, at)?;
                    if self.n == 1 && self.exact(body) {
                        break;
                    }
                }
                _ => {}
            }
        }
        // Every component needs at least its DC coefficients.
        let complete = !self.parts.is_empty() && self.parts.iter().all(|c| c.steps.is_some());
        complete.then(|| self.finish(scale))
    }

    /// Whether a scan was the last one for the DC coefficients of all
    /// components.
    fn exact(&self, scan: &[u8]) -> bool {
        let count = usize::from(scan[0]);
        count == self.parts.len() && scan[1 + 2 * count] == 0 && scan[3 + 2 * count] & 15 == 0
    }

    fn quantisation(&mut self, mut b: &[u8]) -> Option<()> {
        while let Some((&head, rest)) = b.split_first() {
            let wide = head >> 4 == 1;
            let len = if wide { 128 } else { 64 };
            let values = rest.get(..len)?;
            let mut t = [0u16; 64];
            for (i, z) in ZIGZAG.iter().enumerate() {
                t[usize::from(*z)] = if wide { number(&values[2 * i..]) as u16 } else { u16::from(values[i]) };
            }
            *self.tables.get_mut(usize::from(head & 15))? = Some(t);
            b = &rest[len..];
        }
        Some(())
    }

    fn huffman(&mut self, mut b: &[u8]) -> Option<()> {
        while let Some((&head, rest)) = b.split_first() {
            let counts = rest.get(..16)?;
            let total: usize = counts.iter().map(|c| usize::from(*c)).sum();
            let table = Huffman::new(counts, rest.get(16..16 + total)?)?;
            let kind = if head >> 4 == 0 { &mut self.dc } else { &mut self.ac };
            *kind.get_mut(usize::from(head & 15))? = Some(table);
            b = &rest[16 + total..];
        }
        Some(())
    }

    fn frame(&mut self, b: &[u8], limit: usize) -> Option<()> {
        let (precision, height, width, count) =
            (*b.first()?, number(b.get(1..3)?), number(b.get(3..5)?), usize::from(*b.get(5)?));
        if precision != 8 || width == 0 || height == 0 || !matches!(count, 1 | 3) {
            return None;
        }
        self.size = (width, height);
        let specs = b.get(6..6 + 3 * count)?.chunks_exact(3);
        let factors = |s: &[u8]| (usize::from(s[1] >> 4), usize::from(s[1] & 15));
        if specs.clone().map(factors).any(|(h, v)| !(1..=4).contains(&h) || !(1..=4).contains(&v)) {
            return None;
        }
        self.most = specs.clone().map(factors).fold((1, 1), |m, f| (m.0.max(f.0), m.1.max(f.1)));
        let mcus = (width.div_ceil(8 * self.most.0), height.div_ceil(8 * self.most.1));
        // A sequential file needs one row of blocks at a time.
        let kept = if self.sequential { 1 } else { mcus.1 };
        let bits = self.n > 1 && !self.sequential;
        let bytes = self.n * self.n * 2 + if bits { 8 } else { 0 };
        let blocks: usize = specs.clone().map(factors).map(|(h, v)| mcus.0 * h * kept * v).sum();
        if blocks.checked_mul(bytes)? > limit {
            return None;
        }
        for s in specs {
            let (h, v) = factors(s);
            // Alone in a scan, a component is one block per MCU.
            let (h, v) = if count == 1 { (1, 1) } else { (h, v) };
            let most = if count == 1 { (1, 1) } else { self.most };
            let own = (
                (width * h).div_ceil(most.0).div_ceil(8),
                (height * v).div_ceil(most.1).div_ceil(8),
            );
            let all = if count == 1 { own } else { (mcus.0 * h, mcus.1 * v) };
            let blocks = all.0 * if self.sequential { v } else { all.1 };
            self.parts.push(Component {
                id: s[0],
                h,
                v,
                table: usize::from(s[2] & 3),
                steps: None,
                all,
                own,
                low: zeros(blocks * self.n * self.n),
                set: vec![0; if bits { blocks } else { 0 }],
                dc: 0,
            });
        }
        if count == 1 {
            self.most = (1, 1);
        }
        self.rgb |= self.parts.iter().map(|c| c.id).eq(*b"RGB");
        Some(())
    }

    /// Decodes a scan that starts at `at`, if anything in it is needed.
    /// Returns where it ends, or a place inside.
    fn scan(&mut self, head: &[u8], at: usize) -> Option<usize> {
        let count = usize::from(*head.first()?);
        let specs = head.get(1..1 + 2 * count)?;
        let &[start, end, bits] = head.get(1 + 2 * count..4 + 2 * count)? else { return None };
        let (start, end) = (usize::from(start), usize::from(end));
        let (high, low) = (bits >> 4, u32::from(bits & 15));
        if start > end || end > 63 || low > 13 || (start == 0) != (end == 0) {
            return None;
        }
        if start > 0 && self.n == 1 {
            return Some(at);
        }
        let mut chosen = Vec::new();
        for s in specs.chunks_exact(2) {
            let i = self.parts.iter().position(|c| c.id == s[0])?;
            if chosen.iter().any(|c: &(usize, usize, usize)| c.0 == i) {
                return None;
            }
            chosen.push((i, usize::from(s[1] >> 4), usize::from(s[1] & 15)));
            let table = self.tables[self.parts[i].table]?;
            let part = &mut self.parts[i];
            part.steps.get_or_insert(table);
            part.dc = 0;
        }
        let mut bits = Bits::new(self.data, at);
        let (place, n, interval) = (self.place, self.n * self.n, self.interval);
        let first = high == 0;
        // Whether restart markers are due after so many MCUs.
        let due = |done: usize, total: usize| interval > 0 && done % interval == 0 && done < total;
        if let [(i, dc, ac)] = chosen[..] {
            let part = &mut self.parts[i];
            let (columns, rows) = part.own;
            let table = if start > 0 { self.ac.get(ac)?.as_ref()? } else {
                match self.dc.get(dc)? {
                    Some(t) => t,
                    // Refinements of DC coefficients use none.
                    None if !first => &Huffman { fast: Vec::new(), ends: [0; 17], shift: [0; 17], symbols: Vec::new() },
                    None => return None,
                }
            };
            let mut run = 0;
            for done in 0..columns * rows {
                if due(done, columns * rows) && done > 0 {
                    bits.restart()?;
                    (part.dc, run) = (0, 0);
                }
                let at = done / columns * part.all.0 + done % columns;
                let block = &mut part.low[at * n..(at + 1) * n];
                match (start, first) {
                    (0, true) => dc_first(&mut bits, table, low, &mut part.dc, block)?,
                    (0, false) => block[0] |= (bits.take(1) << low) as i16,
                    (_, true) => ac_first(&mut bits, table, (start, end), low, &mut run, block, &mut part.set[at], &place)?,
                    _ => ac_more(&mut bits, table, (start, end), low, &mut run, block, &mut part.set[at], &place)?,
                }
                if bits.overrun() {
                    return None;
                }
            }
        } else {
            if start > 0 {
                return None;
            }
            let most = self.most;
            let mcus = (self.size.0.div_ceil(8 * most.0), self.size.1.div_ceil(8 * most.1));
            for done in 0..mcus.0 * mcus.1 {
                if due(done, mcus.0 * mcus.1) && done > 0 {
                    bits.restart()?;
                    self.parts.iter_mut().for_each(|p| p.dc = 0);
                }
                for &(i, dc, _) in &chosen {
                    let part = &mut self.parts[i];
                    let (left, top) = (done % mcus.0 * part.h, done / mcus.0 * part.v);
                    for b in 0..part.h * part.v {
                        let at = (top + b / part.h) * part.all.0 + left + b % part.h;
                        let block = &mut part.low[at * n..(at + 1) * n];
                        if first {
                            dc_first(&mut bits, self.dc.get(dc)?.as_ref()?, low, &mut part.dc, block)?;
                        } else {
                            block[0] |= (bits.take(1) << low) as i16;
                        }
                    }
                }
                if bits.overrun() {
                    return None;
                }
            }
        }
        Some(bits.at)
    }

    /// How many MCUs there are in a row, and how many rows.
    fn mcus(&self) -> (usize, usize) {
        (self.size.0.div_ceil(8 * self.most.0), self.size.1.div_ceil(8 * self.most.1))
    }

    /// Decodes the only scan of a sequential file.
    fn stream(&mut self, head: &[u8], at: usize, scale: Scale) -> Option<Pixels> {
        let count = usize::from(*head.first()?);
        if count != self.parts.len() || head.get(1 + 2 * count..4 + 2 * count)? != [0, 63, 0] {
            return None;
        }
        let mut tables = Vec::with_capacity(count);
        for (part, s) in self.parts.iter_mut().zip(head[1..].chunks_exact(2)) {
            if part.id != s[0] {
                return None;
            }
            part.steps = Some(self.tables[part.table]?);
            tables.push((usize::from(s[1] >> 4), usize::from(s[1] & 15)));
        }
        let (mcus, n) = (self.mcus(), self.n * self.n);
        let mut rows = self.rows(scale);
        let mut bits = Bits::new(self.data, at);
        for row in 0..mcus.1 {
            for part in &mut self.parts {
                part.low.fill(0);
            }
            for column in 0..mcus.0 {
                let done = row * mcus.0 + column;
                if done > 0 && self.interval > 0 && done.is_multiple_of(self.interval) {
                    bits.restart()?;
                    self.parts.iter_mut().for_each(|p| p.dc = 0);
                }
                for (part, &(dc, ac)) in self.parts.iter_mut().zip(&tables) {
                    let (dc, ac) = (self.dc.get(dc)?.as_ref()?, self.ac.get(ac)?.as_ref()?);
                    for b in 0..part.h * part.v {
                        let at = b / part.h * part.all.0 + column * part.h + b % part.h;
                        let block = part.low.get_mut(at * n..(at + 1) * n)?;
                        dc_first(&mut bits, dc, 0, &mut part.dc, block)?;
                        ac_all(&mut bits, ac, block, &self.place)?;
                    }
                }
            }
            if bits.overrun() {
                return None;
            }
            for (plane, part) in rows.planes.iter_mut().zip(&self.parts) {
                plane.push(&part.low);
            }
            rows.emit();
        }
        Some(rows.out.finish())
    }

    fn rows(&self, scale: Scale) -> Rows {
        let part = 8 / self.n;
        let size = (self.size.0.div_ceil(part), self.size.1.div_ceil(part));
        let planes: Vec<Plane> = self.parts.iter().map(|c| Plane::new(c, self.n, self.most, size.0)).collect();
        let result = (scale.of(self.size.0 as u32), scale.of(self.size.1 as u32));
        let small = (size.0 as u32, size.1 as u32);
        let out = Shrink::with_result(small, planes.len(), scale.after(self.n as u32), result);
        Rows { planes, rgb: self.rgb, y: 0, size, line: Vec::with_capacity(size.0 * 3), out }
    }

    /// Makes the pixels from the coefficients of a progressive file.
    fn finish(&self, scale: Scale) -> Pixels {
        let mut rows = self.rows(scale);
        for row in 0..self.mcus().1 {
            for (plane, part) in rows.planes.iter_mut().zip(&self.parts) {
                let len = part.all.0 * part.v * self.n * self.n;
                plane.push(part.low.get(row * len..(row + 1) * len).unwrap_or_default());
            }
            rows.emit();
        }
        rows.out.finish()
    }
}

/// Puts the components together, row by row.
struct Rows {
    planes: Vec<Plane>,
    rgb: bool,
    /// The next row of the picture.
    y: usize,
    size: (usize, usize),
    line: Vec<u8>,
    out: Shrink,
}

impl Rows {
    /// Writes the rows for which there are samples.
    fn emit(&mut self) {
        let (width, line) = (self.size.0, &mut self.line);
        while self.y < self.size.1 && self.planes.iter().all(|p| p.has(self.y)) {
            self.planes.iter_mut().for_each(|p| p.make(self.y));
            line.clear();
            match &self.planes[..] {
                [r, g, b] => {
                    let (a, b, c) = (r.row(width), g.row(width), b.row(width));
                    let px = a.iter().zip(b).zip(c);
                    match self.rgb {
                        true => line.extend(px.flat_map(|((r, g), b)| [*r, *g, *b])),
                        false => line.extend(px.flat_map(|((y, cb), cr)| rgb(*y, *cb, *cr))),
                    }
                    self.out.push(line);
                }
                [y, ..] => self.out.push(y.row(width)),
                [] => {}
            }
            self.y += 1;
        }
    }
}

/// The AC coefficients of a block (figure F.13).
#[inline]
fn ac_all(bits: &mut Bits, t: &Huffman, block: &mut [i16], place: &[Option<u8>; 64]) -> Option<()> {
    let mut k = 1;
    while k < 64 {
        let symbol = bits.symbol(t)?;
        let (r, s) = (usize::from(symbol >> 4), u32::from(symbol & 15));
        if s == 0 {
            if r < 15 {
                break;
            }
            k += 16;
            continue;
        }
        k += r;
        let v = bits.number(s);
        if let Some(p) = *place.get(k)? {
            block[usize::from(p)] = v as i16;
        }
        k += 1;
    }
    Some(())
}

#[inline]
fn dc_first(bits: &mut Bits, t: &Huffman, low: u32, dc: &mut i32, block: &mut [i16]) -> Option<()> {
    let len = u32::from(bits.symbol(t)?);
    if len > 15 {
        return None;
    }
    *dc = dc.wrapping_add(bits.number(len));
    block[0] = dc.wrapping_shl(low) as i16;
    Some(())
}

/// The end of a band that comes after `r` more bits: how many blocks have
/// nothing more.
#[inline]
fn end_of_band(bits: &mut Bits, r: u32) -> u32 {
    (1 << r) + bits.take(r)
}

/// The first scan of some AC coefficients (figure G.3).
#[allow(clippy::too_many_arguments)]
#[inline]
fn ac_first(
    bits: &mut Bits,
    t: &Huffman,
    (start, end): (usize, usize),
    low: u32,
    run: &mut u32,
    block: &mut [i16],
    set: &mut u64,
    place: &[Option<u8>; 64],
) -> Option<()> {
    if *run > 0 {
        *run -= 1;
        return Some(());
    }
    let mut k = start;
    while k <= end {
        let symbol = u32::from(bits.symbol(t)?);
        let (r, s) = (symbol >> 4, symbol & 15);
        if s == 0 {
            if r < 15 {
                *run = end_of_band(bits, r) - 1;
                break;
            }
            k += 16;
            continue;
        }
        k += r as usize;
        if k > end {
            return None;
        }
        let v = bits.number(s);
        *set |= 1 << k;
        if let Some(p) = place[k] {
            block[usize::from(p)] = (v << low) as i16;
        }
        k += 1;
    }
    Some(())
}

/// One more bit of some AC coefficients (figure G.7).
#[allow(clippy::too_many_arguments)]
#[inline]
fn ac_more(
    bits: &mut Bits,
    t: &Huffman,
    (start, end): (usize, usize),
    low: u32,
    run: &mut u32,
    block: &mut [i16],
    set: &mut u64,
    place: &[Option<u8>; 64],
) -> Option<()> {
    let one = 1i16 << low;
    let mut k = start;
    let mut new = 0u64;
    if *run == 0 {
        while k <= end {
            let symbol = u32::from(bits.symbol(t)?);
            let (mut r, s) = (symbol >> 4, symbol & 15);
            if s == 0 && r < 15 {
                *run = end_of_band(bits, r);
                break;
            }
            if s > 1 {
                return None;
            }
            let v = if s == 0 { 0 } else if bits.take(1) == 1 { one } else { -one };
            while k <= end {
                k += 1;
                if *set >> (k - 1) & 1 == 1 {
                    correct(bits, one, place[k - 1], block);
                } else if r > 0 {
                    r -= 1;
                } else {
                    if v != 0 {
                        new |= 1 << (k - 1);
                        if let Some(p) = place[k - 1] {
                            block[usize::from(p)] = v;
                        }
                    }
                    break;
                }
            }
        }
    }
    if *run > 0 {
        while k <= end {
            if *set >> k & 1 == 1 {
                correct(bits, one, place[k], block);
            }
            k += 1;
        }
        *run -= 1;
    }
    *set |= new;
    Some(())
}

/// Reads the next bit of a coefficient that is not zero.
#[inline]
fn correct(bits: &mut Bits, one: i16, place: Option<u8>, block: &mut [i16]) {
    if bits.take(1) == 0 {
        return;
    }
    if let Some(p) = place {
        let v = &mut block[usize::from(p)];
        if *v & one == 0 {
            *v = if *v >= 0 { v.wrapping_add(one) } else { v.wrapping_sub(one) };
        }
    }
}

fn zeros<T: Copy + Default>(count: usize) -> PageVec<T> {
    let mut v = PageVec::with_capacity(count);
    v.resize(count, T::default());
    v
}

/// The samples of a component, enlarged to the size of the picture.
struct Plane {
    n: usize,
    steps: [u16; 64],
    wave: [[f32; 4]; 4],
    /// Two rows of MCUs: the newest, and the one before it.
    samples: Vec<u8>,
    stride: usize,
    /// Rows of samples per row of MCUs, and those that there are so far.
    unit: usize,
    have: usize,
    /// Rows that belong to the picture.
    rows: usize,
    /// Sampling factor, and the largest one, from top to bottom.
    v: (usize, usize),
    /// For each column of the picture: two samples and the weight of the second
    /// one out of 128. `None` if nothing is enlarged.
    columns: Option<Vec<(u32, u32, u32)>>,
    /// The current row.
    line: Vec<u8>,
}

/// The two samples around a place in an enlarged row, and the weight of the
/// second.
fn between(at: usize, (own, most): (usize, usize), count: usize) -> (usize, usize, u32) {
    let t = ((2 * at + 1) * own).saturating_sub(most);
    let i = (t / (2 * most)).min(count - 1);
    (i, (i + 1).min(count - 1), (t % (2 * most) * 64 / most) as u32)
}

impl Plane {
    fn new(c: &Component, n: usize, most: (usize, usize), width: usize) -> Plane {
        let stride = c.all.0 * n;
        // An inverse DCT of n points. The gain of the forward one with eight
        // points is in it.
        let mut wave = [[0f32; 4]; 4];
        for (x, w) in wave.iter_mut().enumerate().take(n) {
            for (u, w) in w.iter_mut().enumerate().take(n) {
                let angle = ((2 * x + 1) * u) as f32 * std::f32::consts::PI / (2 * n) as f32;
                *w = angle.cos() * if u == 0 { 1.0 } else { 2f32.sqrt() } / 8f32.sqrt();
            }
        }
        let count = (c.own.0 * n).min(stride);
        // The picture may end inside a block.
        let inside = (width * c.h).div_ceil(most.0).clamp(1, count);
        let columns = (c.h != most.0 || c.v != most.1).then(|| {
            let place = |x| between(x, (c.h, most.0), inside);
            (0..width).map(place).map(|(a, b, w)| (a as u32, b as u32, w)).collect()
        });
        let unit = c.v * n;
        Plane {
            n,
            steps: c.steps.unwrap_or([1; 64]),
            wave,
            samples: vec![0; stride * unit * 2],
            stride,
            unit,
            have: 0,
            rows: c.own.1 * n,
            v: (c.v, most.1),
            columns,
            line: Vec::with_capacity(width),
        }
    }

    /// Takes the next row of MCUs.
    fn push(&mut self, blocks: &[i16]) {
        let (n, stride, wave, steps) = (self.n, self.stride, &self.wave, &self.steps);
        let half = stride * self.unit;
        self.samples.copy_within(half.., 0);
        let samples = &mut self.samples[half..];
        let clamp = |v: f32| (v + 128.5).clamp(0.0, 255.0) as u8;
        for (i, block) in blocks.chunks_exact(n * n).enumerate() {
            let at = i / (stride / n) * n * stride + i % (stride / n) * n;
            let dc = f32::from(block[0]) * f32::from(steps[0]) / 8.0;
            if block[1..].iter().all(|v| *v == 0) {
                for y in 0..n {
                    samples[at + y * stride..][..n].fill(clamp(dc));
                }
                continue;
            }
            let mut half = [[0f32; 4]; 4];
            for v in 0..n {
                for u in 0..n {
                    let f = f32::from(block[v * n + u]) * f32::from(steps[v * 8 + u]);
                    for x in 0..n {
                        half[v][x] += f * wave[x][u];
                    }
                }
            }
            for y in 0..n {
                let row = &mut samples[at + y * stride..][..n];
                for (x, out) in row.iter_mut().enumerate() {
                    *out = clamp((0..n).map(|v| half[v][x] * wave[y][v]).sum());
                }
            }
        }
        self.have += self.unit;
    }

    /// Whether the samples for a row of the picture are there.
    fn has(&self, y: usize) -> bool {
        let last = if self.columns.is_some() { between(y, self.v, self.rows).1 } else { y };
        last < self.have
    }

    /// Enlarges a row.
    fn make(&mut self, y: usize) {
        self.line.clear();
        let Some(columns) = &self.columns else {
            let row = line(&self.samples, self.stride, self.unit, self.have, y);
            return self.line.extend_from_slice(row);
        };
        let (a, b, w) = between(y, self.v, self.rows);
        let row = |y| line(&self.samples, self.stride, self.unit, self.have, y);
        let (a, b) = (row(a), row(b));
        let mix = |i: u32| u32::from(a[i as usize]) * (128 - w) + u32::from(b[i as usize]) * w;
        self.line.extend(columns.iter().map(|&(l, r, w)| ((mix(l) * (128 - w) + mix(r) * w + (1 << 13)) >> 14) as u8));
    }

    fn row(&self, width: usize) -> &[u8] {
        &self.line[..width]
    }
}

/// A row out of the last two rows of MCUs.
fn line(samples: &[u8], stride: usize, unit: usize, have: usize, y: usize) -> &[u8] {
    let y = (y + 2 * unit).saturating_sub(have).min(2 * unit - 1);
    &samples[y * stride..][..stride]
}

fn rgb(y: u8, cb: u8, cr: u8) -> [u8; 3] {
    let (y, cb, cr) = (i32::from(y) << 16 | 1 << 15, i32::from(cb) - 128, i32::from(cr) - 128);
    let clamp = |v: i32| (v >> 16).clamp(0, 255) as u8;
    [clamp(y + 91_881 * cr), clamp(y - 22_554 * cb - 46_802 * cr), clamp(y + 116_130 * cb)]
}

#[cfg(test)]
mod tests {
    use super::*;

    const FILES: [(&str, &[u8]); 3] = [
        ("4:2:0", include_bytes!("../tests/data/progressive-420.jpg")),
        ("4:4:4", include_bytes!("../tests/data/progressive-444.jpg")),
        ("grey", include_bytes!("../tests/data/progressive-grey.jpg")),
    ];

    const SCALES: [(usize, Scale); 3] =
        [(4, Scale { num: 1, den: 2 }), (2, Scale { num: 1, den: 4 }), (1, Scale { num: 1, den: 8 })];

    /// The same picture from a decoder that keeps everything.
    fn reference(data: &[u8], width: u32, height: u32) -> Vec<u8> {
        let mut d = jpeg_decoder::Decoder::new(data);
        d.read_info().unwrap();
        assert_eq!(d.scale(width as u16, height as u16).unwrap(), (width as u16, height as u16));
        d.decode().unwrap()
    }

    #[test]
    fn looks_like_that_of_another_decoder() {
        for (name, data) in FILES {
            for (n, scale) in SCALES {
                let got = decode(data, n, scale, 1 << 20).unwrap_or_else(|| panic!("{name} at {n}/8"));
                let want = reference(data, got.width, got.height);
                let channels = want.len() / (got.data.len() / 4);
                let got = got.data.as_chunks::<4>().0.iter().flat_map(|p| p[..channels].to_vec());
                let off: Vec<u32> = got.zip(&want).map(|(a, b)| u32::from(a.abs_diff(*b))).collect();
                let mean = off.iter().sum::<u32>() as f32 / off.len() as f32;
                assert!(mean < 1.5, "{name} at {n}/8: off by {mean}");
            }
        }
    }

    #[test]
    fn damage_is_refused() {
        for (_, data) in FILES {
            let half = SCALES[0].1;
            assert!(decode(data, 4, half, 1000).is_none(), "too large");
            assert!(decode(data, 3, half, 1 << 20).is_none());
            // Anything may come out, but no panic.
            let mut x = 1u32;
            for _ in 0..1000 {
                let mut bad = data.to_vec();
                for _ in 0..3 {
                    x = x.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                    let at = (x >> 8) as usize % bad.len();
                    bad[at] = (x >> 3) as u8;
                }
                bad.truncate(bad.len() - (x >> 16) as usize % 64);
                for (n, scale) in SCALES {
                    let _ = decode(&bad, n, scale, 1 << 22);
                }
            }
        }
    }
}
