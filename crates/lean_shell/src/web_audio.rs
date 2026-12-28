//! Loudspeakers and decoders for Web Audio, and the way from a player to an `AudioContext`.
//! What is computed is in `lean_js::audio`.

use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock, PoisonError};
use std::time::{Duration, Instant};

use lean_decode::audio::Decoder;
use lean_js::{AudioClip, AudioHost, AudioOutput, AudioTap};
use lean_sys::audio::Samples;

use crate::clips;
use crate::far::speaker::Speaker;
use crate::media::SOUND;
use crate::tracks::Track;

/// So long after the last sound a page still counts as heard.
const HEARD: Duration = Duration::from_secs(10);
/// Samples of a file that is decoded at once: 12 minutes for two loudspeakers.
const MAX_SAMPLES: usize = 1 << 26;
/// Frames that are taken from a decoder at a time.
const PIECE: usize = 1 << 14;
/// Seconds that wait in a [`Tap`], and after which it goes on although nobody takes them.
const AHEAD: f64 = 0.5;
const ALONE: Duration = Duration::from_millis(300);
/// The same for a track, whose sound shall not come late.
const LIVE: f64 = 0.2;

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

type Freeze = Box<dyn Fn(Option<bool>) -> bool + Send>;

/// Of a page.
#[derive(Default)]
pub(crate) struct WebAudio {
    contexts: Mutex<Vec<Freeze>>,
    heard: Mutex<Option<Instant>>,
}

impl WebAudio {
    /// Stops all contexts while the page is frozen, or lets them go on.
    pub fn suspend(&self, on: bool) {
        lock(&self.contexts).retain(|freeze| freeze(Some(on)));
    }

    /// Whether something is to be heard.
    pub fn is_heard(&self) -> bool {
        lock(&self.heard).is_some_and(|at| at.elapsed() < HEARD)
    }
}

/// The function of a context, as a source of samples for two loudspeakers.
struct Next<'a>(&'a mut dyn FnMut(&mut [i16]) -> usize);

impl Samples for Next<'_> {
    fn channels(&self) -> u32 {
        2
    }

    fn read(&mut self, into: &mut [i16]) -> usize {
        (self.0)(into)
    }
}

struct Output {
    speaker: Speaker,
    is_on: bool,
}

impl AudioOutput for Output {
    fn fill(&mut self, next: &mut dyn FnMut(&mut [i16]) -> usize) {
        self.speaker.fill(&mut Next(next));
        if !self.is_on {
            self.is_on = self.speaker.start();
        }
    }

    fn played(&self) -> u64 {
        self.speaker.played()
    }
}

impl AudioHost for WebAudio {
    fn open(&self, rate: f64) -> Option<Box<dyn AudioOutput>> {
        if !SOUND.load(Ordering::Relaxed) {
            return None;
        }
        Some(Box::new(Output { speaker: Speaker::open(rate, 2)?, is_on: false }))
    }

    fn decode(&self, bytes: Vec<u8>) -> Option<AudioClip> {
        if clips::is_ours(&bytes) {
            let clips::Clip { rate, channels, samples } = clips::decode(&bytes, MAX_SAMPLES)?;
            return Some(AudioClip { rate, channels, samples });
        }
        let mut decoder = Decoder::open(Arc::new(bytes)).ok()?;
        let channels = decoder.channels().clamp(1, 2);
        let mut clip = AudioClip { rate: decoder.rate(), channels, samples: Vec::new() };
        let mut piece = vec![0; PIECE * channels as usize];
        loop {
            let read = decoder.read(&mut piece) * channels as usize;
            if read == 0 {
                break;
            }
            if clip.samples.len() + read > MAX_SAMPLES {
                return None;
            }
            clip.samples.extend_from_slice(piece.get(..read)?);
        }
        (!decoder.is_lost() && !clip.samples.is_empty()).then_some(clip)
    }

    fn opened(&self, freeze: Freeze) {
        let mut contexts = lock(&self.contexts);
        contexts.retain(|old| old(None));
        contexts.push(freeze);
    }

    fn heard(&self) {
        *lock(&self.heard) = Some(Instant::now());
    }
}

// ----- players -----

/// What a player gives to a context instead of a loudspeaker.
#[derive(Default)]
pub(crate) struct Tap {
    flow: Mutex<Flow>,
    track: Option<(std::sync::Weak<Track>, u64)>,
    is_over: AtomicBool,
    /// Whether script may not know what the player plays. Silent until that is known.
    opaque: OnceLock<Arc<AtomicBool>>,
    wake: OnceLock<Box<dyn Fn() + Send + Sync>>,
}

struct Flow {
    /// Frames that wait. The first is before `place`, for the curve between them.
    frames: VecDeque<[f32; 2]>,
    /// From 1 to 2.
    place: f64,
    /// Since the player has begun.
    played: u64,
    /// Of the frames, and how much faster they are played.
    rate: f64,
    speed: f64,
    volume: f32,
    /// When some were taken last, and whether nobody does it any more.
    last: Instant,
    is_alone: bool,
}

impl Default for Flow {
    fn default() -> Flow {
        Flow { frames: VecDeque::new(), place: 1.0, played: 0, rate: 48_000.0, speed: 1.0, volume: 1.0, last: Instant::now(), is_alone: false }
    }
}

impl Flow {
    /// Leaves so many frames behind.
    fn skip(&mut self, frames: f64) {
        self.place += frames;
        let gone = (self.place as usize).saturating_sub(1).min(self.frames.len());
        self.frames.drain(..gone);
        self.place -= gone as f64;
        self.played += gone as u64;
        if self.frames.is_empty() {
            self.place = 1.0;
        }
    }

    /// Goes on by the clock if the context stands still: a film would stop too.
    fn go_on(&mut self) {
        let gone = self.last.elapsed();
        if self.is_alone || gone > ALONE {
            self.is_alone = true;
            self.last = Instant::now();
            self.skip(gone.as_secs_f64() * self.rate * self.speed);
        }
    }
}

impl Drop for Tap {
    fn drop(&mut self) {
        if let Some((track, key)) = self.track.take() {
            if let Some(track) = track.upgrade() {
                track.detach(key);
            }
        }
    }
}

impl Tap {
    pub fn for_track(track: &Arc<Track>, key: u64) -> Self {
        let mut tap = Self::default();
        tap.track = Some((Arc::downgrade(track), key));
        tap
    }

    pub fn clear(&self) {
        let mut flow = lock(&self.flow);
        flow.frames.clear();
        flow.place = 1.0;
    }

    /// See [`Tap::opaque`].
    pub fn judge(&self, opaque: &Arc<AtomicBool>) {
        let _ = self.opaque.set(opaque.clone());
    }

    /// The player is gone.
    pub fn end(&self) {
        self.is_over.store(true, Ordering::Release);
        if let Some(wake) = self.wake.get() {
            wake();
        }
    }

    /// Adds samples of a track: one channel, 48000 a second.
    pub fn put(&self, samples: &[f32]) {
        self.put_at(samples, 1.0);
    }

    /// The same at a volume.
    pub fn put_at(&self, samples: &[f32], volume: f32) {
        {
            let flow = &mut *lock(&self.flow);
            (flow.rate, flow.volume) = (48_000.0, volume);
            if flow.frames.len() as f64 > LIVE * flow.rate {
                // Nobody takes them, or not all: what is new counts.
                flow.frames.clear();
                flow.place = 1.0;
            }
            if flow.frames.is_empty() {
                // A little to begin with, as pieces do not come on time.
                flow.frames.extend([[0.0; 2]; 960]);
            }
            flow.frames.extend(samples.iter().map(|s| [*s; 2]));
        }
        if let Some(wake) = self.wake.get() {
            wake();
        }
    }
}

impl AudioTap for Tap {
    fn read(&self, into: &mut [f32], rate: f64) -> usize {
        let is_secret = self.opaque.get().is_none_or(|o| o.load(Ordering::Acquire));
        let flow = &mut *lock(&self.flow);
        (flow.last, flow.is_alone) = (Instant::now(), false);
        let step = flow.rate * flow.speed / rate;
        let volume = if is_secret { 0.0 } else { flow.volume };
        let mut count = 0;
        for out in into.as_chunks_mut::<2>().0 {
            let near = [0, 1, 2, 3].map(|i| flow.frames.get(i).copied());
            let [Some(before), Some(first), Some(second), Some(after)] = near else { break };
            let t = (flow.place - 1.0) as f32;
            for (side, v) in out.iter_mut().enumerate() {
                let (p, a, b, n) = (before[side], first[side], second[side], after[side]);
                *v = volume * (a + 0.5 * t * (b - p + t * (2.0 * p - 5.0 * a + 4.0 * b - n + t * (3.0 * (a - b) + n - p))));
            }
            flow.skip(step);
            count += 1;
        }
        count
    }

    fn plays(&self) -> bool {
        lock(&self.flow).frames.len() >= 4
    }

    fn is_over(&self) -> bool {
        self.is_over.load(Ordering::Acquire)
    }

    fn wakes(&self, wake: Box<dyn Fn() + Send + Sync>) {
        let _ = self.wake.set(wake);
    }
}

/// The side of the player, used like a [`Speaker`]. The pitch follows the rate here.
pub(crate) struct TapSpeaker(Arc<Tap>, u32);

impl TapSpeaker {
    pub fn new(tap: &Arc<Tap>, rate: f64, channels: u32) -> TapSpeaker {
        let first = [[0.0; 2]].into();
        *lock(&tap.flow) = Flow { frames: first, rate, ..Flow::default() };
        TapSpeaker(tap.clone(), channels.clamp(1, 2))
    }

    pub fn set_volume(&self, volume: f64) {
        lock(&self.0.flow).volume = volume.clamp(0.0, 1.0) as f32;
    }

    pub fn set_rate(&self, rate: f64) {
        lock(&self.0.flow).speed = rate.clamp(1.0 / 32.0, 32.0);
    }

    pub fn fill(&self, source: &mut dyn Samples) {
        if source.channels() != self.1 {
            return;
        }
        let channels = self.1 as usize;
        let mut piece = vec![0; 2048 * channels];
        loop {
            {
                let flow = &mut *lock(&self.0.flow);
                flow.go_on();
                if flow.frames.len() as f64 > AHEAD * flow.rate * flow.speed.max(1.0) {
                    break;
                }
            }
            // May wait for a decoder.
            let read = source.read(&mut piece).min(2048);
            if read == 0 {
                break;
            }
            let sample = |v: i16| f32::from(v) / 32_768.0;
            let pairs = piece.chunks_exact(channels).take(read).map(|f| [sample(f[0]), sample(f[channels - 1])]);
            lock(&self.0.flow).frames.extend(pairs);
        }
        if let Some(wake) = self.0.wake.get().filter(|_| self.0.plays()) {
            wake();
        }
    }

    pub fn played(&self) -> u64 {
        let flow = &mut *lock(&self.0.flow);
        flow.go_on();
        flow.played
    }

    pub fn is_empty(&self) -> bool {
        lock(&self.0.flow).frames.len() < 4
    }
}

impl Drop for TapSpeaker {
    fn drop(&mut self) {
        lock(&self.0.flow).frames.clear();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn opening_prunes_closed_contexts_without_changing_playback() {
        let audio = WebAudio::default();
        for _ in 0..100 {
            audio.opened(Box::new(|on| {
                assert!(on.is_none());
                false
            }));
        }
        assert_eq!(lock(&audio.contexts).len(), 1);
    }

    struct Ramp(usize);

    impl Samples for Ramp {
        fn channels(&self) -> u32 {
            1
        }
        fn read(&mut self, into: &mut [i16]) -> usize {
            let count = self.0.min(into.len());
            into[..count].fill(16_384);
            self.0 -= count;
            count
        }
    }

    #[test]
    fn a_player_gives_its_sound_to_a_context() {
        let tap = Arc::<Tap>::default();
        let speaker = TapSpeaker::new(&tap, 24_000.0, 1);
        speaker.fill(&mut Ramp(1000));
        assert!(tap.plays());
        let mut into = [0.0; 200];
        // Nobody knows yet whose it is.
        assert_eq!(tap.read(&mut into, 48_000.0), 100);
        assert_eq!(into[199], 0.0);
        let opaque = Arc::<AtomicBool>::default();
        tap.judge(&opaque);
        speaker.set_volume(0.5);
        assert_eq!(tap.read(&mut into, 48_000.0), 100);
        assert!(into.iter().all(|v| (v - 0.25).abs() < 1e-3), "{into:?}");
        assert_eq!(speaker.played(), 100);
        opaque.store(true, Ordering::Release);
        tap.read(&mut into, 48_000.0);
        assert_eq!(into, [0.0; 200]);
        // Without a context that takes them, they go by the clock.
        std::thread::sleep(ALONE + Duration::from_millis(50));
        assert!(speaker.played() > 900);
        assert!(speaker.is_empty() && !tap.plays());
    }
}
