//! Pictures of a connection, both ways. What a track shows is made as large as the network can carry, once
//! for each quality that is wanted, and goes out in H.264 of the system (`lean_sys::encode`). What comes, in H.264 or VP8,
//! goes through the fenced decoder to tracks. Each medium has a thread for each way that is in use. A thread
//! that does not keep up leaves pictures out; whatever is missing is mended by a picture that needs no other one, which
//! is asked for.

use std::sync::atomic::{AtomicU32, AtomicU64, Ordering};
use std::sync::mpsc::{sync_channel, Receiver, RecvTimeoutError, SyncSender, TrySendError};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

use lean_call::words::{Codec, Frame, Order, MAX_LAYERS};
use lean_decode::video::Decoder;
use lean_js::CallLimit;
use lean_sys::capture::Picture;
use lean_sys::encode::{Coded, Encoder};
use lean_sys::video::Coding;

use crate::call_media::{lock, Say};
use crate::tracks::{shrunk, Feed, Sink};
use crate::ts;

/// Pictures that wait for the encoder: the next one, and words between.
const GOING: usize = 4;
/// Pictures that wait for the decoder.
const COMING: usize = 60;
/// Without a new picture the last one is sent again, sharper: a screen often stands still.
const STILL: Duration = Duration::from_secs(1);
/// Another one that needs no other is asked for, and made, at most so often.
const ASK: Duration = Duration::from_millis(500);
const MAKE: Duration = Duration::from_millis(300);
/// So long the size stays after it has changed, before it grows again.
const CALM: Duration = Duration::from_secs(5);
/// What a voice beside it needs.
const VOICE: u32 = 40_000;

/// Bits in a second for a picture of so many pixels: what is enough for it, and the least it is made with.
fn needs(pixels: u32) -> (u32, u32) {
    match pixels {
        0..=40_000 => (150_000, 30_000),
        40_001..=100_000 => (300_000, 80_000),
        100_001..=250_000 => (600_000, 150_000),
        250_001..=500_000 => (1_000_000, 300_000),
        500_001..=1_000_000 => (1_800_000, 600_000),
        _ => (3_000_000, 1_200_000),
    }
}

/// A side that the encoder takes.
fn side(length: f64) -> u32 {
    (length.max(32.0).min(4096.0) as u32) & !1
}

/// The size of a picture that is made smaller by `scale`, and by half as often as the bits need it.
fn sized(from: (u32, u32), scale: f64, bits: u32) -> (u32, u32) {
    let mut scale = scale.max(1.0);
    loop {
        let size = (side(f64::from(from.0) / scale), side(f64::from(from.1) / scale));
        if needs(size.0 * size.1).1 <= bits || size.0.min(size.1) <= 120 {
            return size;
        }
        scale *= 1.5;
    }
}

/// Bits for each quality, the smallest picture first: `None` for those that there is no room for.
fn shared(sizes: &[(u32, u32)], limits: &[CallLimit], all: u32) -> Vec<Option<u32>> {
    let mut order: Vec<usize> = (0..sizes.len()).filter(|i| limits.get(*i).is_some_and(|l| l.active)).collect();
    order.sort_by_key(|i| sizes[*i].0 * sizes[*i].1);
    let (mut out, mut left) = (vec![None; sizes.len()], all);
    for (n, i) in order.into_iter().enumerate() {
        let (enough, least) = needs(sizes[i].0 * sizes[i].1);
        let most = if limits[i].bits == 0 { enough } else { limits[i].bits };
        // The first one is sent in any case, as small as it takes.
        if n == 0 || left >= least {
            let bits = most.min(left).max(30_000);
            out[i] = Some(bits);
            left = left.saturating_sub(bits);
        }
    }
    out
}

// ----- what goes out -----

enum Go {
    Picture(u64, Arc<Picture>),
    /// The other side needs one that needs no other, of this quality or of all.
    Key(String),
    /// Something else is agreed on.
    Settled,
}

/// A track shows what this sends.
pub(crate) struct Show(SyncSender<Go>, Arc<Agreed>, Arc<AtomicU64>);

/// A distinct key even if a track is removed and later attached again.
struct Source(Arc<Show>, u64);

/// The name of the medium and its qualities, until the thread has them.
type Agreed = Mutex<Option<(String, Vec<CallLimit>)>>;

impl Sink for Source {
    fn picture(&self, _: u64, picture: &Arc<Picture>) {
        let show = &self.0;
        if show.2.load(Ordering::Acquire) == self.1 {
            let _ = show.0.try_send(Go::Picture(self.1, picture.clone()));
        }
    }

    fn over(&self, _: u64) {
        self.0.leave(self.1);
    }
}

impl Show {
    pub fn bind(self: &Arc<Self>, key: u64) -> Arc<dyn Sink> {
        self.2.store(key, Ordering::Release);
        Arc::new(Source(self.clone(), key))
    }

    pub fn leave(&self, key: u64) {
        if self.2.compare_exchange(key, 0, Ordering::AcqRel, Ordering::Acquire).is_ok() {
            // A full queue already guarantees the worker will check the key.
            let _ = self.0.try_send(Go::Settled);
        }
    }

    /// `rate` is what the network carries, in bits in a second for each of the pictures.
    pub fn start(say: Arc<OnceLock<Say>>, rate: Arc<AtomicU32>) -> Option<Show> {
        let (to, from) = sync_channel(GOING);
        let agreed = Arc::<Agreed>::default();
        let its = agreed.clone();
        let source = Arc::<AtomicU64>::default();
        let active = source.clone();
        let run = lean_sys::same_job(move || send(&from, &its, &say, &rate, &active));
        std::thread::Builder::new().name("call-show".into()).stack_size(512 << 10).spawn(run).ok()?;
        Some(Show(to, agreed, source))
    }

    pub fn settle(&self, mid: &str, limits: Vec<CallLimit>) {
        *lock(&self.1) = Some((mid.to_owned(), limits));
        // If there is no room it looks there soon in any case.
        let _ = self.0.try_send(Go::Settled);
    }

    pub fn want_key(&self, layer: &str) {
        let _ = self.0.try_send(Go::Key(layer.to_owned()));
    }
}

/// One quality.
#[derive(Default)]
struct Layer {
    limit: CallLimit,
    encoder: Option<Encoder>,
    size: (u32, u32),
    bits: u32,
    wants_key: bool,
    made_key: Option<Instant>,
    last: Option<Instant>,
}

struct Sending<'a> {
    say: &'a Arc<OnceLock<Say>>,
    mid: String,
    layers: Vec<Layer>,
    began: Instant,
    time: u64,
    /// When something has become smaller.
    shrunk: Option<Instant>,
}

impl Sending<'_> {
    fn settle(&mut self, mid: String, limits: Vec<CallLimit>) {
        let is_same = self.mid == mid && self.layers.iter().map(|l| &l.limit.name).eq(limits.iter().take(MAX_LAYERS).map(|l| &l.name));
        self.mid = mid;
        if !is_same {
            self.layers = limits.iter().take(MAX_LAYERS).map(|_| Layer::default()).collect();
        }
        for (layer, limit) in self.layers.iter_mut().zip(limits) {
            layer.limit = limit;
            // Whoever comes anew sees something at once.
            layer.wants_key = true;
        }
    }

    fn show(&mut self, picture: &Picture, rate: u32, now: Instant, source: &Arc<AtomicU64>, key: u64) {
        // The clock of pictures, which never stands still.
        self.time = (now.saturating_duration_since(self.began).as_micros() as u64 * 9 / 100).max(self.time + 1);
        let full = (picture.width, picture.height);
        let limits: Vec<CallLimit> = self.layers.iter().map(|l| l.limit.clone()).collect();
        let is_alone = limits.len() == 1;
        let wished: Vec<(u32, u32)> = limits.iter().map(|l| sized(full, l.scale, u32::MAX)).collect();
        let shares = shared(&wished, &limits, rate);
        for ((layer, share), whole) in self.layers.iter_mut().zip(shares).zip(wished) {
            let Some(bits) = share else {
                // Its next one has to be whole.
                (layer.encoder, layer.wants_key) = (None, true);
                continue;
            };
            let pause = if layer.limit.rate > 0.0 { Duration::from_secs_f64((0.8 / layer.limit.rate).min(10.0)) } else { Duration::ZERO };
            if layer.last.is_some_and(|last| now.saturating_duration_since(last) < pause) {
                continue;
            }
            // Several qualities are smaller by themselves.
            let mut size = if is_alone { sized(full, layer.limit.scale, bits) } else { whole };
            let area = |s: (u32, u32)| s.0 * s.1;
            let has_shape = area(layer.size) > 0 && (f64::from(full.0) / f64::from(full.1) - f64::from(layer.size.0) / f64::from(layer.size.1)).abs() < 0.05;
            if layer.encoder.is_some() && size != layer.size && has_shape && area(size) > area(layer.size) && area(layer.size) < area(whole) {
                // It grows later, and only if there is a little more than it needs.
                let is_calm = self.shrunk.is_none_or(|at| now.saturating_duration_since(at) >= CALM);
                if !is_calm || needs(area(size)).1 / 4 * 5 > bits {
                    size = layer.size;
                }
            }
            if layer.encoder.is_none() || size != layer.size {
                if layer.encoder.is_some() {
                    self.shrunk = Some(now);
                }
                layer.encoder = None;
                let (say, mid, name) = (self.say.clone(), self.mid.clone(), layer.limit.name.clone());
                let active = source.clone();
                let out = move |coded: Coded| {
                    if active.load(Ordering::Acquire) == key && coded.bytes.len() <= lean_ipc::call::MAX_BYTES {
                        let frame = Frame { mid: mid.clone(), layer: name.clone(), codec: Codec::H264, time: coded.time, follows: true, bytes: coded.bytes };
                        say.get().map(|say| say(Order::Frame(frame)));
                    }
                };
                layer.encoder = Encoder::open(size.0, size.1, bits, Box::new(out));
                (layer.size, layer.bits, layer.wants_key) = (size, bits, true);
            }
            let Some(encoder) = &mut layer.encoder else { continue };
            if layer.bits.abs_diff(bits) > layer.bits / 10 {
                encoder.set_rate(bits);
                layer.bits = bits;
            }
            let is_key = layer.wants_key && layer.made_key.is_none_or(|at| now.saturating_duration_since(at) >= MAKE);
            let small = shrunk(picture, size);
            if encoder.encode(small.as_ref().map_or(&picture.pixels, |s| &s.pixels), self.time, is_key) {
                layer.last = Some(now);
                if is_key {
                    (layer.wants_key, layer.made_key) = (false, Some(now));
                }
            }
        }
    }
}

fn send(from: &Receiver<Go>, agreed: &Agreed, say: &Arc<OnceLock<Say>>, rate: &AtomicU32, source: &Arc<AtomicU64>) {
    let mut sending = Sending { say, mid: String::new(), layers: Vec::new(), began: Instant::now(), time: 0, shrunk: None };
    let mut key = 0;
    let mut last: Option<Arc<Picture>> = None;
    loop {
        // Nothing to be shown yet: it sleeps.
        let got = if last.is_some() { from.recv_timeout(STILL) } else { from.recv().map_err(|_| RecvTimeoutError::Disconnected) };
        if let Some((mid, limits)) = lock(agreed).take() {
            sending.settle(mid, limits);
        }
        let active = source.load(Ordering::Acquire);
        if key != active {
            key = active;
            last = None;
            for layer in &mut sending.layers {
                layer.encoder = None;
                layer.last = None;
                layer.made_key = None;
            }
        }
        let is_due = match got {
            Ok(Go::Picture(id, _)) if id != key => continue,
            Ok(Go::Picture(_, picture)) => {
                last = Some(picture);
                true
            }
            Ok(Go::Settled) => false,
            Ok(Go::Key(name)) => {
                sending.layers.iter_mut().filter(|l| name.is_empty() || l.limit.name == name).for_each(|l| l.wants_key = true);
                // At once, if nothing else moves.
                sending.layers.iter().filter_map(|l| l.last).max().is_none_or(|at| at.elapsed() > 2 * ASK / 5)
            }
            Err(RecvTimeoutError::Timeout) => true,
            Err(RecvTimeoutError::Disconnected) => return,
        };
        if let Some(picture) = last.as_ref().filter(|_| is_due && !sending.mid.is_empty()) {
            sending.show(picture, rate.load(Ordering::Relaxed), Instant::now(), source, key);
        }
    }
}

/// What the network shall try to carry for pictures with these limits.
pub(crate) fn desired(limits: &[CallLimit]) -> u32 {
    let all = limits.iter().filter(|l| l.active).map(|l| {
        let enough = needs((1280.0 * 720.0 / (l.scale * l.scale).max(1.0)) as u32).0;
        if l.bits == 0 { enough } else { l.bits }
    });
    all.fold(VOICE, u32::saturating_add).min(20_000_000)
}

/// The share of each of so many pictures in what the network carries.
pub(crate) fn share(all: u32, count: usize) -> u32 {
    all.saturating_sub(VOICE).max(30_000) / count.max(1) as u32
}

// ----- what comes in -----

/// Takes the pictures of a medium of the other side.
pub(crate) struct Watch {
    to: SyncSender<Frame>,
    /// One was left out.
    has_gap: bool,
}

impl Watch {
    pub fn start(feed: Arc<Feed>, say: Arc<OnceLock<Say>>) -> Option<Watch> {
        let (to, from) = sync_channel(COMING);
        let run = lean_sys::same_job(move || watch(&from, &feed, &say));
        std::thread::Builder::new().name("call-watch".into()).stack_size(512 << 10).spawn(run).ok()?;
        Some(Watch { to, has_gap: false })
    }

    /// `false` if its thread is gone.
    pub fn put(&mut self, mut frame: Frame) -> bool {
        frame.follows &= !self.has_gap;
        let put = self.to.try_send(frame);
        self.has_gap = put.is_err();
        !matches!(put, Err(TrySendError::Disconnected(_)))
    }
}

/// A picture that needs no other one, and what is known by it.
struct Key {
    coding: Coding,
    size: (u32, u32),
}

/// What a frame says about itself, if it needs no other one.
fn key(codec: Codec, bytes: &[u8]) -> Option<Key> {
    match codec {
        Codec::Vp8 => {
            let head = bytes.first_chunk::<10>()?;
            // RFC 6386, 9.1.
            let side = |low: u8, high: u8| u32::from(u16::from_le_bytes([low, high]) & 0x3fff);
            (head[0] & 1 == 0 && head[3..6] == [0x9d, 1, 0x2a]).then(|| Key { coding: Coding::Vp8, size: (side(head[6], head[7]), side(head[8], head[9])) })
        }
        Codec::H264 => {
            let of = |kind: u8| ts::units(bytes).filter(move |u| u[0] & 31 == kind).map(<[u8]>::to_vec).take(8).collect::<Vec<_>>();
            let (sps, pps) = (of(7), of(8));
            let size = ts::size(sps.first()?)?;
            (!pps.is_empty()).then_some(Key { coding: Coding::Avc { length: 4, sps, pps }, size })
        }
        _ => None,
    }
}

/// The units of a frame in H.264 with lengths in front, as the decoder has them.
fn with_lengths(bytes: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(bytes.len() + 16);
    for unit in ts::units(bytes).filter(|u| !matches!(u[0] & 31, 7..=9)) {
        out.extend_from_slice(&(unit.len() as u32).to_be_bytes());
        out.extend_from_slice(unit);
    }
    out
}

fn watch(from: &Receiver<Frame>, feed: &Feed, say: &OnceLock<Say>) {
    let mut open: Option<(Coding, (u32, u32), Decoder)> = None;
    // Of several qualities one is taken: the largest that still comes.
    let (mut layer, mut heard) = (String::new(), Instant::now());
    let (mut asked, mut is_shown) = (None::<Instant>, false);
    while let Ok(frame) = from.recv() {
        let key = key(frame.codec, &frame.bytes);
        if frame.layer != layer {
            let area = |s: (u32, u32)| s.0 * s.1;
            let is_better = key.as_ref().is_some_and(|k| open.as_ref().is_none_or(|o| area(k.size) > area(o.1)) || heard.elapsed() > STILL * 2);
            if is_better {
                layer.clone_from(&frame.layer);
            } else if open.is_some() {
                continue;
            }
        }
        heard = Instant::now();
        let is_whole = frame.follows && open.is_some();
        if let Some(key) = &key {
            if open.as_ref().is_none_or(|o| o.0 != key.coding || o.1 != key.size || o.2.is_lost()) {
                // The old one goes first.
                drop(open.take());
                open = crate::film::decoder(&key.coding, key.size).map(|d| (key.coding.clone(), key.size, d));
            }
        } else if !is_whole {
            open = None;
        }
        let picture = open.as_mut().and_then(|(_, _, decoder)| match frame.codec {
            Codec::H264 => decoder.decode(&with_lengths(&frame.bytes)),
            _ => decoder.decode(&frame.bytes),
        });
        let Some(picture) = picture else {
            open = None;
            let now = Instant::now();
            if asked.is_none_or(|at| now.saturating_duration_since(at) >= ASK) {
                asked = Some(now);
                say.get().map(|say| say(Order::WantKey(frame.mid)));
            }
            continue;
        };
        let tracks = feed.tracks();
        // Pixels cost the most.
        if is_shown && !tracks.iter().any(|t| t.is_wanted()) {
            continue;
        }
        let Some((width, height, pixels)) = picture.rgba() else { continue };
        if !std::mem::replace(&mut is_shown, true) {
            tracks.iter().for_each(|t| t.mute(false));
        }
        let picture = Arc::new(Picture { width, height, pixels });
        tracks.iter().for_each(|t| t.see(&picture));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::call_media::Media;
    use crate::tracks::Tracks;
    use lean_js::CallWire;
    use std::sync::mpsc::channel;

    struct Seen(Mutex<std::sync::mpsc::Sender<Arc<Picture>>>);

    impl Sink for Seen {
        fn picture(&self, _: u64, picture: &Arc<Picture>) {
            let _ = lock(&self.0).send(picture.clone());
        }
    }

    #[test]
    fn stopped_and_replaced_sources_lose_queued_pictures() {
        let (to, from) = sync_channel(GOING);
        let show = Arc::new(Show(to, Arc::default(), Arc::default()));
        let first = show.bind(1);
        let picture = Arc::new(Picture { width: 1, height: 1, pixels: vec![0; 4] });
        first.picture(7, &picture);
        let second = show.bind(2);
        first.over(7);
        let Ok(Go::Picture(old, _)) = from.try_recv() else { panic!() };
        assert_ne!(old, show.2.load(Ordering::Acquire));
        assert_eq!(show.2.load(Ordering::Acquire), 2);
        second.over(8);
        second.picture(8, &picture);
        assert_eq!(show.2.load(Ordering::Acquire), 0);
        assert!(!from.try_iter().any(|g| matches!(g, Go::Picture(..))));
    }

    /// What one side shows the other one sees, in the larger of two qualities. Needs `leanium-decode` beside the test.
    #[test]
    fn pictures_there_and_back() {
        let (tell, told) = channel();
        let tell = Mutex::new(tell);
        let (here, there, tracks) = (Media::default(), Media::default(), Tracks::default());
        here.connect(Box::new(move |order| lock(&tell).send(order).is_ok()));
        assert!(here.receive(&tracks, 1, false, 1, Box::new(|_| {})) && there.receive(&tracks, 1, false, 2, Box::new(|_| {})));
        let feed = Arc::<Feed>::default();
        tracks.feed(7, false, &feed, Box::new(|_| {}));
        let wire = |track, receives, limits| CallWire { line: 1, mid: "0".into(), track, receives, limits };
        let named = |name: &str, scale| CallLimit { name: name.into(), ..limit(scale) };
        here.rate(4_000_000);
        here.wire(&tracks, wire(7, false, vec![named("h", 1.0), named("l", 4.0)]));
        there.wire(&tracks, wire(0, true, Vec::new()));
        let (tell, seen) = channel();
        tracks.get(2).unwrap().attach(9, Arc::new(Seen(Mutex::new(tell))));
        let picture = Arc::new(Picture { width: 640, height: 360, pixels: [200, 30, 40, 255].repeat(640 * 360) });
        let (mut names, mut got) = (Vec::new(), None);
        let end = Instant::now() + Duration::from_secs(20);
        while Instant::now() < end && !(got.as_ref().is_some_and(|p: &Arc<Picture>| p.width == 640) && names.contains(&"l".to_owned())) {
            feed.tracks().iter().for_each(|t| t.see(&picture));
            std::thread::sleep(Duration::from_millis(30));
            for order in told.try_iter() {
                if let Order::Frame(frame) = order {
                    names.push(frame.layer.clone());
                    there.frame(frame);
                }
            }
            got = seen.try_iter().last().or(got);
        }
        let got = got.expect("a picture");
        assert_eq!((got.width, got.height), (640, 360));
        let near = got.pixels[..3].iter().zip([200u8, 30, 40]).all(|(a, b)| a.abs_diff(b) < 25);
        assert!(near, "{:?}", &got.pixels[..4]);
        here.end();
        there.end();
        assert!(!feed.tracks().iter().any(|t| t.is_wanted()));
    }

    fn limit(scale: f64) -> CallLimit {
        CallLimit { active: true, scale, ..CallLimit::default() }
    }

    #[test]
    fn sizes_follow_the_network() {
        assert_eq!(sized((1280, 720), 1.0, u32::MAX), (1280, 720));
        assert_eq!(sized((1280, 720), 2.0, u32::MAX), (640, 360));
        let small = sized((1280, 720), 1.0, 200_000);
        assert!(small.0 < 700 && small.0 % 2 == 0, "{small:?}");
        assert!(sized((1280, 720), 1.0, 0).1 >= 32);
        assert_eq!(sized((1, 1), 1e9, 0), (32, 32));
        let (sizes, limits) = ([(320, 180), (640, 360), (1280, 720)], [limit(4.0), limit(2.0), limit(1.0)]);
        assert!(shared(&sizes, &limits, 5_000_000).iter().all(Option::is_some));
        assert!(matches!(shared(&sizes, &limits, 500_000)[..], [Some(_), Some(_), None]));
        assert!(matches!(shared(&sizes, &limits, 10)[..], [Some(_), None, None]));
        assert_eq!(shared(&sizes[..1], &[CallLimit { active: false, ..limit(1.0) }], 1_000_000), [None]);
    }

    #[test]
    fn frames_say_what_they_are() {
        let vp8 = [0x10, 0, 0, 0x9d, 1, 0x2a, 0x80, 2, 0xe0, 1, 0];
        assert_eq!(key(Codec::Vp8, &vp8).map(|k| k.size), Some((640, 480)));
        assert!(key(Codec::Vp8, &[0x11, 0, 0, 0x9d, 1, 0x2a, 0, 0, 0, 0]).is_none() && key(Codec::Vp8, &[]).is_none());
        assert_eq!(with_lengths(&[0, 0, 0, 1, 0x67, 1, 0, 0, 1, 0x65, 9]), [0, 0, 0, 2, 0x65, 9]);
        for bad in [&[][..], &[0, 0, 1], &[0, 0, 1, 0x67, 0, 0, 1, 0x68, 1], &[0, 0, 1, 0x67, 0x42, 0, 0x1f]] {
            assert!(key(Codec::H264, bad).is_none());
        }
    }
}
