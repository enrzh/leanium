//! The tables of the video track of an MP4 file (ISO/IEC 14496-12 and -15):
//! where its samples are and when they are shown, for files with one sample
//! table; those in fragments are read by [`fmp4`](crate::fmp4).
//! Every number comes from the page: all reads are checked.

use lean_sys::aac::{Codec as Sound, Config};
use lean_sys::video::{decodes, Codec, Coding};

/// Boxes that are looked at in one place, and samples of a track.
const MAX_BOXES: usize = 1024;
pub(crate) const MAX_SAMPLES: usize = 500_000;

/// What the file has for pictures.
pub(crate) enum Video {
    /// No film: sound only, or not an MP4 file at all.
    None,
    /// A film that cannot be shown: another codec or damage.
    Unsupported,
    /// The samples are in fragments after the `moov` box.
    Fragmented,
    Track(Box<Track>),
}

/// One picture. Times are in seconds.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct Sample {
    pub offset: usize,
    pub size: usize,
    /// When it is decoded; never later than `shown`.
    pub decoded: f64,
    pub shown: f64,
    /// Decoding can start here.
    pub key: bool,
}

pub(crate) struct Track {
    /// As the file says, turning aside.
    pub width: u32,
    pub height: u32,
    pub coding: Coding,
    pub duration: f64,
    /// In the order of decoding.
    pub samples: Vec<Sample>,
}

/// The kinds and contents of the boxes in `data`.
pub(crate) fn boxes(mut data: &[u8]) -> impl Iterator<Item = (&[u8; 4], &[u8])> {
    std::iter::from_fn(move || {
        let (short, rest) = data.split_first_chunk::<4>()?;
        let (kind, mut rest) = rest.split_first_chunk::<4>()?;
        let mut head = 8;
        let size = match u32::from_be_bytes(*short) {
            0 => u64::MAX,
            1 => {
                let (long, after) = rest.split_first_chunk::<8>()?;
                (rest, head) = (after, 16);
                u64::from_be_bytes(*long)
            }
            n => n.into(),
        };
        let len = usize::try_from(size.checked_sub(head)?)
            .unwrap_or(usize::MAX)
            .min(rest.len());
        let (body, after) = rest.split_at(len);
        data = after;
        Some((kind, body))
    })
    .take(MAX_BOXES)
}

pub(crate) fn child<'a>(data: &'a [u8], kind: &[u8; 4]) -> Option<&'a [u8]> {
    boxes(data).find(|b| b.0 == kind).map(|b| b.1)
}

/// A number of `n` bytes, at most 8, at `at`.
pub(crate) fn number(data: &[u8], at: usize, n: usize) -> Option<u64> {
    let bytes = data.get(at..at.checked_add(n)?)?;
    Some(bytes.iter().fold(0, |v, b| v << 8 | u64::from(*b)))
}

pub(crate) fn number32(data: &[u8], at: usize) -> Option<u32> {
    number(data, at, 4).map(|n| n as u32)
}

/// The entries of a table: after version, flags and, `before` bytes further,
/// their count, `width` bytes each.
fn table(data: &[u8], before: usize, width: usize) -> Option<impl Iterator<Item = &[u8]>> {
    let count = number32(data, 4 + before)? as usize;
    let all = data.get(8 + before..)?;
    (count <= all.len() / width).then(|| all.chunks_exact(width).take(count))
}

/// What the head of a box says: its kind, the bytes of the head, and those of
/// the whole box, `None` if it goes to the end.
pub(crate) fn box_head(data: &[u8]) -> Option<([u8; 4], usize, Option<u64>)> {
    let short = number32(data, 0)?;
    let kind = data.get(4..8)?.try_into().ok()?;
    Some(match short {
        0 => (kind, 8, None),
        1 => (kind, 16, Some(number(data, 8, 8)?)),
        n => (kind, 8, Some(n.into())),
    })
}

/// The pictures of a file that is all here.
#[cfg(test)]
fn video(file: &[u8]) -> Video {
    if file.get(4..8) != Some(&b"ftyp"[..]) {
        return Video::None;
    }
    match child(file, b"moov") {
        Some(moov) => video_of(moov, file.len()),
        None => Video::None,
    }
}

/// The pictures of a file of `len` bytes, by the content of its `moov` box.
pub(crate) fn video_of(moov: &[u8], len: usize) -> Video {
    let Some((_, media)) = media_of(moov, b"vide") else {
        return Video::None;
    };
    if child(moov, b"mvex").is_some() {
        return Video::Fragmented;
    }
    match track(media, len) {
        Some(track) => Video::Track(Box::new(track)),
        None => Video::Unsupported,
    }
}

/// The first track of a `moov` box of a kind, such as `vide` or `soun`, and its
/// `mdia` box.
pub(crate) fn media_of<'a>(moov: &'a [u8], kind: &[u8; 4]) -> Option<(&'a [u8], &'a [u8])> {
    boxes(moov)
        .filter(|b| b.0 == b"trak")
        .find_map(|(_, trak)| {
            let media = child(trak, b"mdia")?;
            // Version and flags, a zero, then the kind of the track.
            (child(media, b"hdlr")?.get(8..12)? == kind).then_some((trak, media))
        })
}

fn track(media: &[u8], file: usize) -> Option<Track> {
    let scale = scale(media)?;
    let stbl = child(child(media, b"minf")?, b"stbl")?;
    let shape = shape(stbl)?;

    // Sizes: one for all, or one each.
    let sizes = child(stbl, b"stsz")?;
    let same = number32(sizes, 4)? as usize;
    let count = number32(sizes, 8)? as usize;
    if count == 0 || count > MAX_SAMPLES {
        return None;
    }
    let mut samples = Vec::new();
    samples.try_reserve_exact(count).ok()?;
    for i in 0..count {
        let size = match same {
            0 => number32(sizes, 12 + i * 4)? as usize,
            n => n,
        };
        samples.push(Sample {
            offset: 0,
            size,
            decoded: 0.0,
            shown: 0.0,
            key: false,
        });
    }

    // Where they are: chunks, and how many samples each has.
    let chunks: Vec<u64> = match child(stbl, b"stco") {
        Some(t) => table(t, 0, 4)?.filter_map(|e| number(e, 0, 4)).collect(),
        None => table(child(stbl, b"co64")?, 0, 8)?
            .filter_map(|e| number(e, 0, 8))
            .collect(),
    };
    let mut runs = table(child(stbl, b"stsc")?, 0, 12)?
        .filter_map(|e| Some((number32(e, 0)? as usize, number32(e, 4)? as usize)))
        .peekable();
    let (mut at, mut each) = (0, 0);
    for (i, &start) in chunks.iter().enumerate() {
        while let Some((_, n)) = runs.next_if(|r| r.0 <= i + 1) {
            each = n;
        }
        let mut offset = usize::try_from(start).ok()?;
        for _ in 0..each {
            let Some(sample) = samples.get_mut(at) else {
                break;
            };
            sample.offset = offset;
            offset = offset.checked_add(sample.size)?;
            if offset > file {
                return None;
            }
            at += 1;
        }
    }
    if at != count {
        return None;
    }

    // When they are decoded.
    let (mut at, mut time, mut last) = (0, 0u64, 0);
    for run in table(child(stbl, b"stts")?, 0, 8)? {
        let (n, delta) = (number32(run, 0)? as usize, number32(run, 4)?);
        for sample in samples.iter_mut().skip(at).take(n) {
            sample.decoded = time as f64;
            sample.shown = sample.decoded;
            time = time.saturating_add(delta.into());
        }
        at = at.saturating_add(n).min(count);
        last = delta;
    }
    // How much later they are shown.
    if let Some(offsets) = child(stbl, b"ctts") {
        let mut at = 0;
        for run in table(offsets, 0, 8)? {
            let n = number32(run, 0)? as usize;
            // Signed in version 1, and in practice in version 0 too.
            let by = f64::from(number32(run, 4)? as i32);
            for sample in samples.iter_mut().skip(at).take(n) {
                sample.shown = sample.decoded + by;
            }
            at = at.saturating_add(n).min(count);
        }
    }
    // Without a table of key samples every one is.
    match child(stbl, b"stss") {
        Some(keys) => {
            for entry in table(keys, 0, 4)? {
                let index = (number32(entry, 0)? as usize).checked_sub(1)?;
                samples.get_mut(index)?.key = true;
            }
        }
        None => samples.iter_mut().for_each(|s| s.key = true),
    }

    Some(shape.track(samples, scale, last))
}

/// Units of time in a second.
pub(crate) fn scale(media: &[u8]) -> Option<f64> {
    let header = child(media, b"mdhd")?;
    // Times of 4 or of 8 bytes come before the scale.
    let scale = f64::from(number32(
        header,
        if header.first() == Some(&1) { 20 } else { 12 },
    )?);
    (scale > 0.0).then_some(scale)
}

/// The size of the pictures of a track, and how they are coded.
#[derive(Debug, PartialEq)]
pub(crate) struct Shape {
    pub width: u32,
    pub height: u32,
    pub coding: Coding,
}

/// By the sample description; `None` for a codec that is not decoded here.
pub(crate) fn shape(stbl: &[u8]) -> Option<Shape> {
    // Version, flags, a count, then the first description.
    let (kind, entry) = boxes(child(stbl, b"stsd")?.get(8..)?).next()?;
    let width = number(entry, 24, 2)? as u32;
    let height = number(entry, 26, 2)? as u32;
    let more = entry.get(78..)?;
    let coding = match kind {
        b"avc1" | b"avc3" => avc(child(more, b"avcC")?, kind == b"avc3")?,
        b"hvc1" | b"hev1" if decodes(Codec::Hevc) => {
            let record = child(more, b"hvcC")?;
            if !lean_sys::video::hevc_record(record) {
                return None;
            }
            Coding::Hevc(record.to_vec())
        }
        b"vp09" if decodes(Codec::Vp9) => Coding::Vp9,
        b"av01" if decodes(Codec::Av1) => Coding::Av1(child(more, b"av1C")?.to_vec()),
        _ => return None,
    };
    Some(Shape {
        width,
        height,
        coding,
    })
}

#[test]
fn avc3_can_wait_for_parameter_sets() {
    let record = [1, 77, 64, 10, 255, 224, 0];
    assert!(avc(&record, true).is_some());
    assert!(avc(&record, false).is_none());
    assert!(avc(&record[..6], true).is_none());
}

/// By an `avcC` record.
fn avc(config: &[u8], in_band: bool) -> Option<Coding> {
    let length = (config.get(4)? & 3) + 1;
    let mut at = 6;
    let mut sets = |count: u8| -> Option<Vec<Vec<u8>>> {
        let mut out = Vec::new();
        for _ in 0..count {
            let len = number(config, at, 2)? as usize;
            out.push(config.get(at + 2..at + 2 + len)?.to_vec());
            at += 2 + len;
        }
        Some(out)
    };
    let sps = sets(config.get(5)? & 31)?;
    let count = *config.get(at)?;
    let mut at = at + 1;
    let mut pps = Vec::new();
    for _ in 0..count {
        let len = number(config, at, 2)? as usize;
        pps.push(config.get(at + 2..at + 2 + len)?.to_vec());
        at += 2 + len;
    }
    if length == 3 || (!in_band && (sps.is_empty() || pps.is_empty())) {
        return None;
    }
    Some(Coding::Avc { length, sps, pps })
}

/// How the sound of a track is coded; `None` for a codec that is not decoded
/// here.
pub(crate) fn sound(stbl: &[u8]) -> Option<Config> {
    let (kind, entry) = boxes(child(stbl, b"stsd")?.get(8..)?).next()?;
    // Files of QuickTime have more fields here.
    let more = if number(entry, 8, 2)? == 1 { 16 } else { 0 };
    match kind {
        b"mp4a" => aac(entry, more),
        b"Opus" => opus(child(entry.get(28 + more..)?, b"dOps")?),
        _ => None,
    }
}

/// By a `dOps` box, which is an `OpusHead` with its numbers the other way round.
fn opus(data: &[u8]) -> Option<Config> {
    let (&[version, channels, s0, s1, r0, r1, r2, r3, g0, g1], rest) =
        data.split_first_chunk::<10>()?;
    if version != 0 {
        return None;
    }
    let mut head = b"OpusHead\x01".to_vec();
    head.extend([channels, s1, s0, r3, r2, r1, r0, g1, g0]);
    head.extend(rest.iter().take(1 + 2 + 255));
    Config::of(Sound::Opus, &head)
}

fn aac(entry: &[u8], more: usize) -> Option<Config> {
    // Version and flags, then descriptors in each other: that of the stream,
    // of its decoder, and what this one needs.
    let stream = descriptor(child(entry.get(28 + more..)?, b"esds")?.get(4..)?, 3)?;
    let flags = *stream.get(2)?;
    let mut at = 3;
    if flags & 0x80 != 0 {
        at += 2;
    }
    if flags & 0x40 != 0 {
        at += 1 + usize::from(*stream.get(at)?);
    }
    if flags & 0x20 != 0 {
        at += 2;
    }
    let decoder = descriptor(stream.get(at..)?, 4)?;
    // MPEG-4 audio, or AAC of MPEG-2 with low complexity.
    if !matches!(decoder.first()?, 0x40 | 0x67) {
        return None;
    }
    Config::parse(descriptor(decoder.get(13..)?, 5)?)
}

/// The content of the descriptor that `data` begins with (ISO/IEC 14496-1,
/// 8.3.3), if it has this tag.
fn descriptor(data: &[u8], tag: u8) -> Option<&[u8]> {
    if *data.first()? != tag {
        return None;
    }
    let mut len = 0;
    for i in 1..=4 {
        let byte = *data.get(i)?;
        len = len << 7 | usize::from(byte & 0x7f);
        if byte & 0x80 == 0 {
            return data.get(i + 1..(i + 1).checked_add(len)?);
        }
    }
    None
}

impl Shape {
    /// The track of these samples, their times still in units of `scale`;
    /// `last` is how long the last one lasts.
    pub fn track(self, mut samples: Vec<Sample>, scale: f64, last: u32) -> Track {
        // The first picture is shown at 0.
        let start = samples
            .iter()
            .map(|s| s.shown)
            .fold(f64::INFINITY, f64::min);
        let mut end = 0.0f64;
        for s in &mut samples {
            s.shown = (s.shown - start) / scale;
            s.decoded = ((s.decoded - start) / scale).min(s.shown);
            end = end.max(s.shown);
        }
        Track {
            width: self.width,
            height: self.height,
            coding: self.coding,
            duration: end + f64::from(last) / scale,
            samples,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const RED: &[u8] = include_bytes!("../tests/data/red.mp4");

    #[test]
    fn the_tables_of_a_small_film() {
        let Video::Track(t) = video(RED) else {
            panic!("no track")
        };
        assert_eq!((t.width, t.height, t.samples.len()), (64, 32, 4));
        assert!((t.duration - 0.4).abs() < 0.01, "{}", t.duration);
        assert!(t.samples[0].key && t.samples[0].shown.abs() < 1e-9);
        assert!(t
            .samples
            .iter()
            .all(|s| s.decoded <= s.shown && s.offset + s.size <= RED.len()));
    }

    #[test]
    fn a_description_of_opus() {
        let data = [0, 2, 1, 0x38, 0, 0, 0xbb, 0x80, 0, 0, 0];
        let config = opus(&data).unwrap();
        assert_eq!((config.codec(), config.channels()), (Sound::Opus, 2));
        assert_eq!(config.raw(), b"OpusHead\x01\x02\x38\x01\x80\xbb\0\0\0\0\0");
        assert!((0..data.len()).all(|n| opus(&data[..n]).is_none()));
    }

    #[test]
    fn damage_never_panics() {
        for i in 0..RED.len() {
            video(&RED[..i]);
            for flip in [1 << (i % 8), 0x80, 0xff] {
                let mut data = RED.to_vec();
                data[i] ^= flip;
                video(&data);
            }
        }
    }
}
