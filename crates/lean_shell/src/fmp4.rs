//! The pictures of a fragmented MP4 file (ISO/IEC 14496-12, clause 8.8): an
//! initialisation segment (`ftyp`, `moov`) and then media segments (`moof`,
//! `mdat`). A film uses it for a whole file of that kind; Media Source
//! Extensions, which are given one segment at a time, read the fragments with
//! [`Head`], see [`segments`](crate::segments). Every number comes from the
//! page: all reads are checked.

use crate::mp4::{self, boxes, child, number, number32, Avc, Sample, Track, MAX_SAMPLES};

/// What the samples of a track in fragments have in common.
pub(crate) struct Head {
    pub id: u32,
    /// Of `trex`: duration, size and flags of a sample that does not say.
    default: (u32, u32, u32),
}

/// One sample as a fragment tells it, times in units of the track.
pub(crate) struct Raw {
    pub offset: usize,
    pub size: usize,
    pub decoded: u64,
    /// How much later it is shown.
    pub later: i32,
    pub duration: u32,
    /// Decoding can start here.
    pub key: bool,
}

impl Head {
    /// Of a `trak` box in the content of a `moov` box.
    pub fn of(moov: &[u8], trak: &[u8]) -> Option<Head> {
        let header = child(trak, b"tkhd")?;
        let id = number32(header, if header.first() == Some(&1) { 20 } else { 12 })?;
        let default = child(moov, b"mvex").and_then(|mvex| {
            let (_, trex) = boxes(mvex).find(|b| b.0 == b"trex" && number32(b.1, 4) == Some(id))?;
            Some((
                number32(trex, 12)?,
                number32(trex, 16)?,
                number32(trex, 20)?,
            ))
        });
        Some(Head {
            id,
            default: default.unwrap_or_default(),
        })
    }

    /// The track that a `traf` box is of.
    pub fn id_of(traf: &[u8]) -> Option<u32> {
        number32(child(traf, b"tfhd")?, 4)
    }

    /// Goes through the samples of a `traf` box of this track, at most `most`.
    /// Its `moof` box begins at byte `start` of a file of `len` bytes; `time` is
    /// when the next sample is decoded. `None` if it is damaged.
    pub fn read(
        &self,
        traf: &[u8],
        (start, len): (usize, usize),
        most: usize,
        time: &mut u64,
        take: &mut dyn FnMut(Raw),
    ) -> Option<()> {
        let header = child(traf, b"tfhd")?;
        let flags = number32(header, 0)? & 0x00ff_ffff;
        let mut at = 8;
        let mut base = start;
        if flags & 0x1 != 0 {
            base = usize::try_from(number(header, at, 8)?).ok()?;
            at += 8;
        }
        if flags & 0x2 != 0 {
            at += 4;
        }
        let mut field = |bit: u32, other: u32| -> Option<u32> {
            if flags & bit == 0 {
                return Some(other);
            }
            at += 4;
            number32(header, at - 4)
        };
        let duration = field(0x8, self.default.0)?;
        let size = field(0x10, self.default.1)?;
        let kind = field(0x20, self.default.2)?;
        if let Some(told) = child(traf, b"tfdt") {
            let wide = told.first() == Some(&1);
            *time = number(told, 4, if wide { 8 } else { 4 })?;
        }
        // Without an offset a run follows the one before.
        let mut offset = base;
        let mut left = most;
        for (_, run) in boxes(traf).filter(|b| b.0 == b"trun") {
            let flags = number32(run, 0)? & 0x00ff_ffff;
            let count = number32(run, 4)? as usize;
            left = left.checked_sub(count)?;
            let mut at = 8;
            let mut field = |bit: u32, other: u32| -> Option<u32> {
                if flags & bit == 0 {
                    return Some(other);
                }
                at += 4;
                number32(run, at - 4)
            };
            if flags & 0x1 != 0 {
                // Signed, from the base.
                let by = field(0x1, 0)? as i32;
                offset = base.checked_add_signed(by as isize)?;
            }
            let first = field(0x4, kind)?;
            for i in 0..count {
                let duration = field(0x100, duration)?;
                let size = field(0x200, size)? as usize;
                let kind = field(0x400, if i == 0 { first } else { kind })?;
                let later = field(0x800, 0)? as i32;
                let end = offset.checked_add(size).filter(|&end| end <= len)?;
                take(Raw {
                    offset,
                    size,
                    decoded: *time,
                    later,
                    duration,
                    // Not one that depends on others.
                    key: kind & 0x1_0000 == 0,
                });
                offset = end;
                *time = time.saturating_add(duration.into());
            }
        }
        Some(())
    }
}

/// The video track of an initialisation segment, and the samples of the media
/// segments so far.
pub(crate) struct Demuxer {
    head: Head,
    scale: f64,
    avc: Avc,
    /// When the next sample is decoded, in units of `scale`.
    time: u64,
    last: u32,
    samples: Vec<Sample>,
}

impl Demuxer {
    /// From the content of the `moov` box.
    pub fn new(moov: &[u8]) -> Option<Demuxer> {
        let (trak, media) = mp4::media_of(moov, b"vide")?;
        Some(Demuxer {
            head: Head::of(moov, trak)?,
            scale: mp4::scale(media)?,
            avc: mp4::avc(child(child(media, b"minf")?, b"stbl")?)?,
            time: 0,
            last: 0,
            samples: Vec::new(),
        })
    }

    /// Takes the content of a `moof` box that begins at byte `start` of a file
    /// of `len` bytes. `false` if it is damaged.
    pub fn push(&mut self, moof: &[u8], start: usize, len: usize) -> bool {
        boxes(moof)
            .filter(|b| b.0 == b"traf")
            .all(|(_, traf)| self.fragment(traf, start, len).is_some())
    }

    fn fragment(&mut self, traf: &[u8], start: usize, len: usize) -> Option<()> {
        if Head::id_of(traf)? != self.head.id {
            return Some(());
        }
        let most = MAX_SAMPLES.saturating_sub(self.samples.len());
        let (samples, last) = (&mut self.samples, &mut self.last);
        self.head
            .read(traf, (start, len), most, &mut self.time, &mut |raw| {
                let decoded = raw.decoded as f64;
                samples.push(Sample {
                    offset: raw.offset,
                    size: raw.size,
                    decoded,
                    shown: decoded + f64::from(raw.later),
                    key: raw.key,
                });
                *last = raw.duration;
            })
    }

    /// All that has come, as one track.
    pub fn finish(self) -> Option<Track> {
        (!self.samples.is_empty()).then(|| self.avc.track(self.samples, self.scale, self.last))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn bx(kind: &[u8; 4], body: &[u8]) -> Vec<u8> {
        let mut out = (body.len() as u32 + 8).to_be_bytes().to_vec();
        out.extend(kind);
        out.extend(body);
        out
    }

    fn words(w: &[u32]) -> Vec<u8> {
        w.iter().flat_map(|n| n.to_be_bytes()).collect()
    }

    fn segment() -> Vec<u8> {
        // Default base is the moof; duration and flags by default.
        let tfhd = words(&[0x02_0028, 1, 100, 0x1_0000]);
        let tfdt = words(&[0, 1000]);
        // Offset, flags of the first, sizes; two samples at byte 200.
        let trun = words(&[0x205, 2, 200, 0, 10, 20]);
        let traf = [bx(b"tfhd", &tfhd), bx(b"tfdt", &tfdt), bx(b"trun", &trun)].concat();
        bx(b"traf", &traf)
    }

    fn demuxer() -> Demuxer {
        let avc = Avc {
            width: 64,
            height: 32,
            length: 4,
            sps: Vec::new(),
            pps: Vec::new(),
        };
        Demuxer {
            head: Head {
                id: 1,
                default: (0, 0, 0),
            },
            scale: 1000.0,
            avc,
            time: 0,
            last: 0,
            samples: Vec::new(),
        }
    }

    #[test]
    fn the_samples_of_a_segment() {
        let mut d = demuxer();
        assert!(d.push(&segment(), 50, 1000));
        let t = d.finish().unwrap();
        let s: Vec<_> = t
            .samples
            .iter()
            .map(|s| (s.offset, s.size, s.key))
            .collect();
        assert_eq!(s, [(250, 10, true), (260, 20, false)]);
        assert!((t.duration - 0.2).abs() < 1e-9, "{}", t.duration);
    }

    #[test]
    fn damage_never_panics() {
        let good = segment();
        for i in 0..good.len() {
            demuxer().push(&good[..i], 0, 1000);
            for flip in [1 << (i % 8), 0x80, 0xff] {
                let mut data = good.clone();
                data[i] ^= flip;
                demuxer().push(&data, usize::MAX - 4, 1000);
                demuxer().push(&data, 0, 1000);
            }
        }
    }
}
