//! The frames of a GIF file, found without decoding any of them, and a frame
//! made into a file of its own.

use super::{Dispose, Frame, Index, Kind, MAX_FRAMES};
fn le16(d: &[u8], at: usize) -> Option<u32> {
    Some(u32::from(u16::from_le_bytes(*d.get(at..)?.first_chunk()?)))
}

/// Past the sub-blocks that start at `at`; `None` if the file ends before them.
fn skip_blocks(d: &[u8], mut at: usize) -> Option<usize> {
    loop {
        let len = usize::from(*d.get(at)?);
        at += 1 + len;
        if len == 0 {
            return (at <= d.len()).then_some(at);
        }
    }
}

fn table(packed: u8) -> usize {
    if packed & 0x80 != 0 {
        3 << ((packed & 7) + 1)
    } else {
        0
    }
}

pub(super) fn index(d: &[u8]) -> Option<Index> {
    if !matches!(d.get(..6)?, b"GIF87a" | b"GIF89a") {
        return None;
    }
    let (width, height) = (le16(d, 6)?, le16(d, 8)?);
    let packed = *d.get(10)?;
    let mut at = 13;
    let global = at..at + table(packed);
    at = global.end;
    d.get(..at)?;
    let mut frames: Vec<Frame> = Vec::new();
    // From the Graphic Control Extension that was seen last.
    let (mut delay, mut dispose, mut clear) = (0, Dispose::Keep, None::<u8>);
    // Without the extension for repetitions a GIF plays once.
    let mut plays = Some(1);
    let mut end = 0u64;
    // Damage ends the walk; the frames before it stay.
    let _ = (|| -> Option<()> {
    while frames.len() < MAX_FRAMES {
        match d.get(at) {
            Some(0x21) => {
                let (label, size) = (*d.get(at + 1)?, usize::from(*d.get(at + 2)?));
                let block = d.get(at + 3..at + 3 + size).unwrap_or_default();
                match label {
                    0xf9 if block.len() >= 4 => {
                        let flags = block[0];
                        dispose = match flags >> 2 & 7 {
                            2 => Dispose::Background,
                            3 => Dispose::Previous,
                            _ => Dispose::Keep,
                        };
                        delay = le16(block, 1)? * 10;
                        clear = (flags & 1 != 0).then_some(block[3]);
                    }
                    0xff if block == b"NETSCAPE2.0" || block == b"ANIMEXTS1.0" => {
                        // A count of n means n repeats after the first play.
                        let more = d.get(at + 3 + size..)?;
                        if more.len() >= 4 && more[0] == 3 && more[1] == 1 {
                            let n = le16(more, 2)?;
                            plays = (n != 0).then(|| n.saturating_add(1));
                        }
                    }
                    _ => {}
                }
                at = skip_blocks(d, at + 2).unwrap_or(d.len());
            }
            Some(0x2c) => {
                let (x, y, w, h) = (le16(d, at + 1)?, le16(d, at + 3)?, le16(d, at + 5)?, le16(d, at + 7)?);
                let flags = *d.get(at + 9)?;
                let start = at + 10;
                // The table, the size of codes, and the blocks.
                let Some(stop) = skip_blocks(d, start + table(flags) + 1) else { break };
                at = stop;
                let shown = if delay <= 10 { 100 } else { delay };
                end += u64::from(shown);
                let covers = clear.is_none() && x == 0 && y == 0 && w >= width && h >= height;
                frames.push(Frame {
                    x,
                    y,
                    w,
                    h,
                    end,
                    dispose: std::mem::replace(&mut dispose, Dispose::Keep),
                    over: clear.is_some(),
                    covers,
                    data: start..stop,
                    aux: u32::from(flags) | u32::from(clear.unwrap_or(0)) << 8 | u32::from(clear.is_some()) << 16,
                });
                (delay, clear) = (0, None);
            }
            _ => break,
        }
    }
    Some(())
    })();
    if width == 0 || height == 0 {
        return None;
    }
    Some(Index { kind: Kind::Gif, width, height, plays, frames, shared: global, head: Vec::new() })
}

/// A GIF with the frame alone on a screen of its size.
pub(super) fn still(d: &[u8], index: &Index, f: &Frame) -> Option<Vec<u8>> {
    let flags = (f.aux & 0xff) as u8;
    let local = flags & 0x80 != 0;
    let mut out = Vec::with_capacity(f.data.len() + index.shared.len() + 40);
    out.extend_from_slice(b"GIF89a");
    out.extend_from_slice(&(f.w.min(65535) as u16).to_le_bytes());
    out.extend_from_slice(&(f.h.min(65535) as u16).to_le_bytes());
    let global = !local && !index.shared.is_empty();
    // The table of the file, if the frame has none of its own.
    out.push(if global { d.get(10).copied()? } else { 0 });
    out.extend_from_slice(&[0, 0]);
    if global {
        out.extend_from_slice(d.get(index.shared.clone())?);
    }
    out.extend_from_slice(&[0x21, 0xf9, 4, u8::from(f.aux >> 16 & 1 != 0), 0, 0, (f.aux >> 8) as u8, 0]);
    out.extend_from_slice(&[0x2c, 0, 0, 0, 0]);
    out.extend_from_slice(&(f.w.min(65535) as u16).to_le_bytes());
    out.extend_from_slice(&(f.h.min(65535) as u16).to_le_bytes());
    out.push(flags);
    out.extend_from_slice(d.get(f.data.clone())?);
    out.push(0x3b);
    Some(out)
}
