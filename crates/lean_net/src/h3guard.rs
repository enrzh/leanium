//! Limits on what an HTTP/3 server can make the `h3` crate hold or do, below that crate.
//!
//! `h3` 0.0.8 collects every frame that is not `DATA` until the whole declared length has arrived
//! and looks at the size of a header section only after decoding it, and reading gives the peer
//! new flow-control credit; so without this one `HEADERS` frame could grow without end. The types
//! here wrap those of `h3-quinn` and follow the frame headers (RFC 9114 section 7) on every stream
//! as the bytes pass by. A violation is reported as a failed stream, which ends the request (or,
//! on the control stream, the connection).

use std::task::{Context, Poll};
use std::time::Instant;

use bytes::Bytes;
use h3::quic::{self, ConnectionErrorIncoming, StreamErrorIncoming, StreamId, WriteBuf};

/// Longest frame other than `DATA`. The largest expansion of a compressed header section (one-byte
/// references into the static table) keeps the decoded form of this within a few MiB.
const MAX_FRAME: u64 = 64 * 1024;
/// Frames other than `DATA` per stream and second.
const MAX_CONTROL_PER_SEC: u32 = 1_000;
/// `DATA` frames of less than 16 bytes per stream and second.
const MAX_LIGHT_PER_SEC: u32 = 50_000;

enum At {
    /// The type of a unidirectional stream.
    StreamType,
    Type,
    Length(u64),
    Payload(u64),
    /// Not a stream of frames (QPACK, unknown types).
    Opaque,
}

struct Watch {
    at: At,
    /// The integer being read, and how many bytes of it are missing (`None`: not begun).
    int: u64,
    missing: Option<u8>,
    since: Instant,
    control: u32,
    light: u32,
}

impl Watch {
    fn new(uni: bool) -> Watch {
        Watch { at: if uni { At::StreamType } else { At::Type }, int: 0, missing: None, since: Instant::now(), control: 0, light: 0 }
    }

    /// The next variable-length integer (RFC 9000 section 16), once all of it is there.
    fn varint(&mut self, b: &mut &[u8]) -> Option<u64> {
        while let Some((first, rest)) = b.split_first() {
            *b = rest;
            let left = match self.missing {
                None => {
                    self.int = u64::from(first & 0x3f);
                    (1u8 << (first >> 6)) - 1
                }
                Some(n) => {
                    self.int = self.int << 8 | u64::from(*first);
                    n - 1
                }
            };
            self.missing = (left > 0).then_some(left);
            if left == 0 {
                return Some(self.int);
            }
        }
        None
    }

    fn feed(&mut self, mut b: &[u8]) -> Result<(), &'static str> {
        while !b.is_empty() {
            match self.at {
                At::Opaque => return Ok(()),
                At::StreamType => {
                    if let Some(t) = self.varint(&mut b) {
                        self.at = if t == 0 { At::Type } else { At::Opaque };
                    }
                }
                At::Type => {
                    if let Some(t) = self.varint(&mut b) {
                        self.at = At::Length(t);
                    }
                }
                At::Length(kind) => {
                    if let Some(len) = self.varint(&mut b) {
                        self.frame(kind, len)?;
                        self.at = if len == 0 { At::Type } else { At::Payload(len) };
                    }
                }
                At::Payload(left) => {
                    let n = left.min(b.len() as u64);
                    b = &b[n as usize..];
                    self.at = if n == left { At::Type } else { At::Payload(left - n) };
                }
            }
        }
        Ok(())
    }

    fn frame(&mut self, kind: u64, len: u64) -> Result<(), &'static str> {
        if self.since.elapsed().as_secs() >= 1 {
            (self.since, self.control, self.light) = (Instant::now(), 0, 0);
        }
        if kind != 0 {
            self.control += 1;
            if len > MAX_FRAME {
                return Err("oversized frame");
            }
        } else if len < 16 {
            self.light += 1;
        }
        if self.control > MAX_CONTROL_PER_SEC || self.light > MAX_LIGHT_PER_SEC {
            return Err("frame flood");
        }
        Ok(())
    }
}

type Data = Poll<Result<Option<Bytes>, StreamErrorIncoming>>;

/// Looks at what a stream delivered.
fn watched(w: &mut Watch, r: Data) -> Data {
    if let Poll::Ready(Ok(Some(b))) = &r {
        if let Err(e) = w.feed(b) {
            return Poll::Ready(Err(StreamErrorIncoming::Unknown(e.into())));
        }
    }
    r
}

pub(crate) struct Conn(pub h3_quinn::Connection);

#[derive(Clone)]
pub(crate) struct Open(h3_quinn::OpenStreams);

pub(crate) struct Recv {
    inner: h3_quinn::RecvStream,
    watch: Watch,
    /// A read is under way, which has taken the stream out of `inner` (it panics if asked to stop
    /// it then). Dropping the read stops the stream.
    reading: bool,
}

pub(crate) struct Bidi {
    inner: h3_quinn::BidiStream<Bytes>,
    watch: Watch,
    reading: bool,
}

impl Bidi {
    fn new(inner: h3_quinn::BidiStream<Bytes>) -> Bidi {
        Bidi { inner, watch: Watch::new(false), reading: false }
    }
}

type Send = h3_quinn::SendStream<Bytes>;

impl quic::Connection<Bytes> for Conn {
    type RecvStream = Recv;
    type OpenStreams = Open;

    fn poll_accept_recv(&mut self, cx: &mut Context<'_>) -> Poll<Result<Recv, ConnectionErrorIncoming>> {
        let r = quic::Connection::<Bytes>::poll_accept_recv(&mut self.0, cx);
        r.map_ok(|inner| Recv { inner, watch: Watch::new(true), reading: false })
    }

    fn poll_accept_bidi(&mut self, cx: &mut Context<'_>) -> Poll<Result<Bidi, ConnectionErrorIncoming>> {
        quic::Connection::<Bytes>::poll_accept_bidi(&mut self.0, cx).map_ok(Bidi::new)
    }

    fn opener(&self) -> Open {
        Open(quic::Connection::<Bytes>::opener(&self.0))
    }
}

macro_rules! opens_streams {
    ($t:ty) => {
        impl quic::OpenStreams<Bytes> for $t {
            type BidiStream = Bidi;
            type SendStream = Send;

            fn poll_open_bidi(&mut self, cx: &mut Context<'_>) -> Poll<Result<Bidi, StreamErrorIncoming>> {
                quic::OpenStreams::<Bytes>::poll_open_bidi(&mut self.0, cx).map_ok(Bidi::new)
            }

            fn poll_open_send(&mut self, cx: &mut Context<'_>) -> Poll<Result<Send, StreamErrorIncoming>> {
                quic::OpenStreams::<Bytes>::poll_open_send(&mut self.0, cx)
            }

            fn close(&mut self, code: h3::error::Code, reason: &[u8]) {
                quic::OpenStreams::<Bytes>::close(&mut self.0, code, reason);
            }
        }
    };
}
opens_streams!(Conn);
opens_streams!(Open);

macro_rules! receives {
    ($t:ty) => {
        impl quic::RecvStream for $t {
            type Buf = Bytes;

            fn poll_data(&mut self, cx: &mut Context<'_>) -> Data {
                let r = self.inner.poll_data(cx);
                self.reading = r.is_pending();
                watched(&mut self.watch, r)
            }

            fn stop_sending(&mut self, error_code: u64) {
                if !self.reading {
                    self.inner.stop_sending(error_code);
                }
            }

            fn recv_id(&self) -> StreamId {
                self.inner.recv_id()
            }
        }
    };
}
receives!(Recv);
receives!(Bidi);

impl quic::SendStream<Bytes> for Bidi {
    fn poll_ready(&mut self, cx: &mut Context<'_>) -> Poll<Result<(), StreamErrorIncoming>> {
        self.inner.poll_ready(cx)
    }

    fn send_data<T: Into<WriteBuf<Bytes>>>(&mut self, data: T) -> Result<(), StreamErrorIncoming> {
        self.inner.send_data(data)
    }

    fn poll_finish(&mut self, cx: &mut Context<'_>) -> Poll<Result<(), StreamErrorIncoming>> {
        self.inner.poll_finish(cx)
    }

    fn reset(&mut self, reset_code: u64) {
        self.inner.reset(reset_code);
    }

    fn send_id(&self) -> StreamId {
        self.inner.send_id()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn frame(kind: u8, len: u32, payload: usize) -> Vec<u8> {
        let mut v = vec![kind];
        v.extend((len | 0x8000_0000).to_be_bytes());
        v.resize(v.len() + payload, 0);
        v
    }

    #[test]
    fn ordinary_streams_pass_in_any_chopping() {
        let mut all = frame(1, 300, 300);
        all.extend(frame(0, 100_000, 100_000));
        all.extend([0x21, 0x00]); // empty reserved frame
        all.extend(frame(1, 20, 20));
        for step in [1, 2, 3, 7, 1000, all.len()] {
            let mut w = Watch::new(false);
            for c in all.chunks(step) {
                w.feed(c).unwrap();
            }
            assert!(matches!(w.at, At::Type), "step {step}");
        }
        // A QPACK stream is not frames; the control stream is.
        let mut w = Watch::new(true);
        w.feed(&[2, 0xff, 0xff, 0xff]).unwrap();
        assert!(matches!(w.at, At::Opaque));
        assert!(Watch::new(true).feed(&[&[0u8][..], &frame(4, 1 << 20, 0)].concat()).is_err());
    }

    #[test]
    fn oversized_and_floods_are_refused() {
        assert!(Watch::new(false).feed(&frame(1, 65_537, 0)).is_err(), "before any of it is there");
        assert!(Watch::new(false).feed(&[1, 0xff, 255, 255, 255, 255, 255, 255, 255]).is_err());
        let mut w = Watch::new(false);
        assert!((0..2000).any(|_| w.feed(&[0x21, 0]).is_err()));
        let mut w = Watch::new(false);
        assert!((0..60_000).any(|_| w.feed(&[0, 1, 9]).is_err()));
    }
}
