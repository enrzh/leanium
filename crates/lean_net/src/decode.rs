//! Content-Encoding decoding and size-limited body reading.

use std::io::{self, BufRead, BufReader, Read};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::time::Instant;

use crate::NetError;

/// Decoded output below this is never judged by its expansion ratio.
const RATIO_FREE: usize = 16 * 1024 * 1024;
/// Decoded bytes per encoded byte above which a large body is a decompression bomb. gzip cannot
/// exceed about 1030:1, so a real gzip body never trips this; brotli can reach millions to one on
/// zeros, which is what this is for.
const MAX_EXPANSION: u64 = 1000;
/// Most bytes asked of a reader at once when it reads straight into pages.
const READ_STEP: usize = 256 * 1024;
/// `Content-Encoding` lists longer than this, `identity` aside, are refused (each layer is a decoder
/// with buffers, and multiplies the work a server can cause).
const MAX_ENCODINGS: usize = 2;

/// Bytes that [`crate::sniff_mime`] looks at.
pub(crate) const SNIFF: usize = 512;

/// Read at most `limit` bytes from `r`. If more data exists, returns `TooLarge`.
#[cfg(test)]
pub(crate) fn read_limited(r: &mut dyn Read, limit: usize) -> Result<Vec<u8>, NetError> {
    let mut out = Vec::new();
    read_chunks(r, limit, None, 0, &mut |d| {
        out.extend_from_slice(d);
        Ok(())
    })?;
    Ok(out)
}

/// Hands what `r` yields to `sink` as it arrives and returns the number of bytes. The first chunk
/// has at least `first` bytes unless the body is shorter. An empty body yields no chunk.
///
/// More than `limit` bytes are `TooLarge`; nothing past the limit is handed on. With `raw` (a
/// counter of the encoded bytes consumed so far) a body that expands by more than
/// [`MAX_EXPANSION`] is stopped too, once it passes [`RATIO_FREE`].
pub(crate) fn read_chunks(
    r: &mut dyn Read,
    limit: usize,
    raw: Option<&std::sync::atomic::AtomicU64>,
    first: usize,
    sink: &mut dyn FnMut(&[u8]) -> Result<(), NetError>,
) -> Result<usize, NetError> {
    read_chunks_from(r, limit, raw, first, 0, sink)
}

/// [`read_chunks`] for a body of which `start` bytes were read and handed on already.
fn read_chunks_from(
    r: &mut dyn Read,
    limit: usize,
    raw: Option<&std::sync::atomic::AtomicU64>,
    first: usize,
    start: usize,
    sink: &mut dyn FnMut(&[u8]) -> Result<(), NetError>,
) -> Result<usize, NetError> {
    let mut buf = [0u8; 16 * 1024];
    let (mut total, mut held) = (start, 0usize);
    loop {
        let n = match r.read(&mut buf[held..]) {
            Ok(0) => break,
            Ok(n) => n,
            Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
            Err(e) => return Err(map_read_error(e)),
        };
        if n > limit - total {
            return Err(NetError::TooLarge { limit });
        }
        total += n;
        held += n;
        if let Some(raw) = raw {
            if total > RATIO_FREE && total as u64 / MAX_EXPANSION > raw.load(std::sync::atomic::Ordering::Relaxed).max(1) {
                return Err(NetError::TooLarge { limit: total });
            }
        }
        if total >= first {
            sink(&buf[..held])?;
            held = 0;
        }
    }
    if held > 0 {
        sink(&buf[..held])?;
    }
    Ok(total)
}

/// [`read_chunks`] for a body that is kept: the decoder (or the socket) reads straight into the
/// pages `pages` holds (a zeroed region of the size expected, which costs nothing until it is
/// written), and `sink` gets slices of them, so no 16 KiB buffer sits in between and nothing is
/// copied. The region grows if the body is larger than expected (the new part is zeroed first) and
/// is cut to the length of the body at the end. A body longer than `keep_up_to` is not kept: the
/// pages are dropped after `sink` has seen what they held, and the rest streams through the
/// ordinary buffer (`*pages` is `None` then). Limits, the first chunk and the expansion check are
/// those of [`read_chunks`].
pub(crate) fn read_pages(
    r: &mut dyn Read,
    limit: usize,
    raw: Option<&std::sync::atomic::AtomicU64>,
    first: usize,
    pages: &mut Option<lean_mem::PageVec<u8>>,
    keep_up_to: usize,
    sink: &mut dyn FnMut(&[u8]) -> Result<(), NetError>,
) -> Result<usize, NetError> {
    let Some(mut v) = pages.take() else { return read_chunks(r, limit, raw, first, sink) };
    let (mut total, mut given, mut grown) = (0usize, 0usize, false);
    loop {
        if total == v.len() {
            // More than expected: room for at least one byte (a read into nothing would look like the end).
            // The first step is small: a body that is exactly as long as expected needs a spare byte to
            // be seen to end, and the growth is zeroed memory. A body that goes on grows by a quarter.
            let step = if grown { (total / 4).clamp(64 * 1024, 16 << 20) } else { 64 * 1024 }.min(limit.saturating_sub(total) + 1);
            grown = true;
            v.resize(total + step, 0);
        }
        let end = v.len().min(total + READ_STEP);
        let n = match r.read(&mut v[total..end]) {
            Ok(0) => break,
            Ok(n) => n,
            Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
            Err(e) => return Err(map_read_error(e)),
        };
        if n > limit - total {
            return Err(NetError::TooLarge { limit });
        }
        total += n;
        if let Some(raw) = raw {
            if total > RATIO_FREE && total as u64 / MAX_EXPANSION > raw.load(std::sync::atomic::Ordering::Relaxed).max(1) {
                return Err(NetError::TooLarge { limit: total });
            }
        }
        if total > keep_up_to {
            // Too large to keep: hand on what is there, let the pages go, carry on with the buffer.
            sink(&v[given..total])?;
            drop(v);
            return read_chunks_from(r, limit, raw, 0, total, sink);
        }
        if total >= first {
            sink(&v[given..total])?;
            given = total;
        }
    }
    if given < total {
        sink(&v[given..total])?;
    }
    v.truncate(total);
    v.shrink_to_fit();
    *pages = Some(v);
    Ok(total)
}

fn map_read_error(e: io::Error) -> NetError {
    // ureq wraps its own errors inside io::Error.
    if let Some(inner) = e.get_ref().and_then(|i| i.downcast_ref::<ureq::Error>()) {
        return crate::client::map_ureq_error(inner);
    }
    // The HTTP/2 body reader carries a `NetError`.
    if let Some(inner) = e.get_ref().and_then(|i| i.downcast_ref::<NetError>()) {
        return inner.clone();
    }
    match e.kind() {
        io::ErrorKind::TimedOut | io::ErrorKind::WouldBlock => NetError::Timeout,
        _ => NetError::Protocol(format!("body read failed: {e}")),
    }
}

/// What holds for the bytes between two decoders. A decoder can take in any number of them and yield
/// nothing (empty gzip members), so that whoever reads the last one never gets to look at the clock.
#[derive(Clone, Default)]
pub(crate) struct Between {
    /// The size limit of the body.
    pub limit: usize,
    /// The encoded bytes consumed so far, for the expansion check of [`read_chunks`].
    pub raw: Option<Arc<AtomicU64>>,
    /// When the request ends.
    pub deadline: Option<Instant>,
}

/// Reads what a decoder yields for the next one, within the bounds of [`Between`].
struct Guarded<'a> {
    inner: Box<dyn Read + 'a>,
    bounds: Between,
    total: u64,
}

impl Read for Guarded<'_> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if crate::ctl::cancelled() {
            return Err(io::Error::other(NetError::Cancelled));
        }
        if self.bounds.deadline.is_some_and(|d| Instant::now() >= d) {
            return Err(io::Error::other(NetError::Timeout));
        }
        let n = self.inner.read(buf)?;
        self.total = self.total.saturating_add(n as u64);
        // What does not compress is a little larger packed than it is.
        let limit = self.bounds.limit;
        let expands = |raw: &Arc<AtomicU64>| self.total > RATIO_FREE as u64 && self.total / MAX_EXPANSION > raw.load(Ordering::Relaxed).max(1);
        if self.total > limit.saturating_add(limit / 8).saturating_add(1024) as u64 || self.bounds.raw.as_ref().is_some_and(expands) {
            return Err(io::Error::other(NetError::TooLarge { limit }));
        }
        Ok(n)
    }
}

/// Wrap `raw` in decoders for the given `Content-Encoding` header value
/// (applied in reverse order of listing). Unknown encodings are an error;
/// `identity` is a no-op. `bounds` hold for what passes from one decoder to the next.
pub(crate) fn wrap_decoders<'a>(
    raw: Box<dyn Read + 'a>,
    content_encoding: &str,
    bounds: &Between,
) -> Result<Box<dyn Read + 'a>, NetError> {
    let mut reader = raw;
    let encs: Vec<String> = content_encoding
        .split(',')
        .map(|s| s.trim().to_ascii_lowercase())
        .filter(|s| !s.is_empty() && s != "identity")
        .collect();
    if encs.len() > MAX_ENCODINGS {
        return Err(NetError::Protocol(format!("{} stacked content-encodings", encs.len())));
    }
    for (i, enc) in encs.iter().rev().enumerate() {
        if i > 0 {
            reader = Box::new(Guarded { inner: reader, bounds: bounds.clone(), total: 0 });
        }
        reader = match enc.as_str() {
            "gzip" | "x-gzip" => Box::new(flate2::read::MultiGzDecoder::new(reader)),
            "br" => Box::new(brotli_decompressor::Decompressor::new(reader, 8 * 1024)),
            "deflate" => {
                // HTTP "deflate" is zlib-wrapped, but some servers send raw deflate.
                let mut br = BufReader::with_capacity(8 * 1024, reader);
                let head = br.fill_buf().map_err(map_read_error)?;
                let zlib = head.len() >= 2
                    && head[0] & 0x0f == 8
                    && (u16::from(head[0]) * 256 + u16::from(head[1])) % 31 == 0;
                if zlib {
                    Box::new(flate2::bufread::ZlibDecoder::new(br))
                } else {
                    Box::new(flate2::bufread::DeflateDecoder::new(br))
                }
            }
            other => {
                return Err(NetError::Protocol(format!(
                    "unsupported content-encoding: {other}"
                )))
            }
        };
    }
    Ok(reader)
}

/// Decode a fully buffered body (used for tests and cache-free paths).
#[cfg(test)]
pub(crate) fn decode_bytes(data: &[u8], enc: &str, limit: usize) -> Result<Vec<u8>, NetError> {
    let mut r = wrap_decoders(Box::new(io::Cursor::new(data.to_vec())), enc, &Between { limit, ..Between::default() })?;
    read_limited(&mut r, limit)
}

#[cfg(test)]
mod tests {
    use super::*;
    use flate2::write::{DeflateEncoder, GzEncoder, ZlibEncoder};
    use flate2::Compression;
    use std::io::Write;

    #[test]
    fn gzip_zlib_raw_deflate() {
        let text = b"hello hello hello hello".to_vec();
        let mut g = GzEncoder::new(Vec::new(), Compression::default());
        g.write_all(&text).unwrap();
        assert_eq!(decode_bytes(&g.finish().unwrap(), "gzip", 1000).unwrap(), text);
        let mut z = ZlibEncoder::new(Vec::new(), Compression::default());
        z.write_all(&text).unwrap();
        assert_eq!(decode_bytes(&z.finish().unwrap(), "deflate", 1000).unwrap(), text);
        let mut d = DeflateEncoder::new(Vec::new(), Compression::default());
        d.write_all(&text).unwrap();
        assert_eq!(decode_bytes(&d.finish().unwrap(), "deflate", 1000).unwrap(), text);
    }

    /// A reader that hands out `data` in pieces of at most `step` bytes.
    struct Trickle<'a>(&'a [u8], usize);

    impl Read for Trickle<'_> {
        fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
            let n = self.0.len().min(self.1).min(buf.len());
            buf[..n].copy_from_slice(&self.0[..n]);
            self.0 = &self.0[n..];
            Ok(n)
        }
    }

    fn pages_of(n: usize) -> Option<lean_mem::PageVec<u8>> {
        Some(lean_mem::PageVec::<u8>::zeroed(n))
    }

    #[test]
    fn pages_hold_the_body_whatever_the_estimate() {
        let body: Vec<u8> = (0..300_000u32).map(|i| (i % 251) as u8).collect();
        // Too small, exact, too large: the same body, cut to its length, and the sink saw the same bytes.
        for (expect, step) in [(1000, 4096), (body.len(), 70_000), (2_000_000, 100), (40_000, 1 << 20)] {
            let mut seen = Vec::new();
            let mut firsts = Vec::new();
            let mut pages = pages_of(expect);
            let n = read_pages(&mut Trickle(&body, step), usize::MAX, None, 512, &mut pages, usize::MAX, &mut |d| {
                firsts.push(d.len());
                seen.extend_from_slice(d);
                Ok(())
            })
            .unwrap();
            assert_eq!((n, &seen[..]), (body.len(), &body[..]));
            assert!(firsts[0] >= 512, "the first chunk has enough to sniff: {firsts:?}");
            assert_eq!(&pages.unwrap()[..], &body[..], "expect {expect}");
        }
    }

    #[test]
    fn pages_respect_the_limit_and_give_way_to_the_buffer() {
        let body = vec![7u8; 100_000];
        // The limit: nothing past it is handed on.
        let mut seen = 0;
        let mut pages = pages_of(10_000);
        let e = read_pages(&mut Trickle(&body, 3000), 50_000, None, 0, &mut pages, usize::MAX, &mut |d| {
            seen += d.len();
            Ok(())
        });
        assert!(matches!(e, Err(NetError::TooLarge { limit: 50_000 })));
        assert!(seen <= 50_000);
        // Exactly the limit is fine, and so is an empty body.
        let mut pages = pages_of(60_000);
        assert_eq!(read_pages(&mut Trickle(&body[..50_000], 9999), 50_000, None, 0, &mut pages, usize::MAX, &mut |_| Ok(())).unwrap(), 50_000);
        let mut pages = pages_of(60_000);
        assert_eq!(read_pages(&mut Trickle(&[], 10), 10, None, 0, &mut pages, usize::MAX, &mut |_| Ok(())).unwrap(), 0);
        assert!(pages.unwrap().is_empty());
        // Too large to keep: the sink still gets every byte, in order, and the pages are gone.
        let mut seen = Vec::new();
        let mut pages = pages_of(20_000);
        let n = read_pages(&mut Trickle(&body, 6000), usize::MAX, None, 0, &mut pages, 30_000, &mut |d| {
            seen.extend_from_slice(d);
            Ok(())
        })
        .unwrap();
        assert_eq!((n, seen.len(), pages.is_none()), (100_000, 100_000, true));
        // A sink that refuses ends the read.
        let mut pages = pages_of(20_000);
        assert!(matches!(read_pages(&mut Trickle(&body, 6000), usize::MAX, None, 0, &mut pages, usize::MAX, &mut |_| Err(NetError::Cancelled)), Err(NetError::Cancelled)));
    }

    #[test]
    fn brotli_roundtrip() {
        let text = b"brotli brotli brotli brotli brotli".to_vec();
        let mut out = Vec::new();
        {
            let mut w = brotli::CompressorWriter::new(&mut out, 4096, 5, 20);
            w.write_all(&text).unwrap();
        }
        assert_eq!(decode_bytes(&out, "br", 1000).unwrap(), text);
    }

    #[test]
    fn stacked_encodings_and_identity() {
        let mut z = ZlibEncoder::new(Vec::new(), Compression::default());
        z.write_all(b"abc").unwrap();
        let mut g = GzEncoder::new(Vec::new(), Compression::default());
        g.write_all(&z.finish().unwrap()).unwrap();
        // Applied: deflate first, then gzip -> header lists "deflate, gzip".
        assert_eq!(decode_bytes(&g.finish().unwrap(), "deflate, gzip", 100).unwrap(), b"abc");
        assert_eq!(decode_bytes(b"xyz", "identity", 100).unwrap(), b"xyz");
    }

    struct Counting(io::Cursor<Vec<u8>>, Arc<AtomicU64>);

    impl Read for Counting {
        fn read(&mut self, b: &mut [u8]) -> io::Result<usize> {
            let n = self.0.read(b)?;
            self.1.fetch_add(n as u64, Ordering::Relaxed);
            Ok(n)
        }
    }

    #[test]
    fn what_passes_between_decoders_is_bounded() {
        // About 40 MiB of empty gzip members as brotli: next to nothing, and nothing comes out.
        let member = GzEncoder::new(Vec::new(), Compression::default()).finish().unwrap();
        let chunk = member.repeat((1 << 20) / member.len());
        let mut out = Vec::new();
        {
            let mut w = brotli::CompressorWriter::new(&mut out, 4096, 5, 22);
            for _ in 0..41 {
                w.write_all(&chunk).unwrap();
            }
        }
        assert!(out.len() < 40_000, "{}", out.len());
        let read = |limit: usize, deadline: Option<Instant>| {
            let counter = Arc::new(AtomicU64::new(0));
            let raw = Counting(io::Cursor::new(out.clone()), counter.clone());
            let bounds = Between { limit, raw: Some(counter.clone()), deadline };
            let mut r = wrap_decoders(Box::new(raw), "gzip, br", &bounds).unwrap();
            read_chunks(&mut r, limit, Some(&counter), 0, &mut |_| Ok(()))
        };
        // By how much it expands, by the size limit, by the clock.
        assert_eq!(read(usize::MAX, None), Err(NetError::TooLarge { limit: usize::MAX }));
        assert_eq!(read(1000, None), Err(NetError::TooLarge { limit: 1000 }));
        assert_eq!(read(usize::MAX, Some(Instant::now())), Err(NetError::Timeout));
        // A few of them are fine.
        let mut few = member.repeat(3);
        let mut g = GzEncoder::new(Vec::new(), Compression::default());
        g.write_all(b"abc").unwrap();
        few.extend(g.finish().unwrap());
        let mut twice = GzEncoder::new(Vec::new(), Compression::default());
        twice.write_all(&few).unwrap();
        assert_eq!(decode_bytes(&twice.finish().unwrap(), "gzip, gzip", 3).unwrap(), b"abc");
    }

    #[test]
    fn expansion_bombs_are_stopped_inside_the_size_limit_and_with_bounded_memory() {
        // 200 MiB of zeros as brotli: a few hundred bytes. The size limit alone would allow it.
        let mut out = Vec::new();
        {
            let mut w = brotli::CompressorWriter::new(&mut out, 4096, 5, 22);
            let chunk = vec![0u8; 1 << 20];
            for _ in 0..200 {
                w.write_all(&chunk).unwrap();
            }
        }
        assert!(out.len() < 4_000, "{}", out.len());
        let counter = Arc::new(AtomicU64::new(0));
        let mut r = wrap_decoders(Box::new(Counting(io::Cursor::new(out), counter.clone())), "br", &Between::default()).unwrap();
        let e = read_chunks(&mut r, 1 << 30, Some(&counter), 0, &mut |_| Ok(())).unwrap_err();
        assert!(matches!(e, NetError::TooLarge { .. }), "{e:?}");
        // Without the ratio guard (no counter) the same body is read in full up to the limit.
        let mut r = wrap_decoders(Box::new(io::Cursor::new({
            let mut o = Vec::new();
            let mut w = brotli::CompressorWriter::new(&mut o, 4096, 5, 22);
            w.write_all(&vec![0u8; 20 << 20]).unwrap();
            drop(w);
            o
        })), "br", &Between::default()).unwrap();
        assert_eq!(read_limited(&mut r, 1 << 30).unwrap().len(), 20 << 20);
    }

    #[test]
    fn stacked_encodings_are_capped() {
        assert!(wrap_decoders(Box::new(io::empty()), "gzip, identity, gzip", &Between::default()).is_ok());
        assert!(matches!(wrap_decoders(Box::new(io::empty()), "gzip, br, br", &Between::default()), Err(NetError::Protocol(_))));
        let many = vec!["gzip"; 5000].join(", ");
        assert!(matches!(wrap_decoders(Box::new(io::empty()), &many, &Between::default()), Err(NetError::Protocol(_))));
    }

    #[test]
    fn bomb_is_limited_and_garbage_is_error() {
        let mut g = GzEncoder::new(Vec::new(), Compression::best());
        g.write_all(&vec![0u8; 10_000_000]).unwrap();
        let comp = g.finish().unwrap();
        assert!(comp.len() < 20_000);
        assert_eq!(
            decode_bytes(&comp, "gzip", 1000),
            Err(NetError::TooLarge { limit: 1000 })
        );
        assert!(matches!(decode_bytes(b"not gzip", "gzip", 100), Err(NetError::Protocol(_))));
        assert!(matches!(decode_bytes(b"x", "compress", 100), Err(NetError::Protocol(_))));
    }
}
