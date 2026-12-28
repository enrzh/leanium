//! The media of a connection. Pictures are in `call_pictures.rs`; here is the sound: from tracks through the encoder to
//! the network, and from there through a [`Jitter`] and the fenced decoder to tracks. The process of the network packs
//! and seals; here are whole packets of Opus. One thread takes care of what comes, for all media of a connection; it
//! sleeps while nobody speaks. What is sent is made on the thread that brings it.

use std::collections::BTreeMap;
use std::sync::mpsc::{sync_channel, Receiver, RecvTimeoutError, SyncSender};
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock, PoisonError, Weak};
use std::time::{Duration, Instant};

use lean_call::words::{Codec, Frame, Order, MAX_LINES, MAX_NAME};
use lean_js::{CallLimit, CallWire, TrackEar};
use lean_sys::aac::{self, Config, OpusEncoder};

use crate::call_pictures::{desired, share, Show, Watch};
use crate::jitter::{Jitter, Next, STEP};
use crate::tracks::{number, Feed, Sink, Track, Tracks};

/// Packets that wait for the thread.
const WAITING: usize = 500;
const TICK: Duration = Duration::from_millis(20);
/// So long a decoder stays without anything to decode.
const REST: Duration = Duration::from_secs(30);
/// A new decoder at most so often, if its process is lost.
const AGAIN: Duration = Duration::from_secs(2);
/// Bits in a second that the network carries before anything is known, as in `lean_call`.
const START: u32 = 800_000;
/// Bits in a second for a voice, if the page does not want less.
const VOICE: u32 = 32_000;
/// How Opus with one channel is described (RFC 7845, 5.1).
const HEAD: &[u8] = b"OpusHead\x01\x01\0\0\x80\xbb\0\0\0\0\0";

pub(crate) fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Says something to the process of the network. `false` if it is gone.
pub(crate) type Say = Box<dyn Fn(Order) -> bool + Send + Sync>;

/// A medium, by the number that script has given it.
struct Wire {
    mid: String,
    is_sound: bool,
    receives: bool,
    feed: Arc<Feed>,
    talk: Arc<Talk>,
    /// What is sent, with the number under which `talk` or `show` listens to it.
    source: Option<(u64, Arc<Track>)>,
    show: Option<Arc<Show>>,
    watch: Option<Watch>,
    limits: Vec<CallLimit>,
}

impl Wire {
    fn leave(&mut self) {
        if let Some((key, track)) = self.source.take() {
            if let Some(show) = &self.show {
                show.leave(key);
            }
            track.detach(key);
        }
    }
}

/// The media of a connection.
#[derive(Default)]
pub(crate) struct Media {
    wires: Mutex<BTreeMap<u32, Wire>>,
    say: Arc<OnceLock<Say>>,
    voices: Mutex<Option<SyncSender<Heard>>>,
    /// Bits in a second that the network carries, as far as is known, and the share of each picture.
    carries: AtomicU32,
    share: Arc<AtomicU32>,
}

/// For the thread of the voices.
enum Heard {
    Packet(u32, Arc<Feed>, Frame),
    Stop(u32),
}

impl Media {
    /// How to speak to the network, which is there after this.
    pub fn connect(&self, say: Say) {
        let _ = self.say.set(say);
    }

    /// A track with what will come for this medium.
    pub fn receive(&self, tracks: &Tracks, line: u32, is_sound: bool, id: u32, ear: TrackEar) -> bool {
        let mut wires = lock(&self.wires);
        if wires.len() >= MAX_LINES * 2 || wires.contains_key(&line) {
            return false;
        }
        let feed = Arc::<Feed>::default();
        tracks.feed(id, is_sound, &feed, ear);
        let talk = Arc::new(Talk { say: self.say.clone(), state: Mutex::default() });
        wires.insert(line, Wire { mid: String::new(), is_sound, receives: false, feed, talk, source: None, show: None, watch: None, limits: Vec::new() });
        true
    }

    /// What script has agreed on for a medium.
    pub fn wire(&self, tracks: &Tracks, wanted: CallWire) {
        if wanted.mid.len() > MAX_NAME {
            return;
        }
        let track = tracks.get(wanted.track);
        let mut wires = lock(&self.wires);
        let Some(wire) = wires.get_mut(&wanted.line) else { return };
        let track = track.filter(|t| t.is_sound == wire.is_sound);
        let changed = wire.source.as_ref().map(|s| s.1.number) != track.as_ref().map(|t| t.number);
        if changed {
            wire.leave();
        }
        wire.mid = wanted.mid;
        if wire.receives && !wanted.receives {
            self.hand(Heard::Stop(wanted.line));
        }
        wire.receives = wanted.receives;
        if !wire.receives {
            wire.watch = None;
        }
        wire.limits.clone_from(&wanted.limits);
        if wire.is_sound {
            wire.talk.settle(&wire.mid, wanted.limits);
        } else {
            if track.is_none() {
                wire.show = None;
            } else if wire.show.is_none() {
                wire.show = Show::start(self.say.clone(), self.share.clone()).map(Arc::new);
            }
            if let Some(show) = &wire.show {
                show.settle(&wire.mid, wanted.limits);
            }
        }
        if changed {
            wire.source = track.map(|track| {
                let key = number();
                match &wire.show {
                    Some(show) => track.attach(key, show.bind(key)),
                    None if track.is_sound => track.attach(key, wire.talk.clone()),
                    None => {}
                }
                (key, track)
            });
        }
        let shown: Vec<u32> = wires.values().filter(|w| w.show.is_some()).map(|w| desired(&w.limits)).collect();
        if let Some(say) = self.say.get().filter(|_| !shown.is_empty()) {
            say(Order::Rate(shown.iter().fold(0, |a, b| a.saturating_add(*b))));
        }
        let carries = self.carries.load(Ordering::Relaxed);
        self.share.store(share(if carries == 0 { START } else { carries }, shown.len()), Ordering::Relaxed);
    }

    /// The network says what it carries.
    pub fn rate(&self, bits: u32) {
        self.carries.store(bits, Ordering::Relaxed);
        let count = lock(&self.wires).values().filter(|w| w.show.is_some()).count();
        self.share.store(share(bits, count), Ordering::Relaxed);
    }

    /// The other side needs a picture that needs no other one.
    pub fn want_key(&self, mid: &str, layer: &str) {
        let show = lock(&self.wires).values().find(|w| w.mid == mid).and_then(|w| w.show.clone());
        if let Some(show) = show {
            show.want_key(layer);
        }
    }

    /// Something has come from the other side.
    pub fn frame(&self, frame: Frame) {
        let mut wires = lock(&self.wires);
        let Some((line, wire)) = wires.iter_mut().find(|w| w.1.receives && w.1.mid == frame.mid) else { return };
        let (line, feed) = (*line, wire.feed.clone());
        match frame.codec {
            Codec::Opus if wire.is_sound => {
                drop(wires);
                self.hand(Heard::Packet(line, feed, frame));
            }
            Codec::H264 | Codec::Vp8 if !wire.is_sound => {
                if wire.watch.is_none() {
                    wire.watch = Watch::start(feed, self.say.clone());
                }
                if !wire.watch.as_mut().is_some_and(|w| w.put(frame)) {
                    wire.watch = None;
                }
            }
            _ => {}
        }
    }

    fn hand(&self, heard: Heard) {
        let mut voices = lock(&self.voices);
        if voices.is_none() {
            if matches!(heard, Heard::Stop(_)) {
                return;
            }
            let (to, from) = sync_channel(WAITING);
            let run = lean_sys::same_job(move || listen(&from));
            if std::thread::Builder::new().name("call-voices".into()).stack_size(512 << 10).spawn(run).is_ok() {
                *voices = Some(to);
            }
        }
        // What does not fit is lost, as on the way here.
        if let Some(to) = &*voices {
            let _ = to.try_send(heard);
        }
    }

    /// Nothing is sent or taken any more.
    pub fn end(&self) {
        let wires = std::mem::take(&mut *lock(&self.wires));
        for mut wire in wires.into_values() {
            wire.leave();
            wire.feed.tracks().iter().for_each(|t| t.end(false));
        }
        *lock(&self.voices) = None;
    }
}

// ----- what goes out -----

/// Makes packets of what a track carries.
struct Talk {
    say: Arc<OnceLock<Say>>,
    state: Mutex<Talking>,
}

#[derive(Default)]
struct Talking {
    mid: String,
    is_off: bool,
    bits: u32,
    encoder: Option<OpusEncoder>,
    /// The system has none.
    has_failed: bool,
    rest: Vec<f32>,
    time: u64,
    last: Option<Instant>,
}

impl Talk {
    fn settle(&self, mid: &str, limits: Vec<CallLimit>) {
        let limit = limits.into_iter().next().unwrap_or(CallLimit { active: true, ..CallLimit::default() });
        let bits = if limit.bits == 0 { VOICE } else { limit.bits.clamp(6_000, 128_000) };
        let state = &mut *lock(&self.state);
        state.mid = mid.to_owned();
        state.is_off = !limit.active;
        if std::mem::replace(&mut state.bits, bits) != bits {
            if let Some(encoder) = &mut state.encoder {
                encoder.set_rate(bits);
            }
        }
    }
}

impl Sink for Talk {
    fn sound(&self, _: u64, samples: &Arc<[f32]>) {
        let mut out = Vec::new();
        {
            let state = &mut *lock(&self.state);
            if state.is_off || state.has_failed || state.mid.is_empty() {
                return;
            }
            if state.encoder.is_none() {
                state.encoder = OpusEncoder::open();
                state.has_failed = state.encoder.is_none();
                if let Some(encoder) = &mut state.encoder {
                    encoder.set_rate(state.bits);
                }
            }
            let now = Instant::now();
            // The time goes on where there was nothing to be sent.
            let gap = state.last.replace(now).map_or(Duration::ZERO, |last| now.saturating_duration_since(last));
            if gap > Duration::from_millis(300) {
                state.rest.clear();
                state.time += gap.as_millis() as u64 * 48;
            }
            state.rest.extend_from_slice(samples);
            let mut used = 0;
            while let Some(step) = state.rest.get(used..used + OpusEncoder::FRAMES) {
                used += OpusEncoder::FRAMES;
                let packet = state.encoder.as_mut().and_then(|e| e.encode(step));
                if let Some(bytes) = packet {
                    out.push(Frame { mid: state.mid.clone(), layer: String::new(), codec: Codec::Opus, time: state.time, follows: true, bytes });
                }
                state.time += STEP;
            }
            state.rest.drain(..used);
        }
        if let Some(say) = self.say.get() {
            out.into_iter().for_each(|frame| {
                say(Order::Frame(frame));
            });
        }
    }
}

// ----- what comes in -----

/// One voice of the other side.
struct Voice {
    feed: Arc<Feed>,
    jitter: Jitter,
    decoder: Option<lean_decode::aac::Decoder>,
    tried: Option<Instant>,
    /// Decoded, and not heard yet.
    samples: Vec<i16>,
    /// The last step that was heard, which stands for one that is lost.
    last: Vec<f32>,
    is_heard: bool,
}

impl Voice {
    fn decode(&mut self, bytes: &[u8]) {
        if self.decoder.as_ref().is_none_or(|d| d.is_lost()) {
            let now = Instant::now();
            if self.tried.is_none_or(|at| now.saturating_duration_since(at) >= AGAIN) {
                self.tried = Some(now);
                self.decoder = Config::of(aac::Codec::Opus, HEAD).and_then(|c| lean_decode::aac::Decoder::open(&c));
            }
        }
        if let Some(decoder) = &mut self.decoder {
            decoder.decode(bytes, &mut self.samples);
        }
    }

    /// Gives the next step to the tracks.
    fn step(&mut self) {
        let step = STEP as usize;
        let mut is_lost = false;
        while self.samples.len() < step {
            match self.jitter.next() {
                Next::Packet(bytes, samples) => {
                    let had = self.samples.len();
                    self.decode(&bytes);
                    if self.samples.len() == had {
                        // Without a decoder there is silence of the same length.
                        self.samples.resize(had + samples as usize, 0);
                    }
                }
                Next::Lost => {
                    is_lost = true;
                    break;
                }
                Next::Nothing => break,
            }
        }
        let made: Vec<f32> = if is_lost {
            // The same once more, and more quietly each time.
            self.last.iter_mut().for_each(|s| *s *= 0.6);
            self.last.clone()
        } else if self.samples.is_empty() {
            self.last.clear();
            return;
        } else {
            let have = self.samples.len().min(step);
            let mut made: Vec<f32> = self.samples.drain(..have).map(|s| f32::from(s) / 32768.0).collect();
            made.resize(step, 0.0);
            self.last.clone_from(&made);
            made
        };
        if made.is_empty() {
            return;
        }
        let tracks = self.feed.tracks();
        if !std::mem::replace(&mut self.is_heard, true) {
            tracks.iter().for_each(|t| t.mute(false));
        }
        let made: Arc<[f32]> = made.into();
        tracks.iter().for_each(|t| t.hear(&made));
    }

    fn is_idle(&self) -> bool {
        self.jitter.is_idle() && self.samples.is_empty()
    }
}

/// The thread of the voices of a connection. It ends with it.
fn listen(from: &Receiver<Heard>) {
    let mut voices: BTreeMap<u32, Voice> = BTreeMap::new();
    let mut tick: Option<Instant> = None;
    loop {
        let now = Instant::now();
        let has_decoder = voices.values().any(|v| v.decoder.is_some());
        let got = match tick {
            Some(at) => from.recv_timeout(at.saturating_duration_since(now)),
            None if has_decoder => from.recv_timeout(REST),
            None => from.recv().map_err(|_| RecvTimeoutError::Disconnected),
        };
        match got {
            Ok(Heard::Packet(line, feed, frame)) => {
                let samples = Config::of(aac::Codec::Opus, HEAD).and_then(|c| c.frames(&frame.bytes)).unwrap_or(960) as u64;
                let voice = voices.entry(line).or_insert_with(|| Voice {
                    feed,
                    jitter: Jitter::default(),
                    decoder: None,
                    tried: None,
                    samples: Vec::new(),
                    last: Vec::new(),
                    is_heard: false,
                });
                voice.jitter.put(frame.time, frame.bytes, samples);
                tick.get_or_insert(Instant::now());
            }
            Ok(Heard::Stop(line)) => drop(voices.remove(&line)),
            Err(RecvTimeoutError::Disconnected) => return,
            // A rest, or the next step.
            Err(RecvTimeoutError::Timeout) if tick.is_none() => voices.values_mut().for_each(|v| (v.decoder, v.tried) = (None, None)),
            Err(RecvTimeoutError::Timeout) => {}
        }
        let now = Instant::now();
        while let Some(at) = tick.filter(|at| *at <= now) {
            voices.values_mut().for_each(Voice::step);
            // After a sleep of the machine it does not catch up.
            let next = at + TICK;
            tick = Some(if now.saturating_duration_since(next) > 10 * TICK { now + TICK } else { next });
            if voices.values().all(Voice::is_idle) {
                tick = None;
            }
        }
    }
}

/// How `Media` speaks on a line that may end before it.
pub(crate) fn say_to<T: Send + Sync + 'static>(line: Weak<T>, send: impl Fn(&T, Order) -> bool + Send + Sync + 'static) -> Say {
    Box::new(move |order| line.upgrade().is_some_and(|line| send(&line, order)))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::mpsc::channel;

    /// A tone goes in, and what goes to the network is packets with their times.
    #[test]
    fn a_track_becomes_packets() {
        let (tell, told) = channel();
        let tell = Mutex::new(tell);
        let (media, tracks) = (Media::default(), Tracks::default());
        media.connect(Box::new(move |order| lock(&tell).send(order).is_ok()));
        assert!(media.receive(&tracks, 1, true, 1, Box::new(|_| {})));
        assert!(!media.receive(&tracks, 1, true, 2, Box::new(|_| {})), "one for each medium");
        // What comes in of another one stands for a microphone.
        let feed = Arc::<Feed>::default();
        tracks.feed(7, true, &feed, Box::new(|_| {}));
        let wire = |track, active| CallWire { line: 1, mid: "0".into(), track, receives: false, limits: vec![CallLimit { active, bits: 24_000, ..CallLimit::default() }] };
        media.wire(&tracks, wire(7, true));
        let piece: Arc<[f32]> = (0..441).map(|n| (n as f32 / 10.0).sin() * 0.3).collect();
        let speak = || (0..60).for_each(|_| feed.tracks().iter().for_each(|t| t.hear(&piece)));
        speak();
        let frames: Vec<Frame> = told.try_iter().filter_map(|o| if let Order::Frame(f) = o { Some(f) } else { None }).collect();
        assert!((25..=27).contains(&frames.len()), "{}", frames.len());
        assert!(frames.windows(2).all(|w| w[1].time - w[0].time == STEP && w[0].mid == "0"));
        for off in [wire(7, false), wire(0, true)] {
            media.wire(&tracks, off);
            speak();
            assert_eq!(told.try_iter().count(), 0);
        }
        media.wire(&tracks, wire(7, true));
        media.end();
        speak();
        assert_eq!(told.try_iter().count(), 0);
        assert!(tracks.get(1).is_some_and(|t| t.is_over()));
    }
}
