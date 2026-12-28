//! Tracks of sound and pictures: those of cameras and microphones, and those that connections bring.
//! This is the way between `prelude_capture.js` and the host, which has the devices. Script knows
//! tracks by numbers; what they carry goes from the host to players, to Web Audio and to connections
//! without coming here.

mod record;
pub use record::{RecordCommand, RecordEar, RecordEvent, Recorder, Recording};
use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use crate::audio::AudioTap;
use crate::bindings::{add_native, Args, Natives, Ret, Scope};
use crate::ffi;
use crate::media::MediaId;
use crate::messages::{self, Event, Mail};
use crate::state::Shared;
use crate::strings::{js_str, to_text};

/// Tracks of a document, and lists of devices that it waits for.
const MAX_TRACKS: usize = 256;
const MAX_LISTS: usize = 64;

/// A camera or a microphone, as a page may know it.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct TrackDevice {
    /// Whether it hears, and does not see.
    pub sound: bool,
    /// Another one for each origin; empty before the user has allowed such devices.
    pub id: String,
    /// Its name, empty as well.
    pub label: String,
    /// The same for those that belong together.
    pub group: String,
}

/// What a page wants of a device.
#[derive(Clone, Debug, PartialEq)]
pub struct TrackWish {
    /// Whether it is a microphone.
    pub sound: bool,
    /// Whether it is something of the screen, which the user chooses, and not a camera.
    pub screen: bool,
    /// A [`TrackDevice::id`], or empty.
    pub device: String,
    /// Whether no other one will do.
    pub is_exact: bool,
    /// Width, height, and pictures in a second.
    pub shape: (u32, u32, f64),
    /// Without echo and noise.
    pub clean: bool,
}

/// What happens to a track.
#[derive(Clone, Debug, PartialEq)]
pub enum TrackNews {
    /// Its device is on.
    Open(TrackDevice),
    /// That could not be done, with the name of the exception. There is no more news.
    Failed(&'static str),
    /// Nothing more comes, and not because script has stopped it. The last news.
    Ended,
    /// Nothing comes for now, or something again.
    Muted(bool),
    /// Its pictures are of this size.
    Size(u32, u32),
}

/// What a track calls, from any thread.
pub type TrackEar = Box<dyn Fn(TrackNews) + Send + Sync>;

/// Page-produced samples for a track and its clones.
pub trait TrackFeed: Send + Sync {
    /// Whether a consumer needs samples.
    fn wanted(&self) -> bool;
    /// Wake an idle Web Audio graph when a consumer attaches.
    fn wakes(&self, _wake: Box<dyn Fn() + Send + Sync>) {}
    /// Interleaved stereo from Web Audio. Mono-only consumers hear the mix.
    fn stereo(&self, samples: Arc<[f32]>) {
        let mono = samples
            .chunks_exact(2)
            .map(|p| (p[0] + p[1]) * 0.5)
            .collect();
        self.send(lean_sys::capture::Caught::Sound(mono));
    }
    /// Deliver only to tracks that still exist.
    fn send(&self, piece: lean_sys::capture::Caught);
}

/// Who has the devices, see [`JsHost::track_host`](crate::JsHost::track_host). No call may wait.
pub trait TrackHost: Send + Sync {
    /// Available recording codecs, in order Opus, AAC, H.264 (bits 0 through 2).
    fn recording_codecs(&self) -> u32 {
        0
    }
    /// Begin recording existing tracks.
    fn record(&self, _options: Recording, _ear: RecordEar) -> Option<Recorder> {
        None
    }
    /// Make a local track without opening a device.
    fn generated(&self, _id: u32, _sound: bool, _ear: TrackEar) -> Option<Arc<dyn TrackFeed>> {
        None
    }
    /// Finds out which devices there are, without names if the page may not know them.
    fn devices(&self, done: Box<dyn FnOnce(Vec<TrackDevice>) + Send>);
    /// Turns a device on, for a track with this number. `false` if there can be no more. Whether the user
    /// allows it is for the host to know.
    fn open(&self, id: u32, wish: TrackWish, ear: TrackEar) -> bool;
    /// Another track with the same origin.
    fn copy(&self, from: u32, to: u32, ear: TrackEar) -> bool;
    /// Without, it is silent or black.
    fn enable(&self, id: u32, on: bool);
    /// Pictures of this size and so many in a second from now on.
    fn shape(&self, id: u32, shape: (u32, u32, f64));
    /// Script does not need it any more: its device goes off if nobody else does.
    fn stop(&self, id: u32);
    /// A player that was opened with [`MediaRequest::live`](crate::MediaRequest::live) plays these.
    fn play(&self, player: MediaId, tracks: Vec<u32>);
    /// Its sound, for Web Audio.
    fn tap(&self, id: u32) -> Option<Arc<dyn AudioTap>>;
}

/// Something for script.
pub(crate) enum TrackMail {
    Recording(u32, RecordEvent, Arc<std::sync::atomic::AtomicUsize>, usize),
    News(u32, TrackNews),
    Devices(u32, Vec<TrackDevice>),
}

/// The tracks of a document. They end with it.
#[derive(Default)]
pub(crate) struct Tracks {
    /// Asked for with the first use.
    host: Option<Option<Arc<dyn TrackHost>>>,
    open: BTreeSet<u32>,
    recorders: BTreeMap<u32, Recorder>,
    feeds: BTreeMap<u32, Arc<dyn TrackFeed>>,
    lists: usize,
    last: u32,
}

impl Tracks {
    /// How many there are, and lists that are waited for.
    pub fn len(&self) -> usize {
        self.open.len() + self.lists + self.recorders.len()
    }

    /// A number for a new one.
    fn next(&mut self) -> Option<u32> {
        if self.open.len() >= MAX_TRACKS {
            return None;
        }
        self.last = self.last.checked_add(1)?;
        Some(self.last)
    }
}

impl Drop for Tracks {
    fn drop(&mut self) {
        if let Some(Some(host)) = &self.host {
            self.open.iter().for_each(|id| host.stop(*id));
        }
    }
}

/// The host, and a number for a new track.
fn host(shared: &Shared) -> Option<Arc<dyn TrackHost>> {
    let known = shared.players.borrow_mut().tracks.get_or_insert_default().host.clone();
    match known {
        Some(host) => host,
        None => {
            crate::frames::set_waker(shared);
            let host = shared.host.borrow_mut().track_host();
            shared.players.borrow_mut().tracks.get_or_insert_default().host = Some(host.clone());
            host
        }
    }
}

/// Has the host make a track. Returns its number, 0 if there can be none.
pub(crate) fn make(shared: &Shared, open: impl FnOnce(&dyn TrackHost, u32, TrackEar) -> bool) -> u32 {
    let Some(host) = host(shared) else { return 0 };
    let id = shared.players.borrow_mut().tracks.get_or_insert_default().next();
    let Some(id) = id else { return 0 };
    let mail = shared.mail.clone();
    let ear = move |news| mail.push(Mail::Track(TrackMail::News(id, news)));
    if !open(&*host, id, Box::new(ear)) {
        return 0;
    }
    shared.players.borrow_mut().tracks.get_or_insert_default().open.insert(id);
    id
}

fn number(scope: Scope, args: &Args, at: i32) -> u32 {
    args.get(at).uint32_value(scope).unwrap_or(0)
}

/// `trackDevices()`: the number under which the list comes, 0 if none does.
fn devices(scope: Scope, _: Args, mut rv: Ret) {
    let shared = ffi::shared(scope);
    let Some(host) = host(shared) else { return rv.set_uint32(0) };
    let id = {
        let mut players = shared.players.borrow_mut();
        let tracks = players.tracks.get_or_insert_default();
        if tracks.lists >= MAX_LISTS {
            return rv.set_uint32(0);
        }
        let Some(id) = tracks.last.checked_add(1) else { return rv.set_uint32(0) };
        (tracks.last, tracks.lists) = (id, tracks.lists + 1);
        id
    };
    let mail = shared.mail.clone();
    host.devices(Box::new(move |list| mail.push(Mail::Track(TrackMail::Devices(id, list)))));
    rv.set_uint32(id);
}

/// Width, height and rate from these arguments on.
fn shape_of(scope: Scope, args: &Args, at: i32) -> (u32, u32, f64) {
    let rate = args.get(at + 2).number_value(scope).filter(|r| r.is_finite()).unwrap_or(0.0);
    (number(scope, args, at).min(4096), number(scope, args, at + 1).min(4096), rate)
}

/// `trackOpen(sound, device, isExact, width, height, rate, clean, screen)`: its number, or 0.
fn open(scope: Scope, args: Args, mut rv: Ret) {
    let device = to_text(scope, args.get(1)).filter(|d| d.len() <= 256).unwrap_or_default();
    let shape = shape_of(scope, &args, 3);
    let (sound, screen) = (args.get(0).is_true(), args.get(7).is_true());
    let wish = TrackWish { sound, screen, device, is_exact: args.get(2).is_true(), shape, clean: args.get(6).is_true() };
    rv.set_uint32(make(ffi::shared(scope), |host, id, ear| host.open(id, wish, ear)));
}

fn codecs(scope: Scope, _: Args, mut rv: Ret) {
    rv.set_uint32(host(ffi::shared(scope)).map_or(0, |h| h.recording_codecs()));
}

pub(crate) fn feed(shared: &Shared, id: u32) -> Option<Arc<dyn TrackFeed>> {
    shared
        .players
        .borrow()
        .tracks
        .as_ref()?
        .feeds
        .get(&id)
        .cloned()
}

fn generated(scope: Scope, args: Args, mut rv: Ret) {
    let shared = ffi::shared(scope);
    let sound = args.get(0).is_true();
    rv.set_uint32(make(shared, |host, id, ear| {
        let Some(feed) = host.generated(id, sound, ear) else {
            return false;
        };
        shared
            .players
            .borrow_mut()
            .tracks
            .get_or_insert_default()
            .feeds
            .insert(id, feed);
        true
    }));
}

/// `trackCopy(track)`: the number of the new one, or 0.
fn copy(scope: Scope, args: Args, mut rv: Ret) {
    let from = number(scope, &args, 0);
    let shared = ffi::shared(scope);
    let id = make(shared, |host, id, ear| host.copy(from, id, ear));
    if let Some(feed) = feed(shared, from).filter(|_| id != 0) {
        shared
            .players
            .borrow_mut()
            .tracks
            .get_or_insert_default()
            .feeds
            .insert(id, feed);
    }
    rv.set_uint32(id);
}

/// `trackEnable(track, on)`.
fn enable(scope: Scope, args: Args, _: Ret) {
    let id = number(scope, &args, 0);
    if let Some(host) = host(ffi::shared(scope)) {
        host.enable(id, args.get(1).is_true());
    }
}

/// `trackShape(track, width, height, rate)`.
fn shape(scope: Scope, args: Args, _: Ret) {
    let (id, shape) = (number(scope, &args, 0), shape_of(scope, &args, 1));
    if let Some(host) = host(ffi::shared(scope)) {
        host.shape(id, shape);
    }
}

/// `trackStop(track)`.
fn stop(scope: Scope, args: Args, _: Ret) {
    let id = number(scope, &args, 0);
    let shared = ffi::shared(scope);
    let was = shared
        .players
        .borrow_mut()
        .tracks
        .as_mut()
        .is_some_and(|t| {
            t.feeds.remove(&id);
            t.open.remove(&id)
        });
    if let Some(host) = host(shared).filter(|_| was) {
        host.stop(id);
    }
}

/// `trackPlay(player, tracks)`.
fn play(scope: Scope, args: Args, _: Ret) {
    let player = MediaId(number(scope, &args, 0));
    let mut ids = Vec::new();
    if let Ok(list) = v8::Local::<v8::Array>::try_from(args.get(1)) {
        for i in 0..list.length().min(MAX_TRACKS as u32) {
            let id = list.get_index(scope, i).and_then(|v| v.uint32_value(scope));
            ids.extend(id);
        }
    }
    if let Some(host) = host(ffi::shared(scope)) {
        host.play(player, ids);
    }
}

/// The sound of a track, for Web Audio.
pub(crate) fn tap(shared: &Shared, id: u32) -> Option<Arc<dyn AudioTap>> {
    host(shared)?.tap(id)
}

/// Hands news to script.
pub(crate) fn deliver(scope: &mut v8::PinScope, mail: TrackMail) {
    let (id, what, numbers, texts) = match mail {
        TrackMail::Recording(id, event, pending, size) => {
            pending.fetch_sub(size, std::sync::atomic::Ordering::Relaxed);
            return record::deliver(scope, id, event);
        }
        TrackMail::Devices(id, list) => {
            if let Some(tracks) = &mut ffi::shared(scope).players.borrow_mut().tracks {
                tracks.lists = tracks.lists.saturating_sub(1);
            }
            let texts = list.into_iter().flat_map(|d| [if d.sound { "audioinput" } else { "videoinput" }.into(), d.id, d.label, d.group]);
            (id, 3, Vec::new(), texts.collect())
        }
        TrackMail::News(id, news) => {
            let is_there = ffi::shared(scope).players.borrow().tracks.as_ref().is_some_and(|t| t.open.contains(&id));
            if !is_there {
                return;
            }
            match news {
                TrackNews::Open(device) => (id, 0, Vec::new(), vec![device.label, device.id, device.group]),
                TrackNews::Failed(name) => (id, 1, Vec::new(), vec![name.to_owned()]),
                TrackNews::Ended => (id, 2, Vec::new(), Vec::new()),
                TrackNews::Muted(on) => (id, 4, vec![u32::from(on)], Vec::new()),
                TrackNews::Size(width, height) => (id, 5, vec![width, height], Vec::new()),
            }
        }
    };
    let what = v8::Integer::new(scope, what).into();
    let numbers: Vec<v8::Local<v8::Value>> = numbers.into_iter().map(|n| v8::Integer::new_from_unsigned(scope, n).into()).collect();
    let texts: Vec<v8::Local<v8::Value>> = texts.iter().map(|t: &String| js_str(scope, t).into()).collect();
    let (numbers, texts) = (v8::Array::new_with_elements(scope, &numbers).into(), v8::Array::new_with_elements(scope, &texts).into());
    messages::tell(scope, Event::Track, id, &[what, numbers, texts]);
}

pub(crate) fn natives_into(s: &v8::PinScope<'_, '_, ()>, natives: Natives) {
    add_native(s, natives, "recordCodecs", codecs);
    add_native(s, natives, "recordStart", record::start);
    add_native(s, natives, "recordControl", record::control);
    add_native(s, natives, "trackGenerated", generated);
    add_native(s, natives, "trackDevices", devices);
    add_native(s, natives, "trackOpen", open);
    add_native(s, natives, "trackCopy", copy);
    add_native(s, natives, "trackEnable", enable);
    add_native(s, natives, "trackShape", shape);
    add_native(s, natives, "trackStop", stop);
    add_native(s, natives, "trackPlay", play);
}
