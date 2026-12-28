//! Tracks and connections of a page in a process of its own: the browser has them, see `lean_ipc::studio`, and here
//! is what script and players see of them. The tracks are those of [`Tracks`], with the browser as their source, so
//! that players and Web Audio need not know.
//!
//! News is dealt with on a thread of its own, begun with the first of them: the one that reads from the browser must not
//! wait, and pictures are copied here.

use std::collections::BTreeMap;
use std::os::fd::OwnedFd;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::mpsc::{channel, Sender};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError, Weak};

use lean_ipc::call::Word;
use lean_ipc::still::Up;
use lean_ipc::studio::{Device, Limit, StudioAct, StudioNews, MAX_LIMITS, MAX_NAME, MAX_SAMPLES, MAX_SIDE, SLOTS};
use lean_js::{AudioTap, CallEar, CallHost, CallLine, CallWire, CallWord, MediaId, TrackDevice, TrackEar, TrackHost, TrackNews, TrackWish};
use lean_sys::capture::{Line as OwnLine, Picture};
use lean_sys::Sheet;

use super::Line;
use crate::calls::{given, lost, order_of, Calls, Ends};
use crate::security::{document_of, PageSecurity};
use crate::tracks::Tracks;

/// Why there is no track, by the number that is sent.
pub(super) const REASONS: [&str; 4] = ["NotAllowedError", "NotFoundError", "NotReadableError", "OverconstrainedError"];

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

/// A number that nothing else of this process has at the browser.
fn number() -> u64 {
    static LAST: AtomicU64 = AtomicU64::new(0);
    LAST.fetch_add(1, Ordering::Relaxed) + 1
}

type Lists = BTreeMap<u32, Box<dyn FnOnce(Vec<TrackDevice>) + Send>>;

/// What a document has at the browser. It is gone there when this is dropped.
pub(crate) struct Studio {
    line: &'static Line,
    id: u64,
    tracks: Weak<Tracks>,
    last: AtomicU32,
    lists: Mutex<Lists>,
    ears: Mutex<BTreeMap<u32, Arc<CallEar>>>,
    /// The memory for the pictures of tracks, and how much each place has.
    sheets: Mutex<BTreeMap<u32, (Sheet, usize)>>,
}

/// Those that there are, by the number that the browser knows them by.
static ALL: Mutex<BTreeMap<u64, Weak<Studio>>> = Mutex::new(BTreeMap::new());

impl Studio {
    fn say(&self, act: StudioAct) -> bool {
        self.line.send(self.id, Up::Studio(act))
    }

    fn next(&self) -> u32 {
        self.last.fetch_add(1, Ordering::Relaxed).wrapping_add(1)
    }

    fn hear(&self, news: StudioNews, file: Option<OwnedFd>) {
        let track = |id| self.tracks.upgrade().and_then(|t| t.get(id));
        let tell = |id, news| if let Some(track) = track(id) { track.heed(news) };
        match news {
            StudioNews::Devices(number, all) => {
                let done = lock(&self.lists).remove(&number);
                if let Some(done) = done {
                    done(all.into_iter().map(known).collect());
                }
            }
            StudioNews::Open(id, device) => tell(id, TrackNews::Open(known(device))),
            StudioNews::Failed(id, why) => tell(id, TrackNews::Failed(REASONS.get(usize::from(why)).copied().unwrap_or(REASONS[0]))),
            StudioNews::Ended(id) => tell(id, TrackNews::Ended),
            StudioNews::Muted(id, on) => tell(id, TrackNews::Muted(on)),
            StudioNews::Size(id, width, height) => tell(id, TrackNews::Size(width, height)),
            StudioNews::Sound(id, samples) => {
                if let Some(track) = track(id) {
                    track.hear(&samples.into());
                }
            }
            StudioNews::Sheet(id, each) => {
                let each = each as usize;
                let sheet = file.and_then(|file| Sheet::open(&file, each.checked_mul(SLOTS)?).ok());
                if let (Some(sheet), Some(_)) = (sheet, track(id)) {
                    lock(&self.sheets).insert(id, (sheet, each));
                }
            }
            StudioNews::Picture(id, slot, width, height, serial) => {
                let picture = self.picture(id, slot, width, height);
                self.say(StudioAct::Taken(id, slot, serial));
                if let (Some(track), Some(picture)) = (track(id), picture) {
                    track.see(&Arc::new(picture));
                }
            }
            StudioNews::Said(id, word) => {
                let ear = lock(&self.ears).get(&id).cloned();
                if let Some(ear) = ear {
                    ear(given(word));
                }
            }
        }
    }

    fn picture(&self, id: u32, slot: u8, width: u32, height: u32) -> Option<Picture> {
        let sheets = lock(&self.sheets);
        let (sheet, each) = sheets.get(&id)?;
        let len = (width.min(MAX_SIDE) as usize) * (height.min(MAX_SIDE) as usize) * 4;
        let mut pixels = vec![0; if len <= *each { len } else { return None }];
        sheet.read(usize::from(slot).checked_mul(*each)?, &mut pixels).then_some(Picture { width, height, pixels })
    }
}

impl Drop for Studio {
    fn drop(&mut self) {
        lock(&ALL).remove(&self.id);
        self.say(StudioAct::End);
    }
}

fn known(device: Device) -> TrackDevice {
    let Device { sound, id, label, group } = device;
    TrackDevice { sound, id, label, group }
}

type Mail = (u64, StudioNews, Option<OwnedFd>);

/// Takes what the browser says about a studio, with the file that came with it. Never waits.
pub fn hear(id: u64, news: StudioNews, file: Option<OwnedFd>) {
    static TO: Mutex<Option<Sender<Mail>>> = Mutex::new(None);
    let mut to = lock(&TO);
    if to.is_none() {
        let (sender, news) = channel::<Mail>();
        let run = move || {
            for (id, news, file) in news {
                let studio = lock(&ALL).get(&id).and_then(Weak::upgrade);
                if let Some(studio) = studio {
                    studio.hear(news, file);
                }
            }
        };
        if std::thread::Builder::new().name("studio".into()).stack_size(512 << 10).spawn(run).is_ok() {
            *to = Some(sender);
        }
    }
    if let Some(to) = &*to {
        let _ = to.send((id, news, file));
    }
}

/// Where a track has it from.
pub(crate) struct FarSource {
    studio: Arc<Studio>,
    track: u32,
    /// Whether it is a device, and no connection.
    pub is_device: bool,
    told: AtomicBool,
}

impl FarSource {
    fn new(studio: &Arc<Studio>, track: u32, is_device: bool) -> FarSource {
        FarSource { studio: studio.clone(), track, is_device, told: AtomicBool::new(false) }
    }

    /// Whether anyone here wants what it carries.
    pub fn want(&self, on: bool) {
        if self.told.swap(on, Ordering::AcqRel) != on {
            self.studio.say(StudioAct::Want(self.track, on));
        }
    }
}

impl Drop for FarSource {
    fn drop(&mut self) {
        lock(&self.studio.sheets).remove(&self.track);
        self.studio.say(StudioAct::Stop(self.track));
    }
}

/// What script asks for tracks and connections.
pub(crate) struct Host {
    studio: Arc<Studio>,
    tracks: Arc<Tracks>,
    calls: Arc<Calls>,
}

/// That of a document. `None` if the browser knows none that could speak for it.
pub(crate) fn host(tracks: &Arc<Tracks>, calls: &Arc<Calls>, page: &PageSecurity) -> Option<Arc<Host>> {
    let begin = || {
        let (line, document) = (super::line()?, document_of(page)?);
        let studio = Arc::new(Studio {
            line,
            id: number(),
            tracks: Arc::downgrade(tracks),
            last: AtomicU32::new(0),
            lists: Mutex::default(),
            ears: Mutex::default(),
            sheets: Mutex::default(),
        });
        lock(&ALL).insert(studio.id, Arc::downgrade(&studio));
        studio.say(StudioAct::Begin { document });
        Some(studio)
    };
    let studio = tracks.far.get_or_init(begin).clone()?;
    Some(Arc::new(Host { studio, tracks: tracks.clone(), calls: calls.clone() }))
}

fn shape_of((width, height, rate): (u32, u32, f64)) -> (u32, u32, f32) {
    (width, height, rate as f32)
}

impl TrackHost for Host {
    fn recording_codecs(&self) -> u32 {
        self.tracks.recording_codecs()
    }

    fn record(
        &self,
        options: lean_js::Recording,
        ear: lean_js::RecordEar,
    ) -> Option<lean_js::Recorder> {
        self.tracks.record(options, ear)
    }

    fn generated(
        &self,
        id: u32,
        sound: bool,
        ear: TrackEar,
    ) -> Option<Arc<dyn lean_js::TrackFeed>> {
        self.tracks.generated(id, sound, ear)
    }

    fn devices(&self, done: Box<dyn FnOnce(Vec<TrackDevice>) + Send>) {
        let number = self.studio.next();
        lock(&self.studio.lists).insert(number, done);
        self.studio.say(StudioAct::Devices(number));
    }

    fn open(&self, id: u32, wish: TrackWish, ear: TrackEar) -> bool {
        // Nothing has such a name.
        let device = if wish.device.len() > MAX_NAME { "-".into() } else { wish.device };
        self.tracks.far(id, wish.sound, FarSource::new(&self.studio, id, true), ear);
        let shape = shape_of(wish.shape);
        self.studio.say(StudioAct::Open { track: id, sound: wish.sound, screen: wish.screen, device, exact: wish.is_exact, shape, clean: wish.clean })
    }

    fn copy(&self, from: u32, to: u32, ear: TrackEar) -> bool {
        let Some(old) = self.tracks.get(from).filter(|t| !t.is_over()) else { return false };
        if old.is_feed() { return self.tracks.copy(from, to, ear) }
        self.tracks.far(to, old.is_sound, FarSource::new(&self.studio, to, true), ear);
        self.studio.say(StudioAct::Copy { from, to })
    }

    fn enable(&self, id: u32, on: bool) {
        if self.tracks.get(id).is_some_and(|t| t.is_feed()) {
            return self.tracks.enable(id, on);
        }
        self.studio.say(StudioAct::Enable(id, on));
    }

    fn shape(&self, id: u32, shape: (u32, u32, f64)) {
        if self.tracks.get(id).is_some_and(|t| t.is_feed()) {
            return self.tracks.shape(id, shape);
        }
        self.studio.say(StudioAct::Shape(id, shape_of(shape)));
    }

    fn stop(&self, id: u32) {
        self.tracks.stop(id);
    }

    fn play(&self, player: MediaId, tracks: Vec<u32>) {
        self.tracks.play(player, tracks);
    }

    fn tap(&self, id: u32) -> Option<Arc<dyn AudioTap>> {
        self.tracks.tap(id)
    }
}

/// A connection.
struct FarCall {
    studio: Arc<Studio>,
    id: u32,
    ear: Arc<CallEar>,
    is_over: AtomicBool,
}

impl FarCall {
    /// `false` if it was over before.
    fn close(&self) -> bool {
        lock(&self.studio.ears).remove(&self.id);
        let first = !self.is_over.swap(true, Ordering::AcqRel);
        if first {
            self.studio.say(StudioAct::Close(self.id));
        }
        first
    }
}

impl Ends for FarCall {
    fn end(&self) {
        if self.close() {
            (self.ear)(lost());
        }
    }
}

struct FarLine {
    call: Arc<FarCall>,
    tracks: Arc<Tracks>,
    /// Those of what the other side sends.
    received: Mutex<Vec<u32>>,
}

impl Drop for FarLine {
    fn drop(&mut self) {
        self.call.close();
        for track in lock(&self.received).iter().filter_map(|id| self.tracks.get(*id)) {
            track.end(false);
        }
    }
}

impl CallHost for Host {
    fn open(&self, relayed: bool, ear: CallEar) -> Option<Box<dyn CallLine>> {
        let call = Arc::new(FarCall { studio: self.studio.clone(), id: self.studio.next(), ear: Arc::new(ear), is_over: AtomicBool::new(false) });
        // Before the answer can come.
        lock(&self.studio.ears).insert(call.id, call.ear.clone());
        if !self.studio.say(StudioAct::Call { call: call.id, relayed }) {
            return None;
        }
        let known: Weak<dyn Ends> = Arc::<FarCall>::downgrade(&call);
        self.calls.add(known);
        Some(Box::new(FarLine { call, tracks: self.tracks.clone(), received: Mutex::default() }))
    }
}

impl CallLine for FarLine {
    fn receive(&self, line: u32, sound: bool, track: u32, ear: TrackEar) -> bool {
        self.tracks.far(track, sound, FarSource::new(&self.call.studio, track, false), ear);
        lock(&self.received).push(track);
        self.call.studio.say(StudioAct::Receive { call: self.call.id, line, sound, track })
    }

    fn wire(&self, wire: CallWire) {
        let CallWire { line, mid, track, receives, limits } = wire;
        if mid.len() > MAX_NAME || limits.len() > MAX_LIMITS || limits.iter().any(|l| l.name.len() > MAX_NAME) {
            return;
        }
        let limits = limits.into_iter().map(|l| Limit { name: l.name, active: l.active, bits: l.bits, scale: l.scale as f32, rate: l.rate as f32 }).collect();
        self.call.studio.say(StudioAct::Wire { call: self.call.id, line, mid, track, receives, limits });
    }

    fn send(&self, word: CallWord) -> bool {
        // The browser looks as well, but only here can script be told at once.
        let Some(order) = order_of(word) else { return false };
        let word: Word = order.word();
        !self.call.is_over.load(Ordering::Acquire) && word.fits() && self.call.studio.say(StudioAct::Say(self.call.id, word))
    }
}

/// Sound that is to be heard soon, here or at the browser.
pub(crate) enum Loud {
    Own(OwnLine),
    Far(&'static Line, u64),
}

impl Loud {
    /// May wait for the system.
    pub fn open() -> Loud {
        match super::line() {
            Some(line) => {
                let id = number();
                line.send(id, Up::Studio(StudioAct::Line));
                Loud::Far(line, id)
            }
            None => Loud::Own(OwnLine::open()),
        }
    }

    pub fn put(&self, samples: &[f32], volume: f32) {
        match self {
            Loud::Own(line) => line.put(samples, volume),
            Loud::Far(line, id) => samples.chunks(MAX_SAMPLES).for_each(|part| {
                line.send(*id, Up::Studio(StudioAct::Sound(volume, part.to_vec())));
            }),
        }
    }
}

impl Drop for Loud {
    fn drop(&mut self) {
        if let Loud::Far(line, id) = self {
            line.send(*id, Up::Studio(StudioAct::Hush));
        }
    }
}
