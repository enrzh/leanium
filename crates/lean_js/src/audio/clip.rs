//! Sound files, once they are decoded.

use std::sync::atomic::AtomicUsize;
use std::sync::Arc;

use super::nodes::{Held, Pcm};
use super::MAX_SAMPLES;

/// The samples of a file, interleaved.
#[derive(Clone, Debug, Default)]
pub struct AudioClip {
    /// Frames per second.
    pub rate: f64,
    /// 1 or 2.
    pub channels: u32,
    /// All of them.
    pub samples: Vec<i16>,
}

/// The samples at another rate, with a filter of 32 points between them.
pub(crate) fn at_rate(clip: &AudioClip, rate: f64, held: &Arc<AtomicUsize>) -> Option<Pcm> {
    const POINTS: usize = 32;
    const PHASES: usize = 256;
    let count = clip.channels.clamp(1, 2) as usize;
    let frames = clip.samples.len() / count;
    let step = clip.rate / rate;
    if !(1e-3..=1e3).contains(&step) {
        return None;
    }
    let len = (frames as f64 / step).ceil() as usize;
    if len as u64 * count as u64 > MAX_SAMPLES {
        return None;
    }
    let held = Held::take(held, len * count * 4)?;
    let sample = |c: usize, i: usize| f32::from(clip.samples.get(i * count + c).copied().unwrap_or(0)) / 32_768.0;
    if (step - 1.0).abs() < 1e-9 {
        let channels = (0..count).map(|c| (0..len).map(|i| sample(c, i)).collect()).collect();
        return Some(Pcm { rate: rate as f32, channels, held });
    }
    // What the new rate has no room for goes.
    let cut = (1.0 / step).min(1.0) * 0.95;
    let half = POINTS as f64 / 2.0;
    let table: Vec<f32> = (0..=PHASES)
        .flat_map(|phase| {
            let part = phase as f64 / PHASES as f64;
            let weight = move |i: usize| {
                let x = i as f64 - (half - 1.0) - part;
                let sinc = if x.abs() < 1e-9 { cut } else { (std::f64::consts::PI * x * cut).sin() / (std::f64::consts::PI * x) };
                sinc * (0.5 + 0.5 * (std::f64::consts::PI * x / half).cos()).max(0.0)
            };
            (0..POINTS).map(move |i| weight(i) as f32)
        })
        .collect();
    let channel = |c: usize| {
        (0..len).map(|i| {
            let place = i as f64 * step;
            let at = place as usize;
            let phase = ((place - at as f64) * PHASES as f64).round() as usize * POINTS;
            let weights = &table[phase..phase + POINTS];
            weights.iter().enumerate().map(|(k, w)| (at + k + 1).checked_sub(POINTS / 2).map_or(0.0, |i| w * sample(c, i))).sum::<f32>()
        }).collect()
    };
    Some(Pcm { rate: rate as f32, channels: (0..count).map(channel).collect(), held })
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::Ordering;

    use super::*;

    #[test]
    fn a_file_gets_the_rate_of_the_context() {
        let wave = |i: usize, rate: f64| (std::f64::consts::TAU * 440.0 * i as f64 / rate).sin();
        let samples: Vec<i16> = (0..44_100).flat_map(|i| [(wave(i, 44_100.0) * 16_384.0) as i16, 0]).collect();
        let clip = AudioClip { rate: 44_100.0, channels: 2, samples };
        let held = Arc::default();
        let pcm = at_rate(&clip, 48_000.0, &held).unwrap();
        assert_eq!((pcm.channels.len(), pcm.channels[0].len()), (2, 48_000));
        for i in 100..47_000 {
            assert!((f64::from(pcm.channels[0][i]) - wave(i, 48_000.0) / 2.0).abs() < 0.01, "{i}");
        }
        assert_eq!(held.load(Ordering::Relaxed), 2 * 48_000 * 4);
        drop(pcm);
        assert_eq!(held.load(Ordering::Relaxed), 0);
        assert!(at_rate(&AudioClip { rate: f64::NAN, ..clip }, 48_000.0, &held).is_none());
    }
}
