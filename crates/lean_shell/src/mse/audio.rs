//! MPEG audio byte streams. Each complete frame is a media segment.
use super::{Config, Event, Sample, AUDIO};
use crate::ts::{adts_bounds, describe, Tones};
use lean_sys::aac;
use std::sync::Arc;

#[derive(Default)]
pub(super) struct Frames {
    mp3: bool,
    pub rest: Vec<u8>,
    skip: usize,
    config: Option<aac::Config>,
    fraction: i64,
}

impl Frames {
    pub fn new(mp3: bool) -> Self {
        Self {
            mp3,
            ..Self::default()
        }
    }

    pub fn reset(&mut self) {
        *self = Self::new(self.mp3);
    }

    pub fn push(&mut self, bytes: Vec<u8>, take: &mut dyn FnMut(Event) -> bool) -> bool {
        let data = if self.rest.is_empty() {
            bytes
        } else {
            let mut data = std::mem::take(&mut self.rest);
            if data.try_reserve(bytes.len()).is_err() {
                return false;
            }
            data.extend(bytes);
            data
        };
        let mut left = data.as_slice();
        while !left.is_empty() {
            if self.skip != 0 {
                let n = self.skip.min(left.len());
                self.skip -= n;
                left = &left[n..];
                continue;
            }
            if left.starts_with(b"ID3") {
                let Some(h) = left.first_chunk::<10>() else {
                    break;
                };
                if h[6..].iter().any(|b| *b >= 128) {
                    return false;
                }
                let footer = if h[3] == 4 && h[5] & 16 != 0 { 10 } else { 0 };
                self.skip = 10
                    + footer
                    + h[6..]
                        .iter()
                        .fold(0usize, |n, b| (n << 7) | usize::from(*b));
                continue;
            }
            if left.starts_with(b"TAG") {
                self.skip = 128;
                continue;
            }
            let (cfg, start, size) = if self.mp3 {
                if left.len() < 4 {
                    break;
                }
                let Some((cfg, size)) = aac::Config::mp3(left) else {
                    return false;
                };
                (cfg, 0, size)
            } else {
                let Some(h) = left.first_chunk::<7>() else {
                    break;
                };
                if h[0] != 255 || h[1] & 0xf6 != 0xf0 || h[6] & 3 != 0 {
                    return false;
                }
                let (start, size) = adts_bounds(h);
                let Some(cfg) = describe([h[2], h[3] & 0xc0], Tones::Unknown) else {
                    return false;
                };
                (cfg, start, size)
            };
            if size <= start {
                return false;
            }
            let Some(frame) = left.get(start..size) else {
                break;
            };
            if self.config.as_ref() != Some(&cfg) {
                self.fraction = 0;
                self.config = Some(cfg.clone());
                if !take(Event::Init(
                    f64::INFINITY,
                    [None, Some(Arc::new(Config::Audio(cfg.clone())))],
                )) {
                    return false;
                }
            }
            let rate = i64::from(cfg.rate());
            let total = self.fraction + cfg.frames(frame).unwrap_or(1024) as i64 * 1_000_000;
            self.fraction = total % rate;
            if !take(Event::Sample(Sample {
                kind: AUDIO,
                shown: 0,
                decoded: 0,
                long: total / rate,
                key: true,
                data: frame.to_vec(),
            })) {
                return false;
            }
            left = &left[size..];
        }
        self.rest = left.to_vec();
        true
    }
}

#[cfg(all(test, target_os = "macos"))]
mod tests {
    use crate::mse::Stock;
    use lean_js::{SourceAnswer, SourceOrder::*};

    #[test]
    fn adts_byte_by_byte() {
        let mut frames = super::Frames::new(false);
        let mut samples = 0;
        let mut duration = 0;
        for byte in include_bytes!("../../tests/data/piece.aac") {
            assert!(frames.push(vec![*byte], &mut |event| {
                if let super::Event::Sample(sample) = event {
                    samples += 1;
                    duration += sample.long;
                }
                true
            }));
        }
        assert_eq!((samples, duration), (48, 1_024_000));
        assert!(frames.rest.is_empty());
    }

    #[test]
    fn split_frames_seek_and_remove() {
        for (mime, mut frame, size, samples) in [
            ("audio/mpeg", vec![255, 251, 144, 0], 417, 1152),
            ("audio/aac", vec![255, 241, 80, 128, 1, 31, 252], 8, 1024),
        ] {
            frame.resize(size, 0);
            let stock = Stock::default();
            let SourceAnswer::Buffer(buffer) = stock.order(Add(mime.into())) else {
                panic!()
            };
            let mut data = b"ID3\x04\0\0\0\0\0\x01x".to_vec();
            data.extend(frame.repeat(16));
            for chunk in data.chunks(3) {
                let answer = stock.order(Append {
                    buffer,
                    bytes: chunk.to_vec(),
                    at: 0.0,
                });
                assert!(matches!(answer,SourceAnswer::Appended(a) if !a.damaged));
            }
            assert_eq!(
                stock.info().unwrap().finish,
                16 * samples * 1_000_000i64 / 44100
            );
            assert!(stock.sound_before(250_000).is_some());
            stock.order(Remove {
                buffer,
                from: 0.0,
                to: 0.2,
            });
            assert!(
                matches!(stock.order(Buffered(buffer)),SourceAnswer::Ranges(r) if r.len()==1 && r[0].0>=0.2)
            );
        }
    }
}
