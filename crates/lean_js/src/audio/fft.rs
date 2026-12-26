//! The Fourier transform, and what is made with it: tables of waves, and the response of a
//! room as `ConvolverNode` needs it.

use std::f32::consts::TAU;
use std::sync::{Arc, OnceLock};

use super::nodes::Held;
use super::param::{Block, BLOCK};

/// Of a length that is a power of two.
pub(crate) struct Fft {
    turns: Vec<(f32, f32)>,
    len: usize,
}

impl Fft {
    pub fn new(len: usize) -> Fft {
        let len = len.next_power_of_two().max(2);
        let turns = (0..len / 2).map(|i| (TAU * i as f32 / len as f32).sin_cos()).map(|(s, c)| (c, -s)).collect();
        Fft { turns, len }
    }

    /// In place, without a factor. Both have the length.
    pub fn run(&self, re: &mut [f32], im: &mut [f32], is_back: bool) {
        let n = self.len;
        if re.len() != n || im.len() != n {
            return;
        }
        let shift = usize::BITS - n.trailing_zeros();
        for i in 0..n {
            let j = i.reverse_bits() >> shift;
            if i < j {
                re.swap(i, j);
                im.swap(i, j);
            }
        }
        let mut half = 1;
        while half < n {
            let step = n / (2 * half);
            for start in (0..n).step_by(2 * half) {
                let (re, im) = (&mut re[start..start + 2 * half], &mut im[start..start + 2 * half]);
                let ((ra, rb), (ia, ib)) = (re.split_at_mut(half), im.split_at_mut(half));
                for i in 0..half {
                    let (c, s) = self.turns[i * step];
                    let s = if is_back { -s } else { s };
                    let (x, y) = (rb[i] * c - ib[i] * s, rb[i] * s + ib[i] * c);
                    (rb[i], ib[i]) = (ra[i] - x, ia[i] - y);
                    (ra[i], ia[i]) = (ra[i] + x, ia[i] + y);
                }
            }
            half *= 2;
        }
    }
}

// ----- waves -----

const TABLE: usize = 2048;
/// Most parts of a wave that are heard.
pub(crate) const MAX_PARTIALS: usize = TABLE / 2;

/// One turn of a wave, for each octave with only as many partials as there is room for.
#[derive(Debug)]
pub(crate) struct Wave {
    levels: Vec<Vec<f32>>,
    /// For one that script has made.
    _held: Option<Held>,
}

impl Wave {
    /// What one takes: a level for each octave.
    pub const BYTES: usize = (MAX_PARTIALS.ilog2() as usize + 1) * (TABLE + 1) * 4;

    /// Of these factors for cosines and sines, from the first partial on.
    pub fn new(cos: &[f32], sin: &[f32], normalizes: bool, held: Option<Held>) -> Wave {
        let fft = Fft::new(TABLE);
        let mut factor = None;
        let mut levels = Vec::new();
        let mut most = MAX_PARTIALS;
        while most > 0 {
            let (mut re, mut im) = (vec![0.0; TABLE], vec![0.0; TABLE]);
            for i in 0..most.min(TABLE / 2 - 1) {
                re[i + 1] = cos.get(i).copied().unwrap_or(0.0);
                im[i + 1] = -sin.get(i).copied().unwrap_or(0.0);
            }
            fft.run(&mut re, &mut im, true);
            let factor = *factor.get_or_insert_with(|| {
                let top = re.iter().fold(0.0_f32, |top, v| top.max(v.abs()));
                if normalizes && top > 0.0 { 1.0 / top } else { 1.0 }
            });
            re.iter_mut().for_each(|v| *v *= factor);
            re.push(re[0]);
            levels.push(re);
            most /= 2;
        }
        Wave { levels, _held: held }
    }

    /// 1 square, 2 sawtooth, 3 triangle.
    pub fn known(kind: u32) -> Arc<Wave> {
        static KNOWN: [OnceLock<Arc<Wave>>; 3] = [const { OnceLock::new() }; 3];
        let kind = kind.clamp(1, 3);
        let make = || {
            let part = |i: usize| {
                let n = (i + 1) as f32;
                let odd = i.is_multiple_of(2);
                match kind {
                    1 => if odd { 1.0 / n } else { 0.0 },
                    2 => if odd { 1.0 / n } else { -1.0 / n },
                    _ => if odd { (if i.is_multiple_of(4) { 1.0 } else { -1.0 }) / (n * n) } else { 0.0 },
                }
            };
            let sin: Vec<f32> = (0..MAX_PARTIALS).map(part).collect();
            Arc::new(Wave::new(&[], &sin, true, None))
        };
        KNOWN[kind as usize - 1].get_or_init(make).clone()
    }

    /// The value at a place from 0 to 1, for a frequency as a part of the sample rate.
    pub fn at(&self, place: f64, step: f64) -> f32 {
        // With so many partials all are below half the rate.
        let room = 0.5 / step.abs().max(1e-9);
        let level = (MAX_PARTIALS as f64 / room).log2().ceil().max(0.0) as usize;
        let Some(table) = self.levels.get(level) else { return 0.0 };
        let place = place * TABLE as f64;
        let i = (place as usize).min(TABLE - 1);
        table[i] + (table[i + 1] - table[i]) * (place - i as f64) as f32
    }
}

// ----- rooms -----

const SIZE: usize = 2 * BLOCK;
/// Values of a spectrum that count, as that of real samples is the same on both sides.
const BINS: usize = BLOCK + 1;

/// A spectrum.
type Bins = [(f32, f32); BINS];

/// The response of a room, cut into blocks.
pub(crate) struct Response {
    channels: Vec<Vec<Bins>>,
}

impl std::fmt::Debug for Response {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Response").field("channels", &self.channels.len()).finish_non_exhaustive()
    }
}

fn spectrum(fft: &Fft, samples: &[f32; SIZE]) -> Bins {
    let (mut re, mut im) = (*samples, [0.0; SIZE]);
    fft.run(&mut re, &mut im, false);
    std::array::from_fn(|i| (re[i], im[i]))
}

impl Response {
    /// `channels` are 1, 2 or 4 of one length.
    pub fn new(channels: &[Vec<f32>], rate: f32, normalizes: bool) -> Response {
        let frames = channels.iter().map(Vec::len).max().unwrap_or(0);
        let mut factor = 1.0;
        if normalizes {
            let sum: f64 = channels.iter().flatten().map(|v| f64::from(*v) * f64::from(*v)).sum();
            let power = (sum / (channels.len() * frames).max(1) as f64).sqrt();
            let power = if power.is_finite() { power.max(0.000_125) } else { 0.000_125 };
            factor = (0.001_25 / power) as f32 * 44_100.0 / rate;
            if channels.len() == 4 {
                factor *= 0.5;
            }
        }
        let fft = Fft::new(SIZE);
        let parts = |channel: &Vec<f32>| {
            channel.chunks(BLOCK).map(|part| {
                let mut padded = [0.0; SIZE];
                padded.iter_mut().zip(part).for_each(|(to, from)| *to = from * factor);
                spectrum(&fft, &padded)
            }).collect()
        };
        Response { channels: channels.iter().map(parts).collect() }
    }

    pub fn blocks(&self) -> usize {
        self.channels.iter().map(Vec::len).max().unwrap_or(0)
    }

    pub fn bytes(frames: usize, channels: usize) -> usize {
        (frames / BLOCK + 1).saturating_mul(size_of::<Bins>()).saturating_mul(channels)
    }
}

/// Runs samples through a room.
pub(crate) struct Room {
    pub response: Arc<Response>,
    fft: Fft,
    /// For both inputs: the block before, the spectra of earlier ones.
    last: [Block; 2],
    past: [Vec<Bins>; 2],
    at: usize,
}

impl std::fmt::Debug for Room {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Room").finish_non_exhaustive()
    }
}

impl Room {
    pub fn new(response: Arc<Response>) -> Room {
        Room { response, fft: Fft::new(SIZE), last: [[0.0; BLOCK]; 2], past: [Vec::new(), Vec::new()], at: 0 }
    }

    /// `input` is one block or two; two come out unless both have only one.
    pub fn run(&mut self, input: &[Block]) -> Vec<Block> {
        let count = self.response.blocks();
        let Some(first) = input.first().filter(|_| count > 0) else { return vec![[0.0; BLOCK]] };
        self.at = (self.at + 1) % count;
        for (i, (last, past)) in self.last.iter_mut().zip(&mut self.past).enumerate() {
            let Some(new) = input.get(i).or_else(|| (!past.is_empty()).then_some(first)) else { continue };
            past.resize(count, [(0.0, 0.0); BINS]);
            let mut samples = [0.0; SIZE];
            samples[..BLOCK].copy_from_slice(last);
            samples[BLOCK..].copy_from_slice(new);
            *last = *new;
            past[self.at] = spectrum(&self.fft, &samples);
        }
        let right = usize::from(!self.past[1].is_empty());
        // Which input goes through which channel of the response.
        let ways: &[&[(usize, usize)]] = match self.response.channels.len() {
            4 => &[&[(0, 0), (right, 2)], &[(0, 1), (right, 3)]],
            2 => &[&[(0, 0)], &[(right, 1)]],
            _ if right == 1 => &[&[(0, 0)], &[(1, 0)]],
            _ => &[&[(0, 0)]],
        };
        ways.iter().map(|ways| self.sum(ways)).collect()
    }

    fn sum(&self, ways: &[(usize, usize)]) -> Block {
        let mut all = [(0.0_f32, 0.0_f32); BINS];
        for &(input, channel) in ways {
            let (past, parts) = (&self.past[input], &self.response.channels[channel]);
            // The newest goes with the first part.
            let newest_first = past[..=self.at].iter().rev().chain(past[self.at + 1..].iter().rev());
            for (x, h) in newest_first.zip(parts) {
                for (sum, (x, h)) in all.iter_mut().zip(x.iter().zip(h)) {
                    sum.0 += x.0 * h.0 - x.1 * h.1;
                    sum.1 += x.0 * h.1 + x.1 * h.0;
                }
            }
        }
        let (mut re, mut im) = ([0.0; SIZE], [0.0; SIZE]);
        for (i, v) in all.iter().enumerate() {
            (re[i], im[i]) = *v;
            if i > 0 && i < BLOCK {
                (re[SIZE - i], im[SIZE - i]) = (v.0, -v.1);
            }
        }
        self.fft.run(&mut re, &mut im, true);
        std::array::from_fn(|i| re[BLOCK + i] / SIZE as f32)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_transform_finds_a_wave_and_comes_back() {
        let fft = Fft::new(64);
        let wave: Vec<f32> = (0..64).map(|i| (TAU * 5.0 * i as f32 / 64.0).cos()).collect();
        let (mut re, mut im) = (wave.clone(), vec![0.0; 64]);
        fft.run(&mut re, &mut im, false);
        assert!((re[5] - 32.0).abs() < 1e-3 && (re[59] - 32.0).abs() < 1e-3 && re[6].abs() < 1e-3);
        fft.run(&mut re, &mut im, true);
        assert!(re.iter().zip(&wave).all(|(a, b)| (a / 64.0 - b).abs() < 1e-4));
    }

    #[test]
    fn waves_have_their_shapes() {
        let (square, saw, triangle) = (Wave::known(1), Wave::known(2), Wave::known(3));
        assert!(square.at(0.25, 0.001) > 0.7 && square.at(0.75, 0.001) < -0.7);
        assert!((saw.at(0.25, 0.001) - 0.42).abs() < 0.05, "{}", saw.at(0.25, 0.001));
        assert!(triangle.at(0.25, 0.001) > 0.98 && triangle.at(0.5, 0.001).abs() < 0.01);
        // Nothing is left of what has no room.
        assert_eq!(square.at(0.25, 0.6), 0.0);
        assert!(square.at(0.25, 0.4) > 0.5);
    }

    #[test]
    fn a_room_delays_and_repeats() {
        let mut response = vec![0.0; 1000];
        (response[3], response[700]) = (0.5, 0.25);
        let mut room = Room::new(Arc::new(Response::new(&[response], 44_100.0, false)));
        let mut out = Vec::new();
        for block in 0..10 {
            let mut input = [0.0; BLOCK];
            if block == 1 {
                input[10] = 1.0;
            }
            out.extend_from_slice(&room.run(&[input])[0]);
        }
        for (i, v) in out.iter().enumerate() {
            let right = match i { 141 => 0.5, 838 => 0.25, _ => 0.0 };
            assert!((v - right).abs() < 1e-4, "{i} {v}");
        }
    }
}
