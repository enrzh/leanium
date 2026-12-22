//! Content-Encoding decoding and size-limited body reading.

use std::io::{self, BufRead, BufReader, Read};

use crate::NetError;

/// Decoded output below this is never judged by its expansion ratio.
const RATIO_FREE: usize = 16 * 1024 * 1024;
/// Decoded bytes per encoded byte above which a large body is a decompression bomb. gzip cannot
/// exceed about 1030:1, so a real gzip body never trips this; brotli can reach millions to one on
/// zeros, which is what this is for.
const MAX_EXPANSION: u64 = 1000;
/// `Content-Encoding` lists longer than this are refused (each layer is a decoder with buffers).
const MAX_ENCODINGS: usize = 4;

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
    let mut buf = [0u8; 16 * 1024];
    let (mut total, mut held) = (0usize, 0usize);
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

/// Wrap `raw` in decoders for the given `Content-Encoding` header value
/// (applied in reverse order of listing). Unknown encodings are an error;
/// `identity` is a no-op.
pub(crate) fn wrap_decoders<'a>(
    raw: Box<dyn Read + 'a>,
    content_encoding: &str,
) -> Result<Box<dyn Read + 'a>, NetError> {
    let mut reader = raw;
    let encs: Vec<String> = content_encoding
        .split(',')
        .map(|s| s.trim().to_ascii_lowercase())
        .filter(|s| !s.is_empty())
        .collect();
    if encs.len() > MAX_ENCODINGS {
        return Err(NetError::Protocol(format!("{} stacked content-encodings", encs.len())));
    }
    for enc in encs.iter().rev() {
        reader = match enc.as_str() {
            "identity" => reader,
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
    let mut r = wrap_decoders(Box::new(io::Cursor::new(data.to_vec())), enc)?;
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

    #[test]
    fn expansion_bombs_are_stopped_inside_the_size_limit_and_with_bounded_memory() {
        use std::sync::atomic::{AtomicU64, Ordering};
        use std::sync::Arc;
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
        struct Counting(io::Cursor<Vec<u8>>, Arc<AtomicU64>);
        impl Read for Counting {
            fn read(&mut self, b: &mut [u8]) -> io::Result<usize> {
                let n = self.0.read(b)?;
                self.1.fetch_add(n as u64, Ordering::Relaxed);
                Ok(n)
            }
        }
        let counter = Arc::new(AtomicU64::new(0));
        let mut r = wrap_decoders(Box::new(Counting(io::Cursor::new(out), counter.clone())), "br").unwrap();
        let e = read_chunks(&mut r, 1 << 30, Some(&counter), 0, &mut |_| Ok(())).unwrap_err();
        assert!(matches!(e, NetError::TooLarge { .. }), "{e:?}");
        // Without the ratio guard (no counter) the same body is read in full up to the limit.
        let mut r = wrap_decoders(Box::new(io::Cursor::new({
            let mut o = Vec::new();
            let mut w = brotli::CompressorWriter::new(&mut o, 4096, 5, 22);
            w.write_all(&vec![0u8; 20 << 20]).unwrap();
            drop(w);
            o
        })), "br").unwrap();
        assert_eq!(read_limited(&mut r, 1 << 30).unwrap().len(), 20 << 20);
    }

    #[test]
    fn stacked_encodings_are_capped() {
        assert!(wrap_decoders(Box::new(io::empty()), "gzip, gzip, gzip, gzip").is_ok());
        let many = vec!["gzip"; 5000].join(", ");
        assert!(matches!(wrap_decoders(Box::new(io::empty()), &many), Err(NetError::Protocol(_))));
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
