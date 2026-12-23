//! The frames of an animated WebP, found without decoding any of them, and a
//! frame made into a WebP file of its own. The container is described in
//! "WebP Container Specification" (RIFF, `VP8X`, `ANIM`, `ANMF`).

use super::{Dispose, Frame, Index, Kind, MAX_FRAMES};

fn le24(d: &[u8], at: usize) -> Option<u32> {
    let b = d.get(at..at + 3)?;
    Some(u32::from(b[0]) | u32::from(b[1]) << 8 | u32::from(b[2]) << 16)
}

fn le32(d: &[u8], at: usize) -> Option<u32> {
    Some(u32::from_le_bytes(*d.get(at..)?.first_chunk()?))
}

/// The chunks that start at `from`: type, data start and end. The last one
/// may be cut off by the end of the file.
fn chunks(d: &[u8], from: usize, to: usize) -> impl Iterator<Item = ([u8; 4], usize, usize)> + '_ {
    let mut at = from;
    let to = to.min(d.len());
    std::iter::from_fn(move || {
        let kind = *d.get(at..to)?.first_chunk::<4>()?;
        let len = le32(d, at + 4)? as usize;
        let start = at + 8;
        let end = start.checked_add(len)?.min(to);
        if start > to {
            return None;
        }
        at = start.saturating_add(len).saturating_add(len & 1);
        Some((kind, start, end))
    })
}

pub(super) fn index(d: &[u8]) -> Option<Index> {
    if d.get(..4)? != b"RIFF" || d.get(8..12)? != b"WEBP" || d.get(12..16)? != b"VP8X" {
        return None;
    }
    let flags = *d.get(20)?;
    if flags & 2 == 0 {
        return None;
    }
    let (width, height) = (le24(d, 24)? + 1, le24(d, 27)? + 1);
    let mut plays = None;
    let mut icc = 0..0;
    let mut frames: Vec<Frame> = Vec::new();
    let mut end_ms = 0u64;
    for (kind, start, end) in chunks(d, 12, d.len()) {
        match &kind {
            b"ANIM" => {
                let n = d.get(start + 4..)?.first_chunk::<2>().map(|b| u32::from(u16::from_le_bytes(*b)))?;
                plays = (n != 0).then_some(n);
            }
            b"ICCP" => icc = start..end,
            b"ANMF" if frames.len() < MAX_FRAMES && end - start > 16 => {
                let (x, y) = (le24(d, start)? * 2, le24(d, start + 3)? * 2);
                let (w, h) = (le24(d, start + 6)? + 1, le24(d, start + 9)? + 1);
                let ms = le24(d, start + 12)?;
                let bits = *d.get(start + 15)?;
                if x.checked_add(w)? > width || y.checked_add(h)? > height {
                    break;
                }
                let ms = if ms <= 10 { 100 } else { ms };
                end_ms += u64::from(ms);
                let data = start + 16..end;
                let alpha = chunks(d, data.start, data.end).any(|c| matches!(&c.0, b"ALPH" | b"VP8L"));
                let source = bits & 2 != 0;
                frames.push(Frame {
                    x,
                    y,
                    w,
                    h,
                    end: end_ms,
                    dispose: if bits & 1 != 0 { Dispose::Background } else { Dispose::Keep },
                    over: !source,
                    covers: x == 0 && y == 0 && w == width && h == height && (source || !alpha),
                    data,
                    aux: u32::from(alpha),
                });
            }
            _ => {}
        }
    }
    Some(Index { kind: Kind::WebP, width, height, plays, frames, shared: icc, head: Vec::new() })
}

fn chunk(out: &mut Vec<u8>, kind: &[u8; 4], body: &[u8]) {
    out.extend_from_slice(kind);
    out.extend_from_slice(&(body.len() as u32).to_le_bytes());
    out.extend_from_slice(body);
    if body.len() % 2 == 1 {
        out.push(0);
    }
}

/// A WebP of the size of the frame, with the profile of the file.
pub(super) fn still(d: &[u8], index: &Index, f: &Frame) -> Option<Vec<u8>> {
    let icc = d.get(index.shared.clone())?;
    let mut out = Vec::with_capacity(f.data.len() + icc.len() + 64);
    out.extend_from_slice(b"RIFF\0\0\0\0WEBP");
    let flags = u8::from(f.aux != 0) << 4 | u8::from(!icc.is_empty()) << 5;
    let mut head = vec![flags, 0, 0, 0];
    head.extend_from_slice(&(f.w - 1).to_le_bytes()[..3]);
    head.extend_from_slice(&(f.h - 1).to_le_bytes()[..3]);
    chunk(&mut out, b"VP8X", &head);
    if !icc.is_empty() {
        chunk(&mut out, b"ICCP", icc);
    }
    // The chunks of the frame as they are.
    out.extend_from_slice(d.get(f.data.clone())?);
    if out.len() % 2 == 1 {
        out.push(0);
    }
    let size = (out.len() - 8) as u32;
    out[4..8].copy_from_slice(&size.to_le_bytes());
    Some(out)
}
