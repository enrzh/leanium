//! The tracks of a document: what a camera, a microphone or a connection gives, on its way to players, to Web
//! Audio and to connections. `lean_js::capture` is the side of script, `lean_sys::capture` has the
//! devices, and knows by the page whether the user has allowed them.
//!
//! Nothing is copied on the way but for a picture that a page wants smaller. Nothing runs before
//! the first track, and none is made before a page asks.

use std::collections::BTreeMap;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock, PoisonError, Weak};
use std::time::{Duration, Instant};

use lean_js::{AudioTap, MediaId, TrackDevice, TrackEar, TrackHost, TrackNews, TrackWish};
use lean_sys::capture::{self, Caught, Fault, Kind, Picture, Running, Wish};

use crate::far::studio::{FarSource, Studio};
use crate::live_play::Live;
use crate::web_audio::Tap;

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Who gets what a track carries. Called on the thread that brings it, so it must not wait.
pub(crate) trait Sink: Send + Sync {
    /// Samples of one channel, [`capture::RATE`] a second, of the track with this number.
    fn sound(&self, track: u64, samples: &Arc<[f32]>) {
        let _ = (track, samples);
    }
    /// Interleaved stereo. Existing mono sinks use the speaker mix.
    fn stereo(&self, track: u64, samples: &Arc<[f32]>) {
        let mono = samples
            .chunks_exact(2)
            .map(|p| (p[0] + p[1]) * 0.5)
            .collect();
        self.sound(track, &mono);
    }
    /// The next picture.
    fn picture(&self, track: u64, picture: &Arc<Picture>) {
        let _ = (track, picture);
    }
    /// Nothing more comes.
    fn over(&self, track: u64) {
        let _ = track;
    }
}

/// Where a track has it from. It ends when this is dropped.
enum Source {
    Device(Wish, #[allow(dead_code)] Running),
    /// Whoever has made it says what comes.
    Feed(Arc<Feed>),
    /// The browser has it: this is the process of a page.
    Far(FarSource),
}

#[derive(Default)]
struct Shape {
    /// 0 is whatever comes.
    size: (u32, u32),
    /// Between two pictures.
    pause: Duration,
    last: Option<Instant>,
    /// What script was told.
    told: (u32, u32),
    /// The page has turned it off, and black has been shown.
    dark: bool,
}

/// One track.
pub(crate) struct Track {
    /// Unlike that of script it is never used again in this process.
    pub number: u64,
    pub is_sound: bool,
    is_on: AtomicBool,
    is_over: AtomicBool,
    shape: Mutex<Shape>,
    sinks: Mutex<Vec<(u64, Arc<dyn Sink>)>>,
    source: Mutex<Option<Source>>,
    ear: TrackEar,
}

/// A number that nobody else in this process has.
pub(crate) fn number() -> u64 {
    static LAST: AtomicU64 = AtomicU64::new(0);
    LAST.fetch_add(1, Ordering::Relaxed) + 1
}

impl Track {
    fn new(is_sound: bool, shape: (u32, u32, f64), ear: TrackEar) -> Arc<Track> {
        let track = Track {
            number: number(),
            is_sound,
            is_on: AtomicBool::new(true),
            is_over: AtomicBool::new(false),
            shape: Mutex::default(),
            sinks: Mutex::default(),
            source: Mutex::new(None),
            ear,
        };
        track.reshape(shape);
        Arc::new(track)
    }

    pub(crate) fn is_feed(&self) -> bool {
        matches!(&*lock(&self.source), Some(Source::Feed(_)))
    }

    pub fn is_over(&self) -> bool {
        self.is_over.load(Ordering::Acquire)
    }

    fn reshape(&self, (width, height, rate): (u32, u32, f64)) {
        let mut shape = lock(&self.shape);
        shape.size = (width.min(4096), height.min(4096));
        // A little less, as pictures do not come on time.
        shape.pause = if rate > 0.0 { Duration::from_secs_f64((0.8 / rate).min(10.0)) } else { Duration::ZERO };
    }

    /// Gives this to all who want it, under a number by which it can be taken back.
    pub fn attach(&self, key: u64, sink: Arc<dyn Sink>) {
        let mut sinks = lock(&self.sinks);
        if self.is_over() {
            drop(sinks);
            return sink.over(self.number);
        }
        sinks.push((key, sink));
        drop(sinks);
        // A newly attached recorder also needs the first black frame.
        lock(&self.shape).dark = false;
        let wake = match &*lock(&self.source) {
            Some(Source::Feed(feed)) => feed.wake.get().cloned(),
            _ => None,
        };
        if let Some(wake) = wake {
            wake();
        }
        self.look();
    }

    /// Has the browser send what it carries only while anyone wants it.
    fn look(&self) {
        if let Some(Source::Far(far)) = &*lock(&self.source) {
            far.want(self.is_wanted());
        }
    }

    /// The browser says something about it.
    pub fn heed(self: &Arc<Self>, news: TrackNews) {
        if let TrackNews::Size(width, height) = news {
            lock(&self.shape).told = (width, height);
        }
        match news {
            TrackNews::Failed(why) => fail(self, why),
            TrackNews::Ended => self.end(true),
            _ if self.is_over() => {}
            news => (self.ear)(news),
        }
    }

    pub fn detach(&self, key: u64) {
        let gone: Vec<_> = lock(&self.sinks).extract_if(.., |s| s.0 == key).collect();
        // Without the lock: it may be the last one.
        drop(gone);
        self.look();
    }

    /// Whether anyone wants it.
    pub fn is_wanted(&self) -> bool {
        !lock(&self.sinks).is_empty()
    }

    fn all(&self) -> Vec<Arc<dyn Sink>> {
        lock(&self.sinks).iter().map(|s| s.1.clone()).collect()
    }

    fn caught(&self, piece: Caught) {
        match piece {
            Caught::Sound(samples) => self.hear(&samples),
            Caught::Picture(picture) => self.see(&picture),
            Caught::Ended => self.end(true),
        }
    }

    /// Samples have come.
    pub fn hear(&self, samples: &Arc<[f32]>) {
        if self.is_over() {
            return;
        }
        let silence: Option<Arc<[f32]>> = (!self.is_on.load(Ordering::Relaxed)).then(|| samples.iter().map(|_| 0.0).collect());
        let samples = silence.as_ref().unwrap_or(samples);
        self.all().iter().for_each(|sink| sink.sound(self.number, samples));
    }

    /// A picture has come.
    pub fn see(&self, picture: &Arc<Picture>) {
        if self.is_over() {
            return;
        }
        let (size, told) = {
            let mut shape = lock(&self.shape);
            let now = Instant::now();
            if shape.last.is_some_and(|at| now.saturating_duration_since(at) < shape.pause) {
                return;
            }
            shape.last = Some(now);
            let size = fitting((picture.width, picture.height), shape.size);
            (size, std::mem::replace(&mut shape.told, size) != size)
        };
        if told {
            (self.ear)(TrackNews::Size(size.0, size.1));
        }
        let is_dark = {
            let on = self.is_on.load(Ordering::Relaxed);
            let mut shape = lock(&self.shape);
            if !on && std::mem::replace(&mut shape.dark, true) {
                // Those who came later see nothing until it is on again: black as well.
                return;
            }
            shape.dark = !on;
            !on
        };
        let sinks = self.all();
        if sinks.is_empty() {
            return;
        }
        let made = if is_dark { Some(black(size)) } else { shrunk(picture, size) };
        let made = made.map(Arc::new);
        let picture = made.as_ref().unwrap_or(picture);
        sinks.iter().for_each(|sink| sink.picture(self.number, picture));
    }

    /// Nothing comes for now, or something again.
    pub fn mute(&self, on: bool) {
        if !self.is_over() {
            (self.ear)(TrackNews::Muted(on));
        }
    }

    /// Nothing more comes. `told`: script does not know that yet.
    pub fn end(&self, told: bool) {
        if self.is_over.swap(true, Ordering::AcqRel) {
            return;
        }
        let sinks = std::mem::take(&mut *lock(&self.sinks));
        let source = lock(&self.source).take();
        drop(source);
        sinks.iter().for_each(|sink| sink.1.over(self.number));
        if told {
            (self.ear)(TrackNews::Ended);
        }
    }

    fn take(&self, source: Source) {
        *lock(&self.source) = Some(source);
        // It may have been stopped meanwhile.
        if self.is_over() {
            let source = lock(&self.source).take();
            drop(source);
        }
    }
}

/// A picture of this size as a page wants it: never larger, and with a side of its own where one is 0.
fn fitting(has: (u32, u32), wants: (u32, u32)) -> (u32, u32) {
    let size = (if wants.0 == 0 { has.0 } else { wants.0 }, if wants.1 == 0 { has.1 } else { wants.1 });
    if size.0 > has.0 || size.1 > has.1 {
        return has;
    }
    (size.0.max(1), size.1.max(1))
}

fn black((width, height): (u32, u32)) -> Picture {
    let count = (width as usize).saturating_mul(height as usize);
    Picture { width, height, pixels: [0, 0, 0, 255].repeat(count) }
}

/// The middle of a picture in another shape, made smaller; `None` if it has that size.
pub(crate) fn shrunk(from: &Picture, (width, height): (u32, u32)) -> Option<Picture> {
    if (from.width, from.height) == (width, height) || width == 0 || height == 0 {
        return None;
    }
    // The part that is taken, as a multiple of what comes out.
    let scale = (f64::from(from.width) / f64::from(width)).min(f64::from(from.height) / f64::from(height));
    let left = (f64::from(from.width) - f64::from(width) * scale) / 2.0;
    let top = (f64::from(from.height) - f64::from(height) * scale) / 2.0;
    // Two points for each side are enough up to a quarter, and nobody asks for less.
    let points = |at: u32, start: f64, most: u32| {
        [0.25, 0.75].map(|part| ((start + (f64::from(at) + part) * scale) as u32).min(most.saturating_sub(1)) as usize)
    };
    let columns: Vec<[usize; 2]> = (0..width).map(|x| points(x, left, from.width).map(|x| x * 4)).collect();
    let row = from.width as usize * 4;
    let mut pixels = Vec::with_capacity(width as usize * height as usize * 4);
    for y in 0..height {
        let rows = points(y, top, from.height).map(|y| from.pixels.get(y * row..(y + 1) * row).unwrap_or_default());
        for column in &columns {
            let mut sum = [0u16; 4];
            for line in rows {
                for &x in column {
                    let pixel = line.get(x..x + 4).unwrap_or(&[0, 0, 0, 255]);
                    sum.iter_mut().zip(pixel).for_each(|(s, p)| *s += u16::from(*p));
                }
            }
            pixels.extend(sum.map(|s| (s / 4) as u8));
        }
    }
    Some(Picture { width, height, pixels })
}

/// Something that is no device, for all tracks that are made of it.
#[derive(Default)]
pub(crate) struct Feed {
    copies: Mutex<Vec<Weak<Track>>>,
    wake: OnceLock<Arc<dyn Fn() + Send + Sync>>,
}

impl Feed {
    fn add(&self, track: &Arc<Track>) {
        let mut all = lock(&self.copies);
        all.retain(|t| t.strong_count() > 0);
        all.push(Arc::downgrade(track));
    }

    /// Those that are left.
    pub fn tracks(&self) -> Vec<Arc<Track>> {
        lock(&self.copies)
            .iter()
            .filter_map(Weak::upgrade)
            .collect()
    }
}

/// Those of a document, by the numbers of script, and the players that play them.
#[derive(Default)]
pub(crate) struct Tracks {
    all: Mutex<BTreeMap<u32, Arc<Track>>>,
    players: Mutex<BTreeMap<u32, Arc<Live>>>,
    job: OnceLock<u64>,
    origin: OnceLock<String>,
    /// What the document may use of that at all.
    limit: OnceLock<capture::Live>,
    /// In the process of a page: where they are at the browser.
    pub far: OnceLock<Option<Arc<Studio>>>,
}

impl Drop for Tracks {
    fn drop(&mut self) {
        let all = std::mem::take(&mut *lock(&self.all));
        all.values().for_each(|track| track.end(false));
    }
}

/// The name of a device for one origin: it says nothing about the device, and is another one the next time
/// the browser runs.
fn disguised(origin: &str, name: &str) -> String {
    static SALT: OnceLock<[u8; 32]> = OnceLock::new();
    let salt = SALT.get_or_init(|| {
        let mut salt = [0; 32];
        // Without chance there is none in the rest of the browser either.
        let _ = ring::rand::SecureRandom::fill(&ring::rand::SystemRandom::new(), &mut salt);
        salt
    });
    let mut hash = ring::digest::Context::new(&ring::digest::SHA256);
    for part in [&salt[..], origin.as_bytes(), &[0], name.as_bytes()] {
        hash.update(part);
    }
    hash.finish().as_ref().iter().map(|b| format!("{b:02x}")).collect()
}

fn known(origin: &str, device: &capture::Device) -> TrackDevice {
    TrackDevice {
        sound: device.kind == Kind::Microphone,
        id: disguised(origin, &device.id),
        label: device.label.clone(),
        group: disguised(origin, &format!("group {}", device.id)),
    }
}

/// What a device tells a track, which it does not hold.
fn listen(track: &Arc<Track>) -> capture::Ear {
    let to = Arc::downgrade(track);
    Box::new(move |caught| {
        let Some(track) = to.upgrade() else { return };
        track.caught(caught);
    })
}

/// Turns a device on for a track, and tells script. On a thread of its own.
fn begin(track: &Arc<Track>, wish: Wish, device: TrackDevice) {
    // A shared device can deliver even before open returns. Keep only the latest
    // piece (or the end) until script knows the device, without stalling other tracks.
    #[derive(Default)]
    struct Opening {
        ready: bool,
        pending: Option<Caught>,
    }
    let opening = Arc::<Mutex<Opening>>::default();
    let state = opening.clone();
    let deliver = listen(track);
    let ear = Box::new(move |piece| {
        let mut start = lock(&state);
        if start.ready {
            drop(start);
            deliver(piece);
        } else if !matches!(start.pending, Some(Caught::Ended)) {
            start.pending = Some(piece);
        }
    });
    match capture::open(&wish, ear) {
        Ok(running) => {
            track.take(Source::Device(wish, running));
            if track.is_over() {
                return;
            }
            (track.ear)(TrackNews::Open(device));
            loop {
                let mut start = lock(&opening);
                let Some(piece) = start.pending.take() else {
                    start.ready = true;
                    break;
                };
                drop(start);
                track.caught(piece);
            }
        }
        Err(fault) => fail(track, match fault {
            Fault::Denied => "NotAllowedError",
            Fault::Missing => "NotFoundError",
            Fault::Busy => "NotReadableError",
        }),
    }
}

fn fail(track: &Arc<Track>, why: &'static str) {
    if !track.is_over() {
        (track.ear)(TrackNews::Failed(why));
        track.end(false);
    }
}

fn spawn(work: impl FnOnce() + Send + 'static) -> bool {
    std::thread::Builder::new().name("tracks".into()).stack_size(512 << 10).spawn(lean_sys::same_job(work)).is_ok()
}

impl Tracks {
    /// Of a document of this origin, on the thread of its page. The user has said yes to the
    /// page of the tab, and only as far as its headers go: a frame has the same job, but whoever
    /// is in it was not asked about.
    pub fn settle(&self, origin: &str, limit: capture::Live) {
        let _ = self.limit.set(limit);
        self.settle_for(origin, if limit.any() { lean_sys::current_job() } else { 0 });
    }

    /// The same, with what the job may use; 0 may use nothing.
    pub fn settle_for(&self, origin: &str, job: u64) {
        let _ = self.job.set(job);
        let _ = self.origin.set(origin.to_owned());
    }

    /// What the user has allowed the page of these.
    pub fn allowed(&self) -> capture::Live {
        let all = capture::allowed(self.job.get().copied().unwrap_or(0));
        let limit = self.limit.get().copied().unwrap_or(capture::Live { camera: true, microphone: true, screen: true });
        capture::Live { camera: all.camera && limit.camera, microphone: all.microphone && limit.microphone, screen: all.screen && limit.screen }
    }

    /// Whether a document may turn such a device on. [`capture::open`] asks only what the job may,
    /// which is that of all documents of the tab.
    fn may_open(&self, kind: Kind) -> bool {
        // The screen is allowed for one time, which `capture` counts.
        let limit = self.limit.get().is_none_or(|l| l.has(kind));
        limit && self.job.get().is_some_and(|job| *job != 0) && (kind == Kind::Screen || self.allowed().has(kind))
    }

    /// How many there are.
    pub fn count(&self) -> usize {
        lock(&self.all).len()
    }

    /// A track that the browser has.
    pub fn far(&self, id: u32, is_sound: bool, source: FarSource, ear: TrackEar) {
        let track = Track::new(is_sound, (0, 0, 0.0), ear);
        track.take(Source::Far(source));
        lock(&self.all).insert(id, track);
    }

    fn origin(&self) -> String {
        self.origin.get().cloned().unwrap_or_default()
    }

    /// Whether a device is on.
    pub fn is_live(&self) -> bool {
        lock(&self.all).values().any(|t| match &*lock(&t.source) {
            Some(Source::Device(..)) => true,
            Some(Source::Far(far)) => far.is_device,
            _ => false,
        })
    }

    /// Whether anything is there that may come to an end by itself.
    pub fn is_open(&self) -> bool {
        !lock(&self.all).is_empty()
    }

    pub fn get(&self, id: u32) -> Option<Arc<Track>> {
        lock(&self.all).get(&id).cloned()
    }

    /// A track with what someone else brings.
    pub fn feed(&self, id: u32, is_sound: bool, feed: &Arc<Feed>, ear: TrackEar) {
        let track = Track::new(is_sound, (0, 0, 0.0), ear);
        feed.add(&track);
        track.take(Source::Feed(feed.clone()));
        lock(&self.all).insert(id, track);
    }

    /// What this player plays, for its thread.
    pub fn player(&self, id: MediaId) -> Arc<Live> {
        let live = Arc::<Live>::default();
        lock(&self.players).insert(id.0, live.clone());
        live
    }

    pub fn close(&self, id: MediaId) {
        let live = lock(&self.players).remove(&id.0);
        drop(live);
    }
}

impl lean_js::TrackFeed for Feed {
    fn wanted(&self) -> bool {
        self.tracks().iter().any(|t| t.is_wanted())
    }

    fn wakes(&self, wake: Box<dyn Fn() + Send + Sync>) {
        let _ = self.wake.set(wake.into());
    }

    fn stereo(&self, samples: Arc<[f32]>) {
        for track in self.tracks().into_iter().filter(|t| !t.is_over()) {
            let silence: Arc<[f32]>;
            let data = if track.is_on.load(Ordering::Relaxed) {
                &samples
            } else {
                silence = vec![0.; samples.len()].into();
                &silence
            };
            for sink in track.all() {
                sink.stereo(track.number, data);
            }
        }
    }

    fn send(&self, piece: Caught) {
        for track in self.tracks() {
            track.caught(piece.clone());
        }
    }
}

impl TrackHost for Tracks {
    fn recording_codecs(&self) -> u32 {
        crate::recorder::codecs()
    }

    fn record(
        &self,
        options: lean_js::Recording,
        ear: lean_js::RecordEar,
    ) -> Option<lean_js::Recorder> {
        crate::recorder::start(self, options, ear)
    }

    fn generated(
        &self,
        id: u32,
        sound: bool,
        ear: TrackEar,
    ) -> Option<Arc<dyn lean_js::TrackFeed>> {
        let feed = Arc::<Feed>::default();
        self.feed(id, sound, &feed, ear);
        Some(feed)
    }

    fn devices(&self, done: Box<dyn FnOnce(Vec<TrackDevice>) + Send>) {
        let may = self.allowed();
        let origin = self.origin();
        // A page that waits for it without end is no worse off than one that hears of nothing.
        spawn(move || {
            let mut list: Vec<TrackDevice> = Vec::new();
            for device in capture::devices() {
                let is_known = if device.kind == Kind::Camera { may.camera } else { may.microphone };
                let shown = if is_known { known(&origin, &device) } else { TrackDevice { sound: device.kind == Kind::Microphone, ..TrackDevice::default() } };
                // Not even how many there are.
                if is_known || !list.contains(&shown) {
                    list.push(shown);
                }
            }
            done(list);
        });
    }

    fn open(&self, id: u32, wish: TrackWish, ear: TrackEar) -> bool {
        // The screen comes in the size that is wanted, and nothing is cut off.
        let (shape, size) = match wish.shape {
            _ if wish.sound => ((0, 0, 0.0), (0, 0)),
            (width, height, rate) if wish.screen => ((0, 0, rate), (width, height)),
            shape => (shape, (shape.0, shape.1)),
        };
        let track = Track::new(wish.sound, shape, ear);
        lock(&self.all).insert(id, track.clone());
        let origin = self.origin();
        let kind = if wish.screen { Kind::Screen } else if wish.sound { Kind::Microphone } else { Kind::Camera };
        let may = self.may_open(kind);
        let started = spawn(move || {
            if !may {
                return fail(&track, "NotAllowedError");
            }
            if wish.screen {
                // A name of its own, as the user chooses each time.
                let device = capture::Device { kind: Kind::Screen, id: format!("screen {}", track.number), label: "Screen".into() };
                let own = Wish { kind: Kind::Screen, device: Some(device.id.clone()), size, clean: false };
                return begin(&track, own, known(&origin, &device));
            }
            let of_kind: Vec<capture::Device> = capture::devices().into_iter().filter(|d| d.kind == kind).collect();
            let chosen = of_kind.iter().find(|d| !wish.device.is_empty() && disguised(&origin, &d.id) == wish.device);
            if chosen.is_none() && wish.is_exact {
                return fail(&track, "OverconstrainedError");
            }
            let Some(device) = chosen.or(of_kind.first()) else { return fail(&track, "NotFoundError") };
            let own = Wish { kind, device: Some(device.id.clone()), size, clean: wish.clean };
            begin(&track, own, known(&origin, device));
        });
        if !started {
            lock(&self.all).remove(&id);
        }
        started
    }

    fn copy(&self, from: u32, to: u32, ear: TrackEar) -> bool {
        let Some(old) = self.get(from) else { return false };
        let shape = {
            let shape = lock(&old.shape);
            let rate = if shape.pause.is_zero() { 0.0 } else { 0.8 / shape.pause.as_secs_f64() };
            (shape.size.0, shape.size.1, rate)
        };
        let source = match &*lock(&old.source) {
            Some(Source::Device(wish, _)) => Ok(wish.clone()),
            Some(Source::Feed(feed)) => Err(feed.clone()),
            Some(Source::Far(_)) | None => return false,
        };
        let track = Track::new(old.is_sound, shape, ear);
        match source {
            Ok(wish) => {
                let new = track.clone();
                // The device is on already, but that can change at any moment.
                let run = move || match capture::open(&wish, listen(&new)) {
                    Ok(running) => new.take(Source::Device(wish, running)),
                    Err(_) => new.end(true),
                };
                if !spawn(run) {
                    return false;
                }
            }
            Err(feed) => {
                feed.add(&track);
                track.take(Source::Feed(feed));
            }
        }
        lock(&self.all).insert(to, track);
        true
    }

    fn enable(&self, id: u32, on: bool) {
        if let Some(track) = self.get(id) {
            track.is_on.store(on, Ordering::Relaxed);
        }
    }

    fn shape(&self, id: u32, shape: (u32, u32, f64)) {
        if let Some(track) = self.get(id) {
            track.reshape(shape);
        }
    }

    fn stop(&self, id: u32) {
        let track = lock(&self.all).remove(&id);
        if let Some(track) = track {
            track.end(false);
        }
    }

    fn play(&self, player: MediaId, tracks: Vec<u32>) {
        let live = lock(&self.players).get(&player.0).cloned();
        if let Some(live) = live {
            live.set(tracks.into_iter().filter_map(|id| self.get(id)).collect());
        }
    }

    fn tap(&self, id: u32) -> Option<Arc<dyn AudioTap>> {
        let track = self.get(id).filter(|t| t.is_sound)?;
        let key = number();
        let tap = Arc::new(Tap::for_track(&track, key));
        tap.judge(&Arc::default());
        track.attach(key, Arc::new(ToTap(Arc::downgrade(&tap))));
        Some(tap)
    }
}

/// The way of a track to Web Audio, as long as a node hears it.
struct ToTap(Weak<Tap>);

impl Sink for ToTap {
    fn sound(&self, _: u64, samples: &Arc<[f32]>) {
        if let Some(tap) = self.0.upgrade() {
            tap.put(samples);
        }
    }

    fn over(&self, _: u64) {
        if let Some(tap) = self.0.upgrade() {
            tap.end();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::mpsc::channel;

    #[test]
    fn dropping_a_tap_detaches_it() {
        let tracks = Tracks::default();
        tracks.feed(1, true, &Arc::default(), Box::new(|_| {}));
        let track = tracks.get(1).unwrap();
        for _ in 0..100 {
            let tap = tracks.tap(1).unwrap();
            assert!(track.is_wanted());
            drop(tap);
            assert!(!track.is_wanted());
        }
    }

    fn picture(width: u32, height: u32) -> Picture {
        let pixels = (0..width * height).flat_map(|i| [(i % width) as u8, (i / width) as u8, 7, 255]).collect();
        Picture { width, height, pixels }
    }

    #[test]
    fn pictures_get_smaller_and_keep_their_shape() {
        assert_eq!(fitting((640, 480), (0, 0)), (640, 480));
        assert_eq!(fitting((640, 480), (1280, 720)), (640, 480));
        assert_eq!(fitting((640, 480), (320, 0)), (320, 480));
        assert!(shrunk(&picture(8, 8), (8, 8)).is_none());
        let small = shrunk(&picture(16, 8), (4, 4)).unwrap();
        assert_eq!((small.width, small.height, small.pixels.len()), (4, 4, 64));
        // The middle of it.
        assert_eq!(small.pixels[..4], [4, 0, 7, 255]);
        let odd = shrunk(&Picture { width: 5, height: 5, pixels: Vec::new() }, (3, 2)).unwrap();
        assert_eq!(odd.pixels.len(), 24);
    }

    #[derive(Default)]
    struct Seen(Mutex<Vec<(u32, u32, u8)>>, AtomicBool);

    impl Sink for Seen {
        fn picture(&self, _: u64, p: &Arc<Picture>) {
            lock(&self.0).push((p.width, p.height, p.pixels[2]));
        }
        fn over(&self, _: u64) {
            self.1.store(true, Ordering::Relaxed);
        }
    }

    #[test]
    fn a_track_carries_what_is_wanted_until_it_is_over() {
        let (tell, told) = channel();
        let tell = Mutex::new(tell);
        let track = Track::new(false, (4, 4, 0.0), Box::new(move |n| drop(lock(&tell).send(n))));
        let seen = Arc::<Seen>::default();
        track.attach(1, seen.clone());
        let big = Arc::new(picture(8, 8));
        track.see(&big);
        track.is_on.store(false, Ordering::Relaxed);
        track.see(&big);
        track.see(&big);
        track.is_on.store(true, Ordering::Relaxed);
        track.see(&big);
        assert_eq!(*lock(&seen.0), [(4, 4, 7), (4, 4, 0), (4, 4, 7)]);
        track.end(true);
        track.see(&big);
        assert_eq!(lock(&seen.0).len(), 3);
        assert!(seen.1.load(Ordering::Relaxed));
        assert_eq!(told.try_iter().collect::<Vec<_>>(), [TrackNews::Size(4, 4), TrackNews::Ended]);
        // Whoever comes late learns that at once.
        let late = Arc::<Seen>::default();
        track.attach(2, late.clone());
        assert!(late.1.load(Ordering::Relaxed) && !track.is_wanted());
    }

    #[test]
    fn names_of_devices_differ_by_origin() {
        assert_eq!(disguised("https://a.test", "x"), disguised("https://a.test", "x"));
        assert_ne!(disguised("https://a.test", "x"), disguised("https://b.test", "x"));
        assert_eq!(disguised("https://a.test", "x").len(), 64);
    }

    const ALL: capture::Live = capture::Live { camera: true, microphone: true, screen: true };

    /// A frame has the job of its tab. What the user has allowed the page there is not for it, nor is
    /// more for a page than its headers let it have.
    #[test]
    fn a_yes_is_for_the_page_of_the_tab_alone() {
        const JOB: u64 = 0xfeed_2002;
        capture::make_up();
        let _job = lean_sys::Job::begin(JOB);
        capture::allow(JOB, ALL);
        for (limit, sound, camera) in [(capture::Live::default(), false, false), (capture::Live { microphone: true, ..Default::default() }, true, false), (ALL, true, true)] {
            let tracks = Tracks::default();
            tracks.settle("https://a.test", limit);
            let (tell, told) = channel();
            tracks.devices(Box::new(move |all| drop(tell.send(all))));
            let all = told.recv_timeout(Duration::from_secs(5)).unwrap();
            assert!(all.iter().all(|d| d.label.is_empty() != if d.sound { sound } else { camera }), "{limit:?} {all:?}");
            for (is_sound, screen, may) in [(true, false, sound), (false, false, camera), (false, true, limit.screen)] {
                let (tell, told) = channel();
                let tell = Mutex::new(tell);
                let wish = TrackWish { sound: is_sound, screen, device: String::new(), is_exact: false, shape: (160, 120, 0.0), clean: true };
                assert!(tracks.open(1, wish, Box::new(move |n| drop(lock(&tell).send(n)))));
                let first = told.recv_timeout(Duration::from_secs(5)).unwrap();
                assert_eq!(first == TrackNews::Failed("NotAllowedError"), !may, "{limit:?} {is_sound} {screen} {first:?}");
                tracks.stop(1);
            }
        }
        capture::end(JOB);
    }

    #[test]
    fn a_page_gets_devices_only_after_the_yes() {
        const JOB: u64 = 0xfeed_2001;
        capture::make_up();
        let _job = lean_sys::Job::begin(JOB);
        let tracks = Tracks::default();
        tracks.settle("https://a.test", ALL);
        let list = || {
            let (tell, told) = channel();
            tracks.devices(Box::new(move |all| drop(tell.send(all))));
            told.recv_timeout(Duration::from_secs(5)).unwrap()
        };
        assert!(list().len() == 2 && list().iter().all(|d| d.id.is_empty() && d.label.is_empty()));
        let open = |id: u32, device: &str, is_exact: bool| {
            let (tell, told) = channel();
            let tell = Mutex::new(tell);
            let wish = TrackWish { sound: false, screen: device == "screen", device: device.into(), is_exact, shape: (160, 120, 0.0), clean: true };
            assert!(tracks.open(id, wish, Box::new(move |n| drop(lock(&tell).send(n)))));
            (told.recv_timeout(Duration::from_secs(5)).unwrap(), told)
        };
        assert_eq!(open(1, "", false).0, TrackNews::Failed("NotAllowedError"));
        capture::allow(JOB, capture::Live { camera: true, ..Default::default() });
        let camera = list().into_iter().find(|d| !d.sound).unwrap();
        assert_eq!((camera.label.as_str(), camera.id.len()), ("Made-up camera", 64));
        assert_eq!(open(2, "nothing", true).0, TrackNews::Failed("OverconstrainedError"));
        let (first, told) = open(3, &camera.id, true);
        assert_eq!(first, TrackNews::Open(camera));
        assert_eq!(told.recv_timeout(Duration::from_secs(5)), Ok(TrackNews::Size(160, 120)));
        assert!(tracks.is_live() && capture::live(JOB).camera);
        // The screen is shared one time for each answer, and a copy of it is the same.
        assert_eq!(open(5, "screen", false).0, TrackNews::Failed("NotAllowedError"));
        capture::allow(JOB, capture::Live { screen: true, ..Default::default() });
        let (first, seen) = open(5, "screen", false);
        assert!(matches!(first, TrackNews::Open(d) if d.label == "Screen" && !d.sound));
        assert_eq!(seen.recv_timeout(Duration::from_secs(5)), Ok(TrackNews::Size(160, 120)));
        assert_eq!(open(6, "screen", false).0, TrackNews::Failed("NotAllowedError"));
        tracks.stop(5);
        assert!(tracks.copy(3, 4, Box::new(|_| {})) && !tracks.copy(9, 10, Box::new(|_| {})));
        capture::end(JOB);
        assert_eq!(told.recv_timeout(Duration::from_secs(5)), Ok(TrackNews::Ended));
        assert!(!tracks.get(3).is_some_and(|t| !t.is_over()));
    }
}
