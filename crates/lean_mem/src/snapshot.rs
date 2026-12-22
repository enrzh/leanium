//! The snapshot container.
//!
//! ```text
//! file    = "LMSN" version:u16 0:u16 record*
//! record  = kind:u8 codec:u8 section:u16 a:u32 b:u32 crc:u32 payload
//! section = kind 1, a = tag, b = version of the section
//! chunk   = kind 2, a = original length, b = payload length
//! end     = kind 3, a = number of records before it
//! ```
//!
//! Numbers are little-endian. Each CRC-32 covers its record and continues the
//! one before it, so that lost, repeated and reordered records are noticed as
//! well. Chunks of several sections may be interleaved.

use std::fmt;
use std::io::Write;

use crate::{decompress, Codec, Compressor, MemError};

const MAGIC: &[u8; 4] = b"LMSN";
const VERSION: u16 = 1;
const HEADER: usize = 8;
const RECORD: usize = 16;
const SECTION: u8 = 1;
const CHUNK: u8 = 2;
const END: u8 = 3;
const DEFAULT_CHUNK: usize = 128 * 1024;
/// Upper bound for what one chunk may claim to unpack to.
const MAX_RAW: usize = 2 << 20;
/// Longest varint: 64 bits, 7 per byte.
const MAX_VARINT: usize = 10;

/// Names a section, for example `Tag(*b"TEXT")`.
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
pub struct Tag(pub [u8; 4]);

impl fmt::Debug for Tag {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "Tag({})", self.0.escape_ascii())
    }
}

/// How a column of `u32` values is written. All use 1 to 5 bytes per value;
/// the point is to turn regular columns into runs of equal bytes, which then
/// compress to almost nothing.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Column {
    /// The values themselves: for kinds, flags, name ids, lengths.
    Varint,
    /// The difference to the value before: for offsets and sorted keys.
    DeltaPrev,
    /// The difference to the value's own position, with 0 kept as it is: for
    /// links between records, where 0 means no link.
    DeltaIndex,
}

fn zigzag(d: i64) -> u64 {
    ((d << 1) ^ (d >> 63)) as u64
}

fn unzigzag(v: u64) -> i64 {
    (v >> 1) as i64 ^ -((v & 1) as i64)
}

/// Writes a snapshot to `out` while compressing it.
///
/// Open sections with [`section`](Self::section), fill them in any order, then
/// call [`finish`](Self::finish). Besides the output, this holds one chunk per
/// open section and about 300 KB for the compressor, however large the state is.
pub struct SnapshotWriter<W> {
    out: W,
    codec: Codec,
    chunk: usize,
    compressor: Compressor,
    packed: Vec<u8>,
    tags: Vec<Tag>,
    open: usize,
    records: u32,
    crc: u32,
    raw: u64,
    written: u64,
}

impl<W: Write> SnapshotWriter<W> {
    /// Starts a snapshot, compressed with [`Codec::Dense`].
    pub fn new(out: W) -> Result<Self, MemError> {
        Self::with_codec(out, Codec::Dense, DEFAULT_CHUNK)
    }

    /// Starts a snapshot with another codec and chunk size (1 KB to 1 MB).
    pub fn with_codec(mut out: W, codec: Codec, chunk: usize) -> Result<Self, MemError> {
        let mut header = [0; HEADER];
        header[..4].copy_from_slice(MAGIC);
        header[4..6].copy_from_slice(&VERSION.to_le_bytes());
        out.write_all(&header)?;
        Ok(SnapshotWriter {
            out,
            codec,
            chunk: chunk.clamp(1 << 10, 1 << 20),
            compressor: Compressor::new(),
            packed: Vec::new(),
            tags: Vec::new(),
            open: 0,
            records: 0,
            crc: 0,
            raw: 0,
            written: HEADER as u64,
        })
    }

    fn record(
        &mut self,
        kind: u8,
        codec: Codec,
        section: u16,
        a: u32,
        b: u32,
    ) -> Result<(), MemError> {
        // Only chunks have a payload.
        let payload: &[u8] = if kind == CHUNK { &self.packed } else { &[] };
        let head = record_head(kind, codec as u8, section, a, b);
        self.crc = record_crc(self.crc, &head, payload);
        self.out.write_all(&head)?;
        self.out.write_all(&self.crc.to_le_bytes())?;
        self.out.write_all(payload)?;
        self.records += 1;
        self.written += (RECORD + payload.len()) as u64;
        Ok(())
    }

    /// Opens a section. `version` describes the layout of its content; readers
    /// check it with [`SectionReader::version`]. A tag can be used once.
    pub fn section(&mut self, tag: Tag, version: u32) -> Result<SectionWriter, MemError> {
        if self.tags.contains(&tag) {
            return Err(MemError::Corrupt("section tag used twice"));
        }
        let index =
            u16::try_from(self.tags.len()).map_err(|_| MemError::Corrupt("too many sections"))?;
        self.record(
            SECTION,
            Codec::Stored,
            index,
            u32::from_le_bytes(tag.0),
            version,
        )?;
        self.tags.push(tag);
        self.open += 1;
        Ok(SectionWriter {
            index,
            buf: Vec::new(),
        })
    }

    fn write_chunk(&mut self, section: u16, data: &[u8]) -> Result<(), MemError> {
        if data.is_empty() {
            return Ok(());
        }
        let used = self.compressor.compress(self.codec, data, &mut self.packed);
        self.raw += data.len() as u64;
        self.record(
            CHUNK,
            used,
            section,
            data.len() as u32,
            self.packed.len() as u32,
        )
    }

    /// Bytes put into sections so far, as far as they have left their buffers.
    pub fn raw_bytes(&self) -> u64 {
        self.raw
    }

    /// Bytes written to the output so far.
    pub fn written_bytes(&self) -> u64 {
        self.written
    }

    /// Completes the snapshot and returns the output. All sections must have
    /// been finished; an open one would be incomplete.
    pub fn finish(mut self) -> Result<W, MemError> {
        if self.open > 0 {
            return Err(MemError::Corrupt("a section was not finished"));
        }
        self.record(END, Codec::Stored, 0, self.records, 0)?;
        self.out.flush()?;
        Ok(self.out)
    }
}

/// Collects the content of one section. Every call takes the
/// [`SnapshotWriter`] that opened it, so that several sections can be open.
#[must_use = "a section must be finished"]
pub struct SectionWriter {
    index: u16,
    buf: Vec<u8>,
}

impl SectionWriter {
    fn flush<W: Write>(&mut self, w: &mut SnapshotWriter<W>) -> Result<(), MemError> {
        w.write_chunk(self.index, &self.buf)?;
        self.buf.clear();
        Ok(())
    }

    #[inline]
    fn flush_full<W: Write>(&mut self, w: &mut SnapshotWriter<W>) -> Result<(), MemError> {
        if self.buf.len() >= w.chunk {
            self.flush(w)?;
        }
        Ok(())
    }

    /// Raw bytes, without a length.
    pub fn bytes<W: Write>(
        &mut self,
        w: &mut SnapshotWriter<W>,
        mut data: &[u8],
    ) -> Result<(), MemError> {
        while !data.is_empty() {
            let n = data.len().min(w.chunk.saturating_sub(self.buf.len()));
            self.buf.extend_from_slice(&data[..n]);
            data = &data[n..];
            self.flush_full(w)?;
        }
        Ok(())
    }

    /// A number in 1 to 10 bytes; small ones are short.
    #[inline]
    pub fn varint<W: Write>(&mut self, w: &mut SnapshotWriter<W>, v: u64) -> Result<(), MemError> {
        put_varint(&mut self.buf, v);
        self.flush_full(w)
    }

    /// A signed number, as a varint.
    pub fn signed<W: Write>(&mut self, w: &mut SnapshotWriter<W>, v: i64) -> Result<(), MemError> {
        self.varint(w, zigzag(v))
    }

    /// A float, as 8 bytes. For scroll offsets and zoom factors.
    pub fn f64<W: Write>(&mut self, w: &mut SnapshotWriter<W>, v: f64) -> Result<(), MemError> {
        self.bytes(w, &v.to_bits().to_le_bytes())
    }

    /// A string with its length.
    pub fn str<W: Write>(&mut self, w: &mut SnapshotWriter<W>, s: &str) -> Result<(), MemError> {
        self.varint(w, s.len() as u64)?;
        self.bytes(w, s.as_bytes())
    }

    /// A number of values with their count.
    pub fn column<W: Write>(
        &mut self,
        w: &mut SnapshotWriter<W>,
        kind: Column,
        values: impl ExactSizeIterator<Item = u32>,
    ) -> Result<(), MemError> {
        self.varint(w, values.len() as u64)?;
        let mut prev = 0;
        for (i, v) in values.enumerate() {
            let v = i64::from(v);
            let coded = match kind {
                Column::Varint => v as u64,
                Column::DeltaPrev => zigzag(v - std::mem::replace(&mut prev, v)),
                Column::DeltaIndex if v == 0 => 0,
                Column::DeltaIndex => zigzag(v - i as i64) + 1,
            };
            self.varint(w, coded)?;
        }
        Ok(())
    }

    /// Writes what is left. The section is complete.
    pub fn finish<W: Write>(mut self, w: &mut SnapshotWriter<W>) -> Result<(), MemError> {
        self.flush(w)?;
        w.open = w.open.saturating_sub(1);
        Ok(())
    }
}

#[inline]
fn put_varint(buf: &mut Vec<u8>, mut v: u64) {
    while v >= 0x80 {
        buf.push(v as u8 | 0x80);
        v >>= 7;
    }
    buf.push(v as u8);
}

fn record_head(kind: u8, codec: u8, section: u16, a: u32, b: u32) -> [u8; RECORD - 4] {
    let mut head = [0; RECORD - 4];
    head[0] = kind;
    head[1] = codec;
    head[2..4].copy_from_slice(&section.to_le_bytes());
    head[4..8].copy_from_slice(&a.to_le_bytes());
    head[8..].copy_from_slice(&b.to_le_bytes());
    head
}

fn record_crc(before: u32, head: &[u8], payload: &[u8]) -> u32 {
    let mut h = crc32fast::Hasher::new_with_initial(before);
    h.update(head);
    h.update(payload);
    h.finalize()
}

#[derive(Clone, Copy)]
struct ChunkRef<'a> {
    codec: Codec,
    raw: usize,
    payload: &'a [u8],
}

struct SectionInfo<'a> {
    tag: Tag,
    version: u32,
    raw: usize,
    chunks: Vec<ChunkRef<'a>>,
}

/// A snapshot that has been checked and can be read.
pub struct Snapshot<'a> {
    sections: Vec<SectionInfo<'a>>,
}

fn u32_at(data: &[u8], at: usize) -> u32 {
    let mut b = [0; 4];
    b.copy_from_slice(&data[at..at + 4]);
    u32::from_le_bytes(b)
}

impl<'a> Snapshot<'a> {
    /// Checks the structure and all checksums. Decompresses nothing yet.
    ///
    /// A snapshot that passes was written completely by [`SnapshotWriter`],
    /// short of deliberate forgery. Reading a forged one gives errors or wrong
    /// values, never a panic, and allocates at most in proportion to what its
    /// chunks really contain.
    pub fn parse(data: &'a [u8]) -> Result<Self, MemError> {
        let header = data.get(..HEADER).ok_or(MemError::Truncated)?;
        if &header[..4] != MAGIC || header[4..] != [VERSION as u8, (VERSION >> 8) as u8, 0, 0] {
            return Err(MemError::UnsupportedFormat);
        }
        let mut sections: Vec<SectionInfo<'a>> = Vec::new();
        let mut rest = &data[HEADER..];
        let (mut crc, mut records) = (0, 0u32);
        loop {
            let (head, tail) = rest.split_at_checked(RECORD).ok_or(MemError::Truncated)?;
            let (kind, codec) = (head[0], head[1]);
            let section = usize::from(u16::from_le_bytes([head[2], head[3]]));
            let (a, b) = (u32_at(head, 4), u32_at(head, 8));
            let len = if kind == CHUNK { b as usize } else { 0 };
            let (payload, tail) = tail.split_at_checked(len).ok_or(MemError::Truncated)?;
            crc = record_crc(crc, &head[..RECORD - 4], payload);
            if crc != u32_at(head, RECORD - 4) {
                return Err(MemError::Checksum);
            }
            rest = tail;
            match kind {
                SECTION => {
                    let tag = Tag(a.to_le_bytes());
                    if section != sections.len() || sections.iter().any(|s| s.tag == tag) {
                        return Err(MemError::Corrupt("section out of order"));
                    }
                    sections.push(SectionInfo {
                        tag,
                        version: b,
                        raw: 0,
                        chunks: Vec::new(),
                    });
                }
                CHUNK => {
                    let info = sections
                        .get_mut(section)
                        .ok_or(MemError::Corrupt("chunk without a section"))?;
                    let codec = Codec::from_u8(codec).ok_or(MemError::UnsupportedFormat)?;
                    let raw = a as usize;
                    if raw == 0 || raw > MAX_RAW || (codec == Codec::Stored && raw != len) {
                        return Err(MemError::Corrupt("chunk has an impossible length"));
                    }
                    info.raw += raw;
                    info.chunks.push(ChunkRef {
                        codec,
                        raw,
                        payload,
                    });
                }
                END if a != records => return Err(MemError::Corrupt("records are missing")),
                END if !rest.is_empty() => return Err(MemError::Corrupt("data after the end")),
                END => return Ok(Snapshot { sections }),
                _ => return Err(MemError::UnsupportedFormat),
            }
            records += 1;
        }
    }

    /// Tags and versions of all sections, in the order they were opened.
    pub fn sections(&self) -> impl Iterator<Item = (Tag, u32)> + '_ {
        self.sections.iter().map(|s| (s.tag, s.version))
    }

    /// Starts reading a section.
    pub fn section(&self, tag: Tag) -> Result<SectionReader<'_>, MemError> {
        let info = self
            .sections
            .iter()
            .find(|s| s.tag == tag)
            .ok_or(MemError::MissingSection)?;
        Ok(SectionReader {
            version: info.version,
            chunks: &info.chunks,
            buf: Vec::new(),
            pos: 0,
            packed: info.raw,
        })
    }
}

/// Reads a section front to back, one chunk in memory at a time. Values have
/// to be read in the order and with the methods they were written with.
pub struct SectionReader<'a> {
    version: u32,
    chunks: &'a [ChunkRef<'a>],
    buf: Vec<u8>,
    pos: usize,
    /// Original bytes in the chunks that are still compressed.
    packed: usize,
}

impl SectionReader<'_> {
    /// The version given to [`SnapshotWriter::section`].
    pub fn version(&self) -> u32 {
        self.version
    }

    /// Bytes that have not been read.
    pub fn remaining(&self) -> usize {
        self.buf.len() - self.pos + self.packed
    }

    /// Unpacks the next chunk. The current one must be used up.
    fn next_chunk(&mut self) -> Result<(), MemError> {
        let (first, rest) = self.chunks.split_first().ok_or(MemError::Truncated)?;
        self.buf.clear();
        self.pos = 0;
        self.chunks = rest;
        self.packed -= first.raw;
        // Real data stays far below DEFLATE's limit of about 1030 to 1. This
        // keeps a forged length from costing memory.
        if first.raw / 1100 > first.payload.len() {
            return Err(MemError::Corrupt("chunk has an impossible length"));
        }
        self.buf.resize(first.raw, 0);
        let result = decompress(first.codec, first.payload, &mut self.buf);
        if result.is_err() {
            self.buf.clear();
        }
        result
    }

    /// Appends the next `n` bytes to `out`.
    pub fn bytes(&mut self, n: usize, out: &mut Vec<u8>) -> Result<(), MemError> {
        if n > self.remaining() {
            return Err(MemError::Truncated);
        }
        let mut left = n;
        while left > 0 {
            if self.pos == self.buf.len() {
                self.next_chunk()?;
            }
            let part = left.min(self.buf.len() - self.pos);
            out.extend_from_slice(&self.buf[self.pos..self.pos + part]);
            self.pos += part;
            left -= part;
        }
        Ok(())
    }

    #[inline]
    fn byte(&mut self) -> Result<u8, MemError> {
        if self.pos == self.buf.len() {
            self.next_chunk()?;
        }
        let b = *self.buf.get(self.pos).ok_or(MemError::Truncated)?;
        self.pos += 1;
        Ok(b)
    }

    /// Reads what [`SectionWriter::varint`] wrote.
    #[inline]
    pub fn varint(&mut self) -> Result<u64, MemError> {
        let first = self.byte()?;
        if first < 0x80 {
            return Ok(u64::from(first));
        }
        let mut v = u64::from(first & 0x7f);
        for i in 1..MAX_VARINT {
            let b = self.byte()?;
            v |= u64::from(b & 0x7f) << (7 * i);
            if b < 0x80 {
                return Ok(v);
            }
        }
        Err(MemError::Corrupt("number is too long"))
    }

    /// A [`varint`](Self::varint) that must fit 32 bits.
    #[inline]
    pub fn varint32(&mut self) -> Result<u32, MemError> {
        u32::try_from(self.varint()?).map_err(|_| MemError::Corrupt("number is too large"))
    }

    /// Reads what [`SectionWriter::signed`] wrote.
    pub fn signed(&mut self) -> Result<i64, MemError> {
        self.varint().map(unzigzag)
    }

    /// Reads what [`SectionWriter::f64`] wrote.
    pub fn f64(&mut self) -> Result<f64, MemError> {
        let mut bits = 0;
        for i in 0..8 {
            bits |= u64::from(self.byte()?) << (8 * i);
        }
        Ok(f64::from_bits(bits))
    }

    /// The next `n` bytes as text.
    pub fn text(&mut self, n: usize) -> Result<String, MemError> {
        if n > self.remaining() {
            return Err(MemError::Truncated);
        }
        // Reserve only what is really there, in case the lengths are forged.
        let mut out = Vec::with_capacity(n.min(MAX_RAW));
        self.bytes(n, &mut out)?;
        String::from_utf8(out).map_err(|_| MemError::Corrupt("text is not UTF-8"))
    }

    /// Reads what [`SectionWriter::str`] wrote.
    pub fn str(&mut self) -> Result<String, MemError> {
        let n = self.varint()?;
        self.text(usize::try_from(n).map_err(|_| MemError::Truncated)?)
    }

    /// Reads what [`SectionWriter::column`] wrote; `kind` must be the same.
    pub fn column(&mut self, kind: Column) -> Result<Vec<u32>, MemError> {
        let count = self.varint()?;
        // Every value takes at least a byte.
        if count > self.remaining() as u64 {
            return Err(MemError::Truncated);
        }
        let count = count as usize;
        let mut out = Vec::with_capacity(count.min(MAX_RAW));
        let mut prev = 0i64;
        for i in 0..count {
            let v = self.varint()?;
            let value = match kind {
                Column::Varint => i64::try_from(v).ok(),
                Column::DeltaPrev => prev.checked_add(unzigzag(v)),
                Column::DeltaIndex if v == 0 => Some(0),
                Column::DeltaIndex => (i as i64).checked_add(unzigzag(v - 1)),
            };
            prev = value.unwrap_or(-1);
            out.push(
                u32::try_from(prev).map_err(|_| MemError::Corrupt("column value out of range"))?,
            );
        }
        Ok(out)
    }

    /// Checks that everything has been read.
    pub fn end(self) -> Result<(), MemError> {
        if self.remaining() == 0 {
            Ok(())
        } else {
            Err(MemError::Corrupt("section has unread data"))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const A: Tag = Tag(*b"AAAA");
    const B: Tag = Tag(*b"BBBB");

    fn links() -> Vec<u32> {
        (0..5000u32)
            .map(|i| if i % 7 == 0 { 0 } else { i + 1 + i % 3 })
            .collect()
    }

    fn sample(codec: Codec) -> Vec<u8> {
        let mut w = SnapshotWriter::with_codec(Vec::new(), codec, 1024).unwrap();
        let mut a = w.section(A, 3).unwrap();
        let mut b = w.section(B, 1).unwrap();
        for i in 0..300u64 {
            a.str(&mut w, &format!("Wert {i} für alle")).unwrap();
            b.varint(&mut w, i * i * i * 1_000_003).unwrap();
        }
        a.f64(&mut w, -1.5).unwrap();
        a.signed(&mut w, i64::MIN).unwrap();
        for kind in [Column::Varint, Column::DeltaPrev, Column::DeltaIndex] {
            b.column(&mut w, kind, links().into_iter()).unwrap();
            b.column(&mut w, kind, [u32::MAX, 0, u32::MAX].into_iter())
                .unwrap();
        }
        b.finish(&mut w).unwrap();
        a.finish(&mut w).unwrap();
        w.finish().unwrap()
    }

    fn read(data: &[u8]) -> Result<(), MemError> {
        let s = Snapshot::parse(data)?;
        let (mut a, mut b) = (s.section(A)?, s.section(B)?);
        assert_eq!(a.version(), 3);
        for i in 0..300u64 {
            assert_eq!(a.str()?, format!("Wert {i} für alle"));
            assert_eq!(b.varint()?, i * i * i * 1_000_003);
        }
        assert_eq!(a.f64()?, -1.5);
        assert_eq!(a.signed()?, i64::MIN);
        a.end()?;
        for kind in [Column::Varint, Column::DeltaPrev, Column::DeltaIndex] {
            assert_eq!(b.column(kind)?, links());
            assert_eq!(b.column(kind)?, [u32::MAX, 0, u32::MAX]);
        }
        b.end()
    }

    #[test]
    fn round_trip() {
        for codec in [Codec::Stored, Codec::Fast, Codec::Dense] {
            let data = sample(codec);
            read(&data).unwrap();
            assert_eq!(
                Snapshot::parse(&data)
                    .unwrap()
                    .sections()
                    .collect::<Vec<_>>(),
                [(A, 3), (B, 1)]
            );
        }
        assert!(sample(Codec::Dense).len() * 2 < sample(Codec::Stored).len());
    }

    #[test]
    fn every_damaged_byte_and_every_cut_is_noticed() {
        let data = sample(Codec::Dense);
        for cut in 0..data.len() {
            assert!(Snapshot::parse(&data[..cut]).is_err(), "cut at {cut}");
        }
        for i in 0..data.len() {
            let mut bad = data.clone();
            bad[i] ^= 1 << (i % 8);
            assert!(Snapshot::parse(&bad).is_err(), "damage at {i}");
        }
        let mut long = data.clone();
        long.push(0);
        assert!(Snapshot::parse(&long).is_err());
    }

    /// Rewrites all checksums, so that damage gets past them.
    fn fix_checksums(data: &mut [u8]) {
        let (mut at, mut crc) = (HEADER, 0);
        while at + RECORD <= data.len() {
            let len = if data[at] == CHUNK {
                u32_at(data, at + 8) as usize
            } else {
                0
            };
            if len > data.len() - at - RECORD {
                return;
            }
            let (head, payload) = (at..at + RECORD - 4, at + RECORD..at + RECORD + len);
            crc = record_crc(crc, &data[head], &data[payload]);
            data[at + RECORD - 4..at + RECORD].copy_from_slice(&crc.to_le_bytes());
            at += RECORD + len;
        }
    }

    #[test]
    fn forged_snapshots_do_not_panic() {
        // Reads whatever is there with every method.
        fn drain(data: &[u8]) -> Result<(), MemError> {
            let s = Snapshot::parse(data)?;
            for (tag, _) in s.sections() {
                for method in 0..5 {
                    let mut r = s.section(tag)?;
                    let step = |r: &mut SectionReader| match method {
                        0 => r.str().map(drop),
                        1 => r.column(Column::DeltaPrev).map(drop),
                        2 => r.column(Column::DeltaIndex).map(drop),
                        3 => r.varint32().map(drop),
                        _ => r.bytes(1000, &mut Vec::new()),
                    };
                    while r.remaining() > 0 && step(&mut r).is_ok() {}
                    let _ = r.end();
                }
            }
            Ok(())
        }
        let mut parsed = 0;
        for codec in [Codec::Stored, Codec::Fast, Codec::Dense] {
            let data = sample(codec);
            let mut x = 99u32;
            for _ in 0..1500 {
                x = x.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                let mut bad = data.clone();
                let i = (x >> 8) as usize % bad.len();
                bad[i] = x as u8;
                fix_checksums(&mut bad);
                parsed += usize::from(drain(&bad).is_ok());
            }
        }
        assert!(
            parsed > 1000,
            "the forgeries never got past the checks: {parsed}"
        );
    }

    #[test]
    fn misuse_is_an_error() {
        let mut w = SnapshotWriter::new(Vec::new()).unwrap();
        let a = w.section(A, 1).unwrap();
        assert!(w.section(A, 1).is_err());
        a.finish(&mut w).unwrap();
        let data = w.finish().unwrap();
        let s = Snapshot::parse(&data).unwrap();
        assert!(matches!(s.section(B), Err(MemError::MissingSection)));
        assert!(matches!(
            s.section(A).unwrap().varint(),
            Err(MemError::Truncated)
        ));

        let mut w = SnapshotWriter::new(Vec::new()).unwrap();
        let _open = w.section(A, 1).unwrap();
        assert!(w.finish().is_err());

        struct Full;
        impl Write for Full {
            fn write(&mut self, _: &[u8]) -> std::io::Result<usize> {
                Err(std::io::ErrorKind::StorageFull.into())
            }
            fn flush(&mut self) -> std::io::Result<()> {
                Ok(())
            }
        }
        assert!(matches!(SnapshotWriter::new(Full), Err(MemError::Io(_))));
    }
}
