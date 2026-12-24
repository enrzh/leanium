//! Animated pictures: GIF, APNG and animated WebP.
//!
//! # How it works
//!
//! A picture is first *indexed* ([`Index::open`]): a walk over the chunks or
//! blocks of the file notes, for each frame, its rectangle, delay, how it is
//! disposed of and blended, and where its data is. Nothing is decoded and no
//! pixel is held; an index of 100 frames takes about 6 KB.
//!
//! An [`Animation`] adds what is needed to show frames: the canvas (the
//! picture at the size it is painted, as premultiplied RGBA) and, only for
//! frames that are disposed of by restoring, the part of the canvas under
//! them. A frame is decoded on demand into a file of its own (see the
//! `gif`, `apng` and `webp` modules) by the row-wise decoders of
//! [`crate::decode`], so at any time there are the canvas, one frame, and
//! that part: two frames, as asked, plus what the disposal needs.
//!
//! # Time
//!
//! Nothing here reads a clock. The caller passes the milliseconds since the
//! animation began; they are reduced modulo the length of one play, so a tab
//! that was hidden for an hour costs the same as one that was hidden for a
//! second. Delays of 10 ms or less count as 100 ms, as in all browsers. After
//! the last play the picture stays on its last frame.
//!
//! # Catching up
//!
//! To show frame `k` after frame `c`, the frames after `c` are drawn in order,
//! except that everything before the last frame that covers the whole picture
//! without blending (`Frame::covers`) is skipped: those frames are neither
//! decoded nor drawn. Only a picture whose frames all depend on the one before
//! has to decode all of them, and then no more than [`STEP_PIXELS`] source
//! pixels per call; the rest follows on the next call.

mod apng;
mod gif;
mod webp;

use crate::decode;
use crate::images::{Pixels, MAX_SIDE};
use crate::shrink::Scale;
use lean_sys::PageVec;
use std::ops::Range;
use std::sync::Arc;

/// Frames that are indexed; more are ignored.
pub(crate) const MAX_FRAMES: usize = 8192;
/// Bytes of the canvas. A larger picture is shown smaller.
pub(crate) const MAX_CANVAS: u64 = 64 << 20;
/// Pixels of frames that one call decodes, at most (one more frame may
/// follow the last one that fits).
pub(crate) const STEP_PIXELS: u64 = 16_000_000;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum Dispose {
    Keep,
    /// The rectangle becomes transparent.
    Background,
    /// The canvas is as it was before the frame.
    Previous,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum Kind {
    Gif,
    Apng,
    WebP,
}

/// What the file says about a frame.
#[derive(Clone, Debug)]
pub(crate) struct Frame {
    pub x: u32,
    pub y: u32,
    pub w: u32,
    pub h: u32,
    /// Milliseconds from the start of a play to the end of this frame.
    pub end: u64,
    pub dispose: Dispose,
    /// Blended with what is below; otherwise it replaces it.
    pub over: bool,
    /// Needs nothing from the frames before it: it replaces all pixels.
    pub covers: bool,
    /// Where the data is, as the format keeps it.
    pub data: Range<usize>,
    /// A number for the format.
    pub aux: u32,
}

/// The frames of a file.
#[derive(Debug)]
pub(crate) struct Index {
    pub kind: Kind,
    pub width: u32,
    pub height: u32,
    /// How often it plays; `None` for always.
    pub plays: Option<u32>,
    pub frames: Vec<Frame>,
    /// A part of the file that all frames use (GIF: the global colours).
    pub shared: Range<usize>,
    /// A copy of what all frames use (APNG: the header).
    pub head: Vec<u8>,
}

impl Index {
    /// `None` unless the file is an animation of at least two frames.
    pub fn open(d: &[u8]) -> Option<Index> {
        let index = match d.get(..4)? {
            b"GIF8" => gif::index(d)?,
            [0x89, b'P', b'N', b'G'] => apng::index(d)?,
            b"RIFF" => webp::index(d)?,
            _ => return None,
        };
        let ok = index.frames.len() >= 2 && index.width <= MAX_SIDE && index.height <= MAX_SIDE;
        ok.then_some(index)
    }

    /// Milliseconds of one play.
    pub fn duration(&self) -> u64 {
        self.frames.last().map_or(0, |f| f.end)
    }

    /// The frame shown `t` milliseconds after the start, the time at which it
    /// is replaced, and whether it is the last one ever.
    pub fn at(&self, t: u64) -> (usize, Option<u64>, bool) {
        let last = self.frames.len() - 1;
        let play = self.duration().max(1);
        if self.plays.is_some_and(|n| t / play >= u64::from(n)) {
            return (last, None, true);
        }
        let p = t % play;
        let i = self.frames.partition_point(|f| f.end <= p).min(last);
        let ends = t - p + self.frames[i].end;
        let finished = i == last && self.plays.is_some_and(|n| t / play + 1 >= u64::from(n));
        (i, (!finished).then_some(ends), finished)
    }

    /// The frame as a file of its own.
    fn still(&self, d: &[u8], i: usize) -> Option<Vec<u8>> {
        let f = self.frames.get(i)?;
        match self.kind {
            Kind::Gif => gif::still(d, self, f),
            Kind::Apng => apng::still(d, self, f),
            Kind::WebP => webp::still(d, self, f),
        }
    }
}

/// A rectangle of the picture, in its natural pixels.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct PixelRect {
    /// Left edge.
    pub x: u32,
    /// Top edge.
    pub y: u32,
    /// Width.
    pub width: u32,
    /// Height.
    pub height: u32,
}

impl PixelRect {
    fn of(f: &Frame) -> PixelRect {
        PixelRect { x: f.x, y: f.y, width: f.w, height: f.h }
    }

    fn union(self, o: PixelRect) -> PixelRect {
        let (x, y) = (self.x.min(o.x), self.y.min(o.y));
        let right = (self.x + self.width).max(o.x + o.width);
        let bottom = (self.y + self.height).max(o.y + o.height);
        PixelRect { x, y, width: right - x, height: bottom - y }
    }
}

/// What changed in one call.
pub(crate) struct Shown {
    pub changed: Option<PixelRect>,
    /// Less than asked was drawn, because of the limit per call.
    pub partial: bool,
}

/// The state needed to show frames at one size.
pub(crate) struct Animation {
    data: Arc<[u8]>,
    index: Arc<Index>,
    scale: Scale,
    /// The size of the canvas.
    size: (u32, u32),
    canvas: Arc<Pixels>,
    /// The frame in the canvas, before it is disposed of.
    at: Option<usize>,
    /// The part of the canvas that frame `at` replaces by restoring: its
    /// rectangle in the canvas, and its pixels.
    restore: Option<([u32; 4], Vec<u8>)>,
}

fn zeroed(len: usize) -> PageVec<u8> {
    let mut v = PageVec::with_capacity(len);
    v.resize(len, 0);
    v
}

/// The scale at which the canvas fits [`MAX_CANVAS`], and shows `min`.
pub(crate) fn scale_for(size: (u32, u32), min: (f32, f32)) -> Scale {
    let mut scale = Scale::fit(size, min);
    while u64::from(scale.of(size.0)) * u64::from(scale.of(size.1)) * 4 > MAX_CANVAS {
        scale = Scale::new(1, scale.den + scale.den / 4 + 1);
    }
    scale
}

impl Animation {
    pub fn new(data: Arc<[u8]>, index: Arc<Index>, scale: Scale) -> Animation {
        let size = (scale.of(index.width), scale.of(index.height));
        let canvas = Pixels { cut: None, width: size.0, height: size.1, data: zeroed(size.0 as usize * size.1 as usize * 4) };
        Animation { data, index, scale, size, canvas: Arc::new(canvas), at: None, restore: None }
    }

    pub fn scale(&self) -> Scale {
        self.scale
    }

    pub fn canvas(&self) -> &Arc<Pixels> {
        &self.canvas
    }

    /// Bytes held.
    pub fn bytes(&self) -> usize {
        self.canvas.data.len() + self.restore.as_ref().map_or(0, |r| r.1.len())
    }

    /// The rectangle of a frame in the canvas.
    fn region(&self, f: &Frame) -> [u32; 4] {
        let (num, den) = (u64::from(self.scale.num), u64::from(self.scale.den));
        let at = |v: u32, limit: u32| ((u64::from(v) * num / den) as u32).min(limit);
        let (x, y) = (at(f.x, self.size.0), at(f.y, self.size.1));
        let (w, h) = (self.scale.of(f.w).min(self.size.0 - x), self.scale.of(f.h).min(self.size.1 - y));
        [x, y, w, h]
    }

    fn pixels_mut(&mut self) -> &mut Pixels {
        if Arc::get_mut(&mut self.canvas).is_none() {
            let copy = Pixels { cut: None, width: self.size.0, height: self.size.1, data: self.canvas.data[..].into() };
            self.canvas = Arc::new(copy);
        }
        Arc::get_mut(&mut self.canvas).expect("it is ours")
    }

    fn rows(&mut self, [x, y, w, h]: [u32; 4], mut each: impl FnMut(usize, &mut [u8])) {
        let stride = self.size.0 as usize * 4;
        let canvas = self.pixels_mut();
        for (i, row) in (y..y + h).enumerate() {
            let at = row as usize * stride + x as usize * 4;
            each(i, &mut canvas.data[at..at + w as usize * 4]);
        }
    }

    /// What is done to the canvas after frame `i` and before the next one.
    fn dispose(&mut self, i: usize) {
        let index = self.index.clone();
        let f = &index.frames[i];
        let region = self.region(f);
        match f.dispose {
            Dispose::Keep => {}
            Dispose::Background => self.rows(region, |_, row| row.fill(0)),
            Dispose::Previous => match self.restore.take() {
                Some((at, saved)) => {
                    let line = at[2] as usize * 4;
                    self.rows(at, |i, row| row.copy_from_slice(&saved[i * line..(i + 1) * line]));
                }
                // As the first frame has nothing before it.
                None => self.rows(region, |_, row| row.fill(0)),
            },
        }
        self.restore = None;
    }

    /// Draws frame `i` on the canvas.
    fn draw(&mut self, i: usize) {
        let index = self.index.clone();
        let f = &index.frames[i];
        let region = self.region(f);
        self.restore = None;
        if f.dispose == Dispose::Previous && i > 0 {
            let mut saved = Vec::with_capacity(region[2] as usize * region[3] as usize * 4);
            self.rows(region, |_, row| saved.extend_from_slice(row));
            self.restore = Some((region, saved));
        }
        let Some(file) = index.still(&self.data, i) else { return };
        let Some(frame) = decode::decode(&file, self.scale) else { return };
        drop(file);
        let Some(view) = frame.data.get(..).map(|d| d.as_chunks::<4>().0) else { return };
        let [x, y, w, h] = region;
        let over = f.over && !f.covers;
        let width = frame.width as usize;
        let fit = (w as usize).min(width);
        self.rows([x, y, fit as u32, h.min(frame.height)], |row, to| {
            let from = &view[row * width..row * width + fit];
            if over {
                blend(to, from);
            } else {
                to.copy_from_slice(from.as_flattened());
            }
        });
    }

    /// Makes the canvas show frame `k`.
    pub fn show(&mut self, k: usize) -> Shown {
        let index = self.index.clone();
        let frames = &index.frames;
        let k = k.min(frames.len() - 1);
        if self.at == Some(k) {
            return Shown { changed: None, partial: false };
        }
        let (first, resume) = match self.at {
            Some(c) if c < k => match (c + 1..=k).rev().find(|&j| frames[j].covers) {
                Some(j) => (j, false),
                None => (c + 1, true),
            },
            _ => (frames[..=k].iter().rposition(|f| f.covers).unwrap_or(0), false),
        };
        let whole = PixelRect { x: 0, y: 0, width: index.width, height: index.height };
        let changed = match self.at {
            Some(c) if resume && first == k => PixelRect::of(&frames[c]).union(PixelRect::of(&frames[k])),
            _ => whole,
        };
        let mut budget = STEP_PIXELS;
        for i in first..=k {
            if resume || i > first {
                self.dispose(i - 1);
            } else if !frames[i].covers {
                self.rows([0, 0, self.size.0, self.size.1], |_, row| row.fill(0));
            }
            self.draw(i);
            self.at = Some(i);
            budget = budget.saturating_sub(u64::from(frames[i].w) * u64::from(frames[i].h));
            if budget == 0 && i < k {
                return Shown { changed: Some(whole), partial: true };
            }
        }
        Shown { changed: Some(changed), partial: false }
    }
}

/// `from` over `to`, both premultiplied.
fn blend(to: &mut [u8], from: &[[u8; 4]]) {
    for (d, s) in to.as_chunks_mut::<4>().0.iter_mut().zip(from) {
        match s[3] {
            0 => {}
            255 => *d = *s,
            a => {
                let keep = 255 - u32::from(a);
                for (d, s) in d.iter_mut().zip(s) {
                    *d = (u32::from(*s) + u32::from(crate::geometry::div255(u32::from(*d) * keep))).min(255) as u8;
                }
            }
        }
    }
}

#[cfg(test)]
pub(crate) mod tests;
