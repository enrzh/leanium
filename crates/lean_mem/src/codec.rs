use miniz_oxide::deflate::core::{
    compress as deflate, create_comp_flags_from_zip_params, CompressorOxide, TDEFLFlush,
    TDEFLStatus,
};
use miniz_oxide::inflate::core::{
    decompress as inflate, inflate_flags::TINFL_FLAG_USING_NON_WRAPPING_OUTPUT_BUF,
    DecompressorOxide,
};
use miniz_oxide::inflate::TINFLStatus;

use crate::MemError;

/// How a block is compressed.
///
/// Measured with `examples/codecs.rs` in 64 KB chunks on an Apple M6:
///
/// | | ratio on text | compress | decompress |
/// |---|---|---|---|
/// | `Fast` (LZ4) | 1.8 to 2.4 | 600 to 1000 MB/s | 3.5 to 5.5 GB/s |
/// | `Dense` (DEFLATE, level 3) | 2.8 to 3.9 | 150 to 210 MB/s | 550 to 700 MB/s |
///
/// zstd level 3 written in C reaches the ratio of `Dense` three times as fast
/// in both directions. It is not used because it needs a C toolchain and would
/// put C code on the snapshot path. The pure-Rust zstd encoder compresses worse
/// than `Dense` and is not clearly faster in either direction.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[repr(u8)]
pub enum Codec {
    /// Not compressed.
    Stored = 0,
    /// LZ4: for data that may be read again while its tab is in use.
    Fast = 1,
    /// DEFLATE: for data at rest, such as frozen tabs and parsed sources.
    Dense = 2,
}

impl Codec {
    pub(crate) fn from_u8(v: u8) -> Option<Codec> {
        [Codec::Stored, Codec::Fast, Codec::Dense]
            .into_iter()
            .find(|&c| c as u8 == v)
    }
}

/// `miniz_oxide` levels above this cost 2 to 4 times the time for 6% in size.
const DENSE_LEVEL: i32 = 3;

/// Compresses blocks. Keep one for a series of blocks: `Dense` needs about
/// 300 KB of working memory, allocated on first use.
#[derive(Default)]
pub struct Compressor {
    dense: Option<Box<CompressorOxide>>,
}

impl Compressor {
    /// A compressor without working memory yet.
    pub fn new() -> Self {
        Self::default()
    }

    /// Replaces `out` with the compressed form of `data` and returns the codec
    /// it is in. That is [`Codec::Stored`] if compression would not save at
    /// least 1/16; the output is never larger than the input.
    pub fn compress(&mut self, codec: Codec, data: &[u8], out: &mut Vec<u8>) -> Codec {
        out.clear();
        let limit = data.len() - data.len() / 16;
        let written = match codec {
            Codec::Stored => None,
            Codec::Fast => {
                out.resize(lz4_flex::block::get_maximum_output_size(data.len()), 0);
                lz4_flex::block::compress_into(data, out).ok()
            }
            Codec::Dense => {
                out.resize(limit, 0);
                self.deflate(data, out)
            }
        };
        match written {
            Some(n) if n < limit => {
                out.truncate(n);
                codec
            }
            _ => {
                out.clear();
                out.extend_from_slice(data);
                Codec::Stored
            }
        }
    }

    /// Compresses into memory of the caller's, for large blocks that should
    /// not pass through the heap. Returns the length, or `None` if the result
    /// does not fit `out`, whose contents are then unspecified.
    pub fn compress_into(&mut self, codec: Codec, data: &[u8], out: &mut [u8]) -> Option<usize> {
        match codec {
            Codec::Stored => {
                out.get_mut(..data.len())?.copy_from_slice(data);
                Some(data.len())
            }
            Codec::Fast => lz4_flex::block::compress_into(data, out).ok(),
            Codec::Dense => self.deflate(data, out),
        }
    }

    /// `None` if the result does not fit `out`.
    fn deflate(&mut self, data: &[u8], out: &mut [u8]) -> Option<usize> {
        let state = match &mut self.dense {
            Some(state) => {
                state.reset();
                state
            }
            None => {
                let flags = create_comp_flags_from_zip_params(DENSE_LEVEL, 0, 0);
                self.dense.insert(Box::new(CompressorOxide::new(flags)))
            }
        };
        let (status, _, written) = deflate(state, data, out, TDEFLFlush::Finish);
        (status == TDEFLStatus::Done).then_some(written)
    }
}

/// Decompresses `data` into `out`, which must have exactly the original length.
///
/// Damage is not always noticed: the block formats have no checksum. The
/// snapshot container adds one.
pub fn decompress(codec: Codec, data: &[u8], out: &mut [u8]) -> Result<(), MemError> {
    let written = match codec {
        Codec::Stored => {
            if data.len() != out.len() {
                return Err(MemError::Corrupt("stored block has the wrong length"));
            }
            out.copy_from_slice(data);
            out.len()
        }
        Codec::Fast => lz4_flex::block::decompress_into(data, out)
            .map_err(|_| MemError::Corrupt("bad LZ4 block"))?,
        Codec::Dense => {
            let mut state = Box::new(DecompressorOxide::new());
            let flags = TINFL_FLAG_USING_NON_WRAPPING_OUTPUT_BUF;
            let (status, _, written) = inflate(&mut state, data, out, 0, flags);
            if status != TINFLStatus::Done {
                return Err(MemError::Corrupt("bad DEFLATE block"));
            }
            written
        }
    };
    if written == out.len() {
        Ok(())
    } else {
        Err(MemError::Corrupt("block is shorter than expected"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn compresses_into_given_memory() {
        let data = "some words again and again ".repeat(4000).into_bytes();
        let mut c = Compressor::new();
        for codec in [Codec::Stored, Codec::Fast, Codec::Dense] {
            let mut out = vec![0; data.len() + data.len() / 8];
            let n = c.compress_into(codec, &data, &mut out).unwrap();
            let mut back = vec![0; data.len()];
            decompress(codec, &out[..n], &mut back).unwrap();
            assert!(back == data, "{codec:?}");
            assert_eq!(c.compress_into(codec, &data, &mut out[..50]), None);
        }
    }

    #[test]
    fn round_trips() {
        let mut c = Compressor::new();
        let text = b"<div class=\"card\">hello</div>".repeat(500);
        let mut seed = 1u32;
        let noise: Vec<u8> = (0..5000)
            .map(|_| {
                seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                (seed >> 24) as u8
            })
            .collect();
        let mut packed = Vec::new();
        for codec in [Codec::Stored, Codec::Fast, Codec::Dense] {
            for data in [&b""[..], b"a", &text, &noise, &text[..100]] {
                let used = c.compress(codec, data, &mut packed);
                assert!(packed.len() <= data.len());
                let mut out = vec![0; data.len()];
                decompress(used, &packed, &mut out).unwrap();
                assert_eq!(out, data);
            }
            let used = c.compress(codec, &text, &mut packed);
            assert_eq!(used, codec);
            assert_eq!(c.compress(codec, &noise, &mut packed), Codec::Stored);
        }
    }

    #[test]
    fn damaged_blocks_do_not_panic() {
        let mut c = Compressor::new();
        let text = b"some text, some more text, and more of it. ".repeat(20);
        for codec in [Codec::Fast, Codec::Dense] {
            let mut packed = Vec::new();
            assert_eq!(c.compress(codec, &text, &mut packed), codec);
            let mut out = vec![0; text.len()];
            for cut in 0..packed.len() {
                assert!(decompress(codec, &packed[..cut], &mut out).is_err());
            }
            for i in 0..packed.len() * 8 {
                let mut bad = packed.clone();
                bad[i / 8] ^= 1 << (i % 8);
                let _ = decompress(codec, &bad, &mut out);
            }
            for wrong in [0, 1, text.len() - 1, text.len() + 1] {
                assert!(decompress(codec, &packed, &mut vec![0; wrong]).is_err());
            }
        }
    }
}
