//! Decodes a whole sound of a container that the system does not know, WebM or
//! Ogg, for `decodeAudioData`. The packets are decoded by `lean_decode`, in a
//! fenced process.

use lean_decode::aac::Decoder;

use crate::matroska::{self, Use};
use crate::ogg;
use crate::segments::{Config, Event, Sample};

/// What is read at once.
const PIECE: usize = 256 << 10;

/// Whether a file is one for here, by its first bytes.
pub(crate) fn is_ours(bytes: &[u8]) -> bool {
    bytes.starts_with(&matroska::MARK) || bytes.starts_with(&ogg::MARK) && !crate::webm::ogg_flac(bytes)
}

pub(crate) struct Clip {
    pub rate: f64,
    /// 1 or 2.
    pub channels: u32,
    /// One channel beside the other.
    pub samples: Vec<i16>,
}

struct Work {
    decoder: Option<Decoder>,
    clip: Clip,
    /// Samples of the start that are not heard, and still to be left out.
    skip: usize,
    begun: bool,
    /// When all is over, in microseconds.
    end: i64,
    most: usize,
    /// Another sound begins, which has no place in the same clip.
    over: bool,
}

/// All that is heard of a file, if that is no more than `most` samples.
pub(crate) fn decode(bytes: &[u8], most: usize) -> Option<Clip> {
    let clip = Clip { rate: 0.0, channels: 1, samples: Vec::new() };
    let mut work = Work { decoder: None, clip, skip: 0, begun: false, end: 0, most, over: false };
    let is_ogg = bytes.starts_with(&ogg::MARK);
    if is_ogg {
        let mut parser = ogg::Parser::new();
        read(bytes, &mut work, |piece, work| parser.push(piece, &mut |event| work.take(event)))?;
    } else {
        let mut parser = matroska::Parser::new(Use::Sound);
        read(bytes, &mut work, |piece, work| parser.push(piece, &mut |event| work.take(event)))?;
        if !work.over && !parser.finish(&mut |event| work.take(event)) && !work.over {
            return None;
        }
    }
    let mut clip = work.clip;
    if is_ogg {
        // Its last page says how much of the last packet is heard.
        let frames = (work.end.max(0) as f64 * clip.rate / 1e6).round() as usize;
        clip.samples.truncate(frames.saturating_mul(clip.channels as usize));
    }
    (!clip.samples.is_empty()).then_some(clip)
}

/// `None` for damage; what came before the end of the sound is no damage.
fn read(bytes: &[u8], work: &mut Work, mut push: impl FnMut(Vec<u8>, &mut Work) -> bool) -> Option<()> {
    for piece in bytes.chunks(PIECE) {
        if !push(piece.to_vec(), work) {
            return work.over.then_some(());
        }
    }
    Some(())
}

impl Work {
    fn take(&mut self, event: Event) -> bool {
        match event {
            Event::Init(..) if self.decoder.is_some() => {
                self.over = true;
                false
            }
            Event::Init(_, [_, config]) => {
                let Some(Config::Audio(own)) = config.as_deref() else {
                    return false;
                };
                self.decoder = Decoder::open(own);
                (self.clip.rate, self.clip.channels) = (own.rate().into(), own.channels().clamp(1, 2));
                self.decoder.is_some()
            }
            Event::Sample(sample) => self.sample(&sample),
        }
    }

    fn sample(&mut self, sample: &Sample) -> bool {
        let Some(decoder) = &mut self.decoder else {
            return false;
        };
        let channels = self.clip.channels as usize;
        if !std::mem::replace(&mut self.begun, true) {
            let early = sample.shown.min(0).unsigned_abs() as f64 * self.clip.rate / 1e6;
            self.skip = (early.round() as usize).saturating_mul(channels);
        }
        self.end = self.end.max(sample.shown.saturating_add(sample.long));
        let all = &mut self.clip.samples;
        // A damaged packet is silence.
        decoder.decode(&sample.data, all);
        if self.skip > 0 {
            let gone = self.skip.min(all.len());
            all.drain(..gone);
            self.skip -= gone;
        }
        !decoder.is_lost() && all.len() <= self.most
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn nothing_comes_of_what_is_no_sound() {
        assert!(!is_ours(b"RIFF") && is_ours(b"OggS and more"));
        assert!(decode(b"OggS and more", 1000).is_none());
        assert!(decode(b"\x1a\x45\xdf\xa3 and more", 1000).is_none());
    }

    /// Needs the program `leanium-decode`: `cargo build -p lean_decode` first.
    #[cfg(target_os = "macos")]
    #[test]
    fn three_seconds_of_a_tone() {
        let mut files: Vec<(&[u8], f64)> = vec![(include_bytes!("../tests/data/tone-opus.ogg"), 48_000.0)];
        if lean_sys::aac::decodes_vorbis() {
            files.push((include_bytes!("../tests/data/tone-vorbis.ogg"), 44_100.0));
        }
        for (file, rate) in files {
            let clip = decode(file, 1 << 20).unwrap();
            assert_eq!((clip.rate, clip.channels), (rate, 2));
            let frames = clip.samples.len() as f64 / 2.0;
            assert!((frames / rate - 3.0).abs() < 0.03, "{frames}");
            assert!(clip.samples.iter().any(|s| s.unsigned_abs() > 1000));
            // There is a limit.
            assert!(decode(file, 1000).is_none());
        }
        let webm = decode(include_bytes!("../tests/data/red.webm"), 1 << 20).unwrap();
        assert!(webm.samples.len() > 40_000);
    }
}
