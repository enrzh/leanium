//! Flood protection for HTTP/2 connections, below the `h2` crate.
//!
//! [`Guard`] wraps the TLS stream and follows the frame headers of what the server sends (it does
//! not decode anything, 9 bytes per frame). A server that sends cheap frames that cost work, or
//! never ends a header block, gets the connection closed with an I/O error:
//!
//! * more than [`MAX_CONTROL_PER_SEC`] `SETTINGS`, `PING`, `RST_STREAM` and `PRIORITY` frames
//!   within a second (each of them makes us answer, or look something up: the "rapid reset",
//!   "ping flood" and "settings flood" families, CVE-2019-9512, -9515, -9514);
//! * more than [`MAX_LIGHT_PER_SEC`] empty `DATA` and `WINDOW_UPDATE` frames within a second
//!   (CVE-2019-9518, -9517);
//! * a header block (`HEADERS` without `END_HEADERS`, then `CONTINUATION`) of more than
//!   [`MAX_BLOCK_BYTES`] bytes or [`MAX_BLOCK_FRAMES`] frames (the "CONTINUATION flood",
//!   CVE-2024-27316; the `h2` crate also limits the decoded size, this stops it earlier and
//!   without decoding).
//!
//! Legitimate servers stay far below these numbers: a download of 1 GB/s with 64 KiB frames is
//! 16,000 `DATA` frames per second, none of them empty, and a browser-sized page has a handful
//! of `SETTINGS`.

use std::io;
use std::pin::Pin;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::task::{Context, Poll};
use std::time::{Duration, Instant};

use tokio::io::{AsyncRead, AsyncWrite, ReadBuf};

/// `SETTINGS`, `PING`, `RST_STREAM` and `PRIORITY` frames accepted per second.
pub(crate) const MAX_CONTROL_PER_SEC: u32 = 10_000;
/// Empty `DATA` and `WINDOW_UPDATE` frames accepted per second.
pub(crate) const MAX_LIGHT_PER_SEC: u32 = 50_000;
/// Bytes in one header block.
pub(crate) const MAX_BLOCK_BYTES: usize = 1 << 20;
/// Frames in one header block.
pub(crate) const MAX_BLOCK_FRAMES: u32 = 1_000;

/// Follows the frame headers in a byte stream.
pub(crate) struct FrameWatch {
    hdr: [u8; 9],
    hdr_len: usize,
    skip: usize,
    window_start: Instant,
    control: u32,
    light: u32,
    in_block: bool,
    block_bytes: usize,
    block_frames: u32,
}

impl FrameWatch {
    pub(crate) fn new() -> FrameWatch {
        FrameWatch { hdr: [0; 9], hdr_len: 0, skip: 0, window_start: Instant::now(), control: 0, light: 0, in_block: false, block_bytes: 0, block_frames: 0 }
    }

    /// Looks at bytes the server sent. `Err` means: close the connection.
    pub(crate) fn feed(&mut self, mut b: &[u8]) -> io::Result<()> {
        while !b.is_empty() {
            if self.skip > 0 {
                let n = self.skip.min(b.len());
                self.skip -= n;
                b = &b[n..];
                continue;
            }
            let n = (9 - self.hdr_len).min(b.len());
            self.hdr[self.hdr_len..self.hdr_len + n].copy_from_slice(&b[..n]);
            self.hdr_len += n;
            b = &b[n..];
            if self.hdr_len == 9 {
                self.hdr_len = 0;
                let len = (usize::from(self.hdr[0]) << 16) | (usize::from(self.hdr[1]) << 8) | usize::from(self.hdr[2]);
                self.frame(self.hdr[3], self.hdr[4], len)?;
                self.skip = len;
            }
        }
        Ok(())
    }

    fn frame(&mut self, ty: u8, flags: u8, len: usize) -> io::Result<()> {
        let now = Instant::now();
        if now.duration_since(self.window_start) >= Duration::from_secs(1) {
            self.window_start = now;
            self.control = 0;
            self.light = 0;
        }
        let flood = |what: &str| Err(io::Error::other(format!("HTTP/2 peer flooded us with {what}")));
        const END_STREAM: u8 = 1;
        const ACK: u8 = 1;
        const END_HEADERS: u8 = 4;
        match ty {
            // SETTINGS, PING: only the ones we have to answer.
            4 | 6 if flags & ACK == 0 => self.control += 1,
            // RST_STREAM, PRIORITY.
            3 | 2 => self.control += 1,
            // WINDOW_UPDATE.
            8 => self.light += 1,
            // DATA with nothing in it that does not even end the stream.
            0 if len == 0 && flags & END_STREAM == 0 => self.light += 1,
            // HEADERS, PUSH_PROMISE open a block; CONTINUATION extends it.
            1 | 5 | 9 => {
                if ty != 9 {
                    self.block_bytes = 0;
                    self.block_frames = 0;
                }
                self.block_bytes += len;
                self.block_frames += 1;
                if self.block_bytes > MAX_BLOCK_BYTES || self.block_frames > MAX_BLOCK_FRAMES {
                    return flood("header block frames");
                }
                self.in_block = flags & END_HEADERS == 0;
                if !self.in_block {
                    self.block_bytes = 0;
                    self.block_frames = 0;
                }
            }
            _ => {}
        }
        if self.control > MAX_CONTROL_PER_SEC {
            return flood("control frames");
        }
        if self.light > MAX_LIGHT_PER_SEC {
            return flood("empty frames");
        }
        Ok(())
    }
}

/// An I/O object whose input is watched by a [`FrameWatch`].
pub(crate) struct Guard<S> {
    inner: S,
    watch: FrameWatch,
    /// Counts reads that brought something.
    pub(crate) heard: Arc<AtomicU64>,
}

impl<S> Guard<S> {
    pub(crate) fn new(inner: S) -> Guard<S> {
        Guard { inner, watch: FrameWatch::new(), heard: Arc::default() }
    }
}

impl<S: AsyncRead + Unpin> AsyncRead for Guard<S> {
    fn poll_read(self: Pin<&mut Self>, cx: &mut Context<'_>, buf: &mut ReadBuf<'_>) -> Poll<io::Result<()>> {
        let this = self.get_mut();
        let before = buf.filled().len();
        match Pin::new(&mut this.inner).poll_read(cx, buf) {
            Poll::Ready(Ok(())) => {
                let new = &buf.filled()[before..];
                if !new.is_empty() {
                    this.heard.fetch_add(1, Ordering::SeqCst);
                }
                Poll::Ready(this.watch.feed(new))
            }
            other => other,
        }
    }
}

impl<S: AsyncWrite + Unpin> AsyncWrite for Guard<S> {
    fn poll_write(self: Pin<&mut Self>, cx: &mut Context<'_>, buf: &[u8]) -> Poll<io::Result<usize>> {
        Pin::new(&mut self.get_mut().inner).poll_write(cx, buf)
    }
    fn poll_flush(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.get_mut().inner).poll_flush(cx)
    }
    fn poll_shutdown(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.get_mut().inner).poll_shutdown(cx)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn frame(ty: u8, flags: u8, stream: u32, payload: &[u8]) -> Vec<u8> {
        let mut v = vec![(payload.len() >> 16) as u8, (payload.len() >> 8) as u8, payload.len() as u8, ty, flags];
        v.extend_from_slice(&stream.to_be_bytes());
        v.extend_from_slice(payload);
        v
    }

    #[test]
    fn counts_frames_across_any_chunking_and_cuts_floods() {
        let mut w = FrameWatch::new();
        let mut wire = Vec::new();
        for _ in 0..MAX_CONTROL_PER_SEC {
            wire.extend(frame(6, 0, 0, &[0; 8]));
        }
        // In pieces of 7 bytes.
        for c in wire.chunks(7) {
            w.feed(c).unwrap();
        }
        assert!(w.feed(&frame(6, 0, 0, &[0; 8])).is_err(), "one more ping in the same second");
        // Acks are free; DATA with a payload is free.
        let mut w = FrameWatch::new();
        for _ in 0..3 * MAX_CONTROL_PER_SEC {
            w.feed(&frame(4, 1, 0, &[])).unwrap();
            w.feed(&frame(0, 0, 1, b"x")).unwrap();
        }
    }

    #[test]
    fn continuation_blocks_are_bounded_and_end_with_end_headers() {
        let mut w = FrameWatch::new();
        w.feed(&frame(1, 0, 1, &[0; 100])).unwrap();
        for _ in 0..10 {
            w.feed(&frame(9, 0, 1, &[0; 100])).unwrap();
        }
        w.feed(&frame(9, 4, 1, &[0; 100])).unwrap();
        // The next block starts afresh.
        w.feed(&frame(1, 4, 3, &[0; 100])).unwrap();
        // Endless small frames.
        let mut w = FrameWatch::new();
        w.feed(&frame(1, 0, 1, &[])).unwrap();
        let mut cut = false;
        for _ in 0..2000 {
            if w.feed(&frame(9, 0, 1, &[0])).is_err() {
                cut = true;
                break;
            }
        }
        assert!(cut);
        // Few huge ones.
        let mut w = FrameWatch::new();
        w.feed(&frame(1, 0, 1, &[])).unwrap();
        let mut cut = false;
        for _ in 0..40 {
            if w.feed(&frame(9, 0, 1, &vec![0; 60_000])).is_err() {
                cut = true;
                break;
            }
        }
        assert!(cut);
    }
}
