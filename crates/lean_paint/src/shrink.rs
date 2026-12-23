//! Making a picture smaller while it is decoded.
//!
//! Rows go in one after the other and come out averaged, as premultiplied
//! RGBA. Only one row of sums is held, so the picture never exists in full.

use crate::geometry::div255;
use crate::images::Pixels;
use lean_sys::PageVec;

/// The size to decode a picture at, as a fraction of its own.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) struct Scale {
    pub num: u32,
    pub den: u32,
    /// The columns of the result that are wanted, for all of its rows.
    from: u32,
    to: u32,
}

/// What painting needs of a picture.
#[derive(Clone, Copy, PartialEq, Debug)]
pub(crate) struct Need {
    /// The size of all of it.
    pub size: (f32, f32),
    /// The columns that can be seen, as parts of the width. Nothing if the
    /// first is not less than the second.
    pub across: (f32, f32),
}

impl From<(f32, f32)> for Need {
    /// All of it.
    fn from(size: (f32, f32)) -> Self {
        Self { size, across: (0.0, 1.0) }
    }
}

impl Need {
    /// Enough for both.
    pub fn and(self, other: Self) -> Self {
        Self {
            size: (self.size.0.max(other.size.0), self.size.1.max(other.size.1)),
            across: (self.across.0.min(other.across.0), self.across.1.max(other.across.1)),
        }
    }

    /// How to decode a picture for this.
    pub fn scale(&self, size: (u32, u32)) -> Scale {
        let scale = Scale::fit(size, self.size);
        let (width, height) = (scale.of(size.0), scale.of(size.1));
        if u64::from(width) * u64::from(height) < LARGE {
            return scale;
        }
        // In steps, so that it stays the same while a window changes its size,
        // and with the neighbours that smooth sampling mixes in.
        let step = f64::from(width.div_ceil(STEPS));
        let at = |part: f32, by: f64| f64::from(part.clamp(0.0, 1.0)) * f64::from(width) + by;
        let from = ((at(self.across.0, -2.0) / step).floor().max(0.0) * step) as u32;
        let to = ((at(self.across.1, 2.0) / step).ceil() * step) as u32;
        let to = to.clamp(from + 1, width.max(from + 1));
        // For less it is not worth having two versions of a picture.
        if from >= width || u64::from(to - from) * 4 > u64::from(width) * 3 {
            return scale;
        }
        Scale { from, to, ..scale }
    }
}

/// Pixels from which on columns that nobody sees are left out.
const LARGE: u64 = 1 << 18;
/// Parts of the width that are there or not.
const STEPS: u32 = 16;

impl Scale {
    pub const FULL: Scale = Scale::new(1, 1);

    pub const fn new(num: u32, den: u32) -> Scale {
        Scale { num, den, from: 0, to: u32::MAX }
    }

    /// Whether a picture of this scale has all that is in the other one.
    pub fn has(&self, other: &Scale) -> bool {
        self.whole() == other.whole() && self.from <= other.from && self.to >= other.to
    }

    /// The same size with all columns.
    pub fn whole(&self) -> Scale {
        Scale::new(self.num, self.den)
    }

    /// The columns that are wanted of a result.
    pub fn columns(&self, width: u32) -> std::ops::Range<u32> {
        if self.from < self.to.min(width) { self.from..self.to.min(width) } else { 0..width }
    }

    /// The smallest one of the form `1/n` that still gives the wanted size.
    ///
    /// Each pixel is then the average of whole pixels. Sizes in between would
    /// take less memory, but pixels that are averaged with unequal parts and
    /// then sampled once more on the screen look blurred.
    pub fn fit((width, height): (u32, u32), (min_width, min_height): (f32, f32)) -> Scale {
        let need = |min: f32, of: u32| f64::from(min.max(1.0)) / f64::from(of.max(1));
        // Rounding must not cost a step.
        let need = need(min_width, width).max(need(min_height, height)) * (1.0 - 1e-6);
        Scale::new(1, (1.0 / need).floor().clamp(1.0, 65536.0) as u32)
    }

    pub fn is_full(&self) -> bool {
        self.num == self.den
    }

    pub fn of(&self, side: u32) -> u32 {
        (u64::from(side) * u64::from(self.num)).div_ceil(u64::from(self.den)) as u32
    }

    /// What is left to do on a picture that has `part` eighths of its size.
    pub fn after(&self, part: u32) -> Scale {
        let (num, den) = (self.num * 8, self.den * part);
        let (num, den) = if den.is_multiple_of(num) { (1, den / num) } else { (num, den) };
        Scale { num, den, ..*self }
    }
}

/// The columns that are averaged into one.
struct Column {
    /// The first and the last one, and how much of each counts.
    first: u32,
    last: u32,
    head: f32,
    tail: f32,
}

/// Averages rows. The channels are grey, grey and alpha, RGB, or RGBA.
pub(crate) struct Shrink {
    channels: usize,
    scale: Scale,
    /// Of the result, as far as it is wanted.
    width: u32,
    height: u32,
    /// Sums per column and channel; with alpha, colours are multiplied by it.
    sums: Vec<f32>,
    columns: Vec<Column>,
    /// The first of the wanted columns, and how many there are in all.
    left: u32,
    all: u32,
    /// Rows so far, and how many of them are in `sums`.
    row: u64,
    weight: f32,
    line: Vec<u8>,
    data: PageVec<u8>,
}

impl Shrink {
    pub fn new(size: (u32, u32), channels: usize, scale: Scale) -> Shrink {
        Shrink::with_result(size, channels, scale, (scale.of(size.0), scale.of(size.1)))
    }

    /// The same if some of the work is already done: rounding up twice may
    /// have given a row or column that the `result` must not have.
    pub fn with_result((width, height): (u32, u32), channels: usize, scale: Scale, result: (u32, u32)) -> Shrink {
        let (w, h) = (result.0.min(scale.of(width)), result.1.min(scale.of(height)));
        let wanted = scale.columns(w);
        let (left, all, w) = (wanted.start, w, wanted.end - wanted.start);
        let full = scale.is_full();
        let (num, den) = (u64::from(scale.num), u64::from(scale.den));
        let column = |i: u32| {
            // In parts of a column of the source.
            let (from, to) = (u64::from(i) * den, ((u64::from(i) + 1) * den).min(u64::from(width) * num));
            let (first, last) = (from / num, (to - 1) / num);
            let part = |parts: u64| parts as f32 / num as f32;
            let head = part(((first + 1) * num).min(to) - from);
            let tail = if last > first { part(to - last * num) } else { 0.0 };
            Column { first: first as u32, last: last as u32, head, tail }
        };
        Shrink {
            channels,
            scale,
            width: w,
            height: h,
            sums: if full { Vec::new() } else { vec![0.0; width as usize * channels] },
            columns: if full { Vec::new() } else { wanted.map(column).collect() },
            left,
            all,
            row: 0,
            weight: 0.0,
            line: Vec::with_capacity(w as usize * 4),
            data: PageVec::with_capacity(w as usize * h as usize * 4),
        }
    }

    /// Takes the next row of the source.
    pub fn push(&mut self, row: &[u8]) {
        if self.scale.is_full() {
            self.copy(row);
            return;
        }
        let (num, den) = (u64::from(self.scale.num), u64::from(self.scale.den));
        let (top, bottom) = (self.row * num, (self.row + 1) * num);
        self.row += 1;
        // Where the row of the result ends that this one is in.
        let end = (top / den + 1) * den;
        if bottom < end {
            return self.add(row, 1.0);
        }
        let below = (bottom - end) as f32 / num as f32;
        self.add(row, 1.0 - below);
        self.flush();
        if below > 0.0 {
            self.add(row, below);
        }
    }

    fn add(&mut self, row: &[u8], weight: f32) {
        self.weight += weight;
        match self.channels {
            2 => add_alpha::<2>(&mut self.sums, row, weight),
            4 => add_alpha::<4>(&mut self.sums, row, weight),
            _ => {
                for (s, v) in self.sums.iter_mut().zip(row) {
                    *s += f32::from(*v) * weight;
                }
            }
        }
    }

    fn flush(&mut self) {
        match self.channels {
            1 => self.average::<1>(|[l], n| {
                let l = byte(l / n);
                [l, l, l, 255]
            }),
            2 => self.average::<2>(|[l, a], n| {
                let alpha = byte(a / n);
                let l = byte(l / (n * 255.0)).min(alpha);
                [l, l, l, alpha]
            }),
            3 => self.average::<3>(|[r, g, b], n| [byte(r / n), byte(g / n), byte(b / n), 255]),
            _ => self.average::<4>(|[r, g, b, a], n| {
                let alpha = byte(a / n);
                let color = |c: f32| byte(c / (n * 255.0)).min(alpha);
                [color(r), color(g), color(b), alpha]
            }),
        }
        // Without a row too many.
        let room = (self.width as usize * self.height as usize * 4).saturating_sub(self.data.len()).min(self.line.len());
        self.data.extend_from_slice(&self.line[..room]);
        self.line.clear();
        self.sums.fill(0.0);
        self.weight = 0.0;
    }

    /// Averages the sums across; `f` gets those of one pixel and their weight.
    #[inline]
    fn average<const N: usize>(&mut self, f: impl Fn([f32; N], f32) -> [u8; 4]) {
        let sums = self.sums.as_chunks::<N>().0;
        for c in &self.columns {
            let (first, last) = (c.first as usize, c.last as usize);
            let Some((head, rest)) = sums.get(first..=last).and_then(|s| s.split_first()) else {
                continue;
            };
            let mut sum = head.map(|v| v * c.head);
            let mut n = c.head;
            if let Some((tail, inner)) = rest.split_last() {
                for px in inner {
                    for (s, v) in sum.iter_mut().zip(px) {
                        *s += v;
                    }
                }
                for (s, v) in sum.iter_mut().zip(tail) {
                    *s += v * c.tail;
                }
                n += inner.len() as f32 + c.tail;
            }
            self.line.extend_from_slice(&f(sum, n * self.weight));
        }
    }

    /// A row at its own size.
    fn copy(&mut self, row: &[u8]) {
        let from = self.left as usize * self.channels;
        let row = row.get(from..from + self.width as usize * self.channels).unwrap_or(row);
        let line = &mut self.line;
        match self.channels {
            1 => line.extend(row.iter().flat_map(|l| [*l, *l, *l, 255])),
            2 => line.extend(row.as_chunks::<2>().0.iter().flat_map(|&[l, a]| {
                let l = times(l, a);
                [l, l, l, a]
            })),
            3 => line.extend(row.as_chunks::<3>().0.iter().flat_map(|&[r, g, b]| [r, g, b, 255])),
            _ => line.extend(row.as_chunks::<4>().0.iter().flat_map(|&[r, g, b, a]| match a {
                255 => [r, g, b, a],
                _ => [times(r, a), times(g, a), times(b, a), a],
            })),
        }
        self.data.extend_from_slice(line);
        line.clear();
    }

    /// The picture. Rows that did not come are transparent.
    pub fn finish(mut self) -> Pixels {
        if self.weight > 0.0 {
            self.flush();
        }
        let size = self.width as usize * self.height as usize * 4;
        self.data.resize(size, 0);
        let cut = (self.width < self.all).then_some((self.left, self.all));
        Pixels { width: self.width, height: self.height, cut, data: self.data }
    }
}

#[inline]
fn add_alpha<const N: usize>(sums: &mut [f32], row: &[u8], weight: f32) {
    for (s, px) in sums.as_chunks_mut::<N>().0.iter_mut().zip(row.as_chunks::<N>().0) {
        let mut by = [f32::from(px[N - 1]) * weight; N];
        by[N - 1] = weight;
        for i in 0..N {
            s[i] += f32::from(px[i]) * by[i];
        }
    }
}

#[inline(always)]
fn byte(v: f32) -> u8 {
    (v + 0.5) as u8
}

#[inline]
fn times(v: u8, a: u8) -> u8 {
    div255(u32::from(v) * u32::from(a))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn shrink(rows: &[&[u8]], channels: usize, scale: (u32, u32)) -> Pixels {
        let size = ((rows[0].len() / channels) as u32, rows.len() as u32);
        let mut s = Shrink::new(size, channels, Scale::new(scale.0, scale.1));
        rows.iter().for_each(|r| s.push(r));
        s.finish()
    }

    #[test]
    fn the_scale_never_goes_below_the_wanted_size() {
        let fit = |size, min| {
            let s = Scale::fit(size, min);
            (s.num, s.den)
        };
        assert_eq!(fit((1000, 1000), (500.0, 500.0)), (1, 2));
        assert_eq!(fit((1000, 1000), (501.0, 501.0)), (1, 1));
        assert_eq!(fit((1200, 900), (400.0, 300.0)), (1, 3));
        assert_eq!(fit((1000, 100), (100.0, 100.0)), (1, 1));
        assert_eq!(fit((10, 10), (f32::NAN, f32::NAN)), (1, 10));
        assert_eq!(fit((0, 0), (f32::INFINITY, 1.0)), (1, 1));
        for width in [7u32, 640, 1234, 6000, 32_767] {
            for want in 1..=width.min(3000) {
                let s = Scale::fit((width, width), (want as f32, 1.0));
                let got = s.of(width);
                assert!(got >= want && got <= width, "{width} to {want}: {got}");
                let excess = f64::from(s.num) / f64::from(s.den) * f64::from(width) / f64::from(want);
                assert!(excess < 2.0, "{width} to {want}: {excess}");
            }
        }
    }

    #[test]
    fn averages_are_premultiplied() {
        // Opaque red and transparent green average to half-transparent red.
        let p = shrink(&[&[255, 0, 0, 255, 0, 255, 0, 0]], 4, (1, 2));
        assert_eq!((p.width, p.height), (1, 1));
        assert_eq!(*p.data, [128, 0, 0, 128]);
        // An odd width keeps its last column.
        let p = shrink(&[&[10, 20, 30]], 1, (1, 2));
        assert_eq!(*p.data, [15, 15, 15, 255, 30, 30, 30, 255]);
    }

    #[test]
    fn parts_of_pixels_count_as_parts() {
        // Three to two: each takes one and a half.
        let p = shrink(&[&[0, 90, 255], &[0, 90, 255], &[0, 90, 255]], 1, (2, 3));
        assert_eq!((p.width, p.height), (2, 2));
        let row = [30, 30, 30, 255, 200, 200, 200, 255];
        assert_eq!(*p.data, [row, row].concat());
        // One colour stays what it is, at any size.
        for n in 9..16 {
            for side in 1..40 {
                let line = [200, 100, 50, 128].repeat(side);
                let p = shrink(&vec![&line[..]; side], 4, (n, 16));
                assert!(p.data.as_chunks::<4>().0.iter().all(|p| *p == [100, 50, 25, 128]), "{n} {side}");
            }
        }
    }

    #[test]
    fn missing_rows_are_transparent() {
        let mut s = Shrink::new((2, 4), 3, Scale::new(1, 2));
        s.push(&[9; 6]);
        assert_eq!(*s.finish().data, [9, 9, 9, 255, 0, 0, 0, 0]);
    }
}
