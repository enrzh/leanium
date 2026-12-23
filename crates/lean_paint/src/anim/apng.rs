//! The frames of an animated PNG, found without decoding any of them, and a
//! frame made into a PNG of its own.

use super::{Dispose, Frame, Index, Kind, MAX_FRAMES};
use flate2::Crc;

const SIGNATURE: &[u8; 8] = b"\x89PNG\r\n\x1a\n";

fn be32(d: &[u8], at: usize) -> Option<u32> {
    Some(u32::from_be_bytes(*d.get(at..)?.first_chunk()?))
}

/// The chunks of a file: type, and where the data starts and ends. Stops at
/// the first one that is not all there.
fn chunks(d: &[u8], from: usize) -> impl Iterator<Item = ([u8; 4], usize, usize)> + '_ {
    let mut at = from;
    std::iter::from_fn(move || {
        let len = be32(d, at)? as usize;
        let kind = *d.get(at + 4..)?.first_chunk::<4>()?;
        let (start, end) = (at + 8, at.checked_add(8)?.checked_add(len)?);
        if end.checked_add(4)? > d.len() {
            return None;
        }
        at = end + 4;
        Some((kind, start, end))
    })
}

pub(super) fn index(d: &[u8]) -> Option<Index> {
    if d.get(..8)? != SIGNATURE {
        return None;
    }
    let mut width = 0;
    let mut plays = None;
    let mut animated = false;
    let mut head_end = 8;
    let mut frames: Vec<Frame> = Vec::new();
    let mut end_ms = 0u64;
    // The control chunk that is waiting for its data.
    let mut pending: Option<Frame> = None;
    let mut seen_data = false;
    let mut ihdr = Vec::new();
    let mut height = 0;
    let mut at = 8;
    for (kind, start, end) in chunks(d, 8) {
        let chunk_end = end + 4;
        match &kind {
            b"IHDR" => {
                ihdr = d[start..end].to_vec();
                width = be32(d, start)?;
                height = be32(d, start + 4)?;
                head_end = chunk_end;
            }
            b"acTL" if !seen_data => {
                animated = true;
                let n = be32(d, start + 4)?;
                plays = (n != 0).then_some(n);
            }
            b"fcTL" => {
                frames.extend(pending.take());
                if frames.len() >= MAX_FRAMES {
                    break;
                }
                let (w, h, x, y) = (be32(d, start + 4)?, be32(d, start + 8)?, be32(d, start + 12)?, be32(d, start + 16)?);
                let num = u32::from(u16::from_be_bytes(*d.get(start + 20..)?.first_chunk()?));
                let den = u32::from(u16::from_be_bytes(*d.get(start + 22..)?.first_chunk()?));
                let ms = if den == 0 { num.saturating_mul(10) } else { (u64::from(num) * 1000 / u64::from(den)).min(1 << 30) as u32 };
                let ms = if ms <= 10 { 100 } else { ms };
                end_ms += u64::from(ms);
                let dispose = match d.get(start + 24)? {
                    1 => Dispose::Background,
                    2 => Dispose::Previous,
                    _ => Dispose::Keep,
                };
                let source = *d.get(start + 25)? == 0;
                if w == 0 || h == 0 || x.checked_add(w)? > width || y.checked_add(h)? > height {
                    // Not in the picture: no more frames, as in a browser.
                    animated = false;
                    break;
                }
                pending = Some(Frame {
                    x,
                    y,
                    w,
                    h,
                    end: end_ms,
                    dispose,
                    over: !source,
                    covers: source && x == 0 && y == 0 && w == width && h == height,
                    data: 0..0,
                    aux: 0,
                });
            }
            b"IDAT" | b"fdAT" => {
                seen_data = true;
                // Data without a control chunk before it is the picture that
                // is not part of the animation.
                if let Some(f) = pending.as_mut() {
                    if f.data.is_empty() {
                        f.data = at..chunk_end;
                    } else {
                        f.data.end = chunk_end;
                    }
                }
            }
            b"IEND" => break,
            _ => {}
        }
        at = chunk_end;
    }
    frames.extend(pending);
    // A frame without data was cut off.
    frames.retain(|f| !f.data.is_empty());
    if !animated || width == 0 || height == 0 {
        return None;
    }
    Some(Index { kind: Kind::Apng, width, height, plays, frames, shared: 8..head_end, head: ihdr })
}

fn chunk(out: &mut Vec<u8>, kind: &[u8; 4], parts: &[&[u8]]) {
    let len: usize = parts.iter().map(|p| p.len()).sum();
    out.extend_from_slice(&(len as u32).to_be_bytes());
    let mut crc = Crc::new();
    crc.update(kind);
    out.extend_from_slice(kind);
    for p in parts {
        crc.update(p);
        out.extend_from_slice(p);
    }
    out.extend_from_slice(&crc.sum().to_be_bytes());
}

/// A PNG with the size of the frame, the colour chunks of the file, and the
/// data of the frame.
pub(super) fn still(d: &[u8], index: &Index, f: &Frame) -> Option<Vec<u8>> {
    let mut out = Vec::with_capacity(f.data.len() + 1024);
    out.extend_from_slice(SIGNATURE);
    let mut ihdr = index.head.clone();
    ihdr.get(..8)?;
    ihdr[..4].copy_from_slice(&f.w.to_be_bytes());
    ihdr[4..8].copy_from_slice(&f.h.to_be_bytes());
    chunk(&mut out, b"IHDR", &[&ihdr]);
    // What the colours need, from before the first data.
    for (kind, start, end) in chunks(d, index.shared.end) {
        match &kind {
            b"IDAT" | b"fdAT" | b"IEND" => break,
            b"PLTE" | b"tRNS" | b"cICP" | b"iCCP" | b"sRGB" | b"gAMA" | b"cHRM" | b"sBIT" => {
                chunk(&mut out, &kind, &[&d[start..end]]);
            }
            _ => {}
        }
    }
    for (kind, start, end) in chunks(d, f.data.start) {
        if start - 8 >= f.data.end {
            break;
        }
        match &kind {
            b"IDAT" => chunk(&mut out, b"IDAT", &[&d[start..end]]),
            b"fdAT" => chunk(&mut out, b"IDAT", &[d.get(start + 4..end)?]),
            _ => {}
        }
    }
    chunk(&mut out, b"IEND", &[]);
    Some(out)
}
