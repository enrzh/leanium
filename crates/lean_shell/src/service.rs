//! Service workers: scripts of a site that stay when its pages are gone, and
//! answer the requests of those.
//!
//! What belongs to an origin below a top-level site ([`Place`], the partition
//! that databases have) is a [`Part`]: its registrations, the versions of their
//! scripts, and the documents that are open ([`Guest`]). The [`Hub`] of a profile
//! has all of them, behind one lock, which is never held while something runs, is fetched,
//! or is read from or written to a file ([`Hub::open`], [`Later`]), nor while a message with ports is sent or dropped: a port that closes
//! leads anywhere, also back to here. Texts may be sent, as only the [`Post`] or the
//! desk of a worker is locked for them. `shelf` keeps scripts in the profile, `keeper` has the workers that
//! run, `jobs` brings new versions in, and `serve` asks for answers.
//!
//! The rules:
//!
//! * Only documents of a trustworthy origin, in trustworthy ones, have any; none
//!   in a sandbox without `allow-same-origin`. For all others
//!   `navigator.serviceWorker` does not exist.
//! * All of this is in the browser. A page in a process of its own says what it wants
//!   for a document by its number (`far::Attendant`); the origin, the partition and the
//!   scope are looked up here. The script of a worker runs in a process like that of a
//!   page then ([`service_workers_apart`], `engine`), and nothing that it reports is
//!   believed: it can do what script of its site could, and no more.
//! * A worker hears of the requests of documents of its own partition only. What
//!   it answers passes the checks for the document again: policies, types and
//!   integrity. What nobody may read stays here ([`Veil`]): script has a name for it.
//! * No answer or a late one leads to the network, an error is what the document
//!   gets.
//! * Shared workers (`shared`) use the same engine and the same guests, but need no
//!   registration and no secure document: a [`Guest`] that `serves` not has only those.
//! * A worker without work ends after [`IDLE`], and there are never more than
//!   [`MAX_ALIVE`].

mod engine;
mod errands;
mod jobs;
mod keeper;
mod orders;
mod serve;
mod shared;
mod shelf;
mod windows;
pub use windows::{service_windows, ServiceWindows, WindowAction};

use std::collections::{HashMap, VecDeque};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError, Weak};
use std::time::{Duration, SystemTime};

use lean_js::{BroadcastGroup, Parcel, ServiceNote};
use lean_net::{AddressSpace, Client, Profile};
use lean_style::Url;

use crate::script_host::Bell;
use crate::security::{is_in_page_process, is_trustworthy, Framing, Origin, PageSecurity};
use engine::Starter;
use keeper::Running;
use shelf::{Due, Scripts, Shelf};

pub use engine::{work as work_as_service_worker, Reports, Starter as ServiceStarter, Workshop};
pub(crate) use serve::{ask, ask_document, may_answer, Asked, Reply};

/// Workers that run at a time, in a profile.
const MAX_ALIVE: usize = 4;
/// How long one stays that has nothing to do.
const IDLE: Duration = Duration::from_secs(20);
/// Registrations of a partition.
const MAX_REGISTRATIONS: usize = 32;
/// Jobs of a partition that wait for each other.
const MAX_JOBS: usize = 32;
/// Notes that wait for a document, and the bytes of messages among them.
const MAX_NOTES: usize = 2000;
const MAX_POSTED: usize = 64 << 20;

static JITLESS: AtomicBool = AtomicBool::new(false);

/// For a browser that gives pages processes of their own: so do its service workers get
/// one each, by `starter`. To be called before the first page is opened.
pub fn service_workers_apart(client: &Arc<Client>, starter: Starter) {
    lock(&hub(client).state).starter = Some(starter);
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

/// An origin, and the site that its storage is for.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
struct Place {
    origin: String,
    site: String,
}

impl Place {
    /// The site of the page that all of it is in, see `PageSecurity::cache_site`.
    fn top(&self) -> &str {
        self.site.split_once('|').map_or(self.site.as_str(), |(top, _)| top)
    }
}

/// Where a version is in its life.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Phase {
    Installing,
    Installed,
    Activating,
    Activated,
}

impl Phase {
    fn name(self) -> &'static str {
        match self {
            Phase::Installing => "installing",
            Phase::Installed => "installed",
            Phase::Activating => "activating",
            Phase::Activated => "activated",
        }
    }
}

/// A script of a registration, with all that it has imported.
struct Version {
    id: u32,
    url: Url,
    module: bool,
    phase: Phase,
    /// `skipWaiting()`
    skips: bool,
    /// It listens to `fetch`.
    hears: bool,
    space: AddressSpace,
    headers: Vec<(String, String)>,
    /// Until they are on the shelf.
    fresh: Option<Arc<Scripts>>,
    /// Those that a running worker has.
    seen: Weak<Scripts>,
}

struct Registration {
    id: u32,
    scope: String,
    /// `updateViaCache`
    via: String,
    /// The versions that are installing, waiting and active.
    slots: [Option<u32>; 3],
    checked: SystemTime,
    /// `unregister()`: it ends with its last document.
    gone: bool,
    /// A version is being activated.
    moving: bool,
}

impl Registration {
    fn newest(&self) -> Option<u32> {
        self.slots.iter().find_map(|s| *s)
    }
}

/// Notes on the way to a document.
#[derive(Default)]
pub(crate) struct Post {
    notes: Mutex<VecDeque<ServiceNote>>,
    bell: Mutex<Option<Bell>>,
}

impl Post {
    pub(crate) fn send(&self, note: ServiceNote) {
        {
            let mut notes = lock(&self.notes);
            let weight = |n: &ServiceNote| n.parcel.as_ref().map_or(0, Parcel::bytes);
            // One long message always has room.
            let is_full = note.parcel.is_some() && !notes.is_empty() && notes.iter().map(weight).sum::<usize>() + weight(&note) > MAX_POSTED;
            if notes.len() >= MAX_NOTES || is_full {
                return;
            }
            notes.push_back(note);
        }
        let bell = lock(&self.bell).clone();
        if let Some(bell) = bell {
            bell.ring();
        }
    }

    fn tell(&self, what: &str, id: u32, texts: Vec<String>) {
        self.send(ServiceNote::new(what, id, texts));
    }

    /// Who hears when there is something.
    pub(crate) fn listen(&self, bell: Bell) {
        *lock(&self.bell) = Some(bell);
    }

    pub(crate) fn has_news(&self) -> bool {
        !lock(&self.notes).is_empty()
    }

    pub(crate) fn news(&self) -> VecDeque<ServiceNote> {
        std::mem::take(&mut *lock(&self.notes))
    }
}

/// A document that is open, as the hub knows it.
struct Seat {
    id: String,
    url: String,
    framed: bool,
    controller: Option<u32>,
    /// It has asked for `navigator.serviceWorker.ready`.
    wants_ready: bool,
    post: Arc<Post>,
}

/// What there is in a partition.
struct Part {
    shelf: Arc<Shelf>,
    registrations: Vec<Registration>,
    versions: HashMap<u32, Version>,
    seats: Vec<Seat>,
    /// Its own, as there may be another for the place later.
    number: u32,
    /// Jobs that wait or are being done.
    queued: usize,
    group: Option<BroadcastGroup>,
    framing: Option<Arc<Framing>>,
}

#[derive(Default)]
struct State {
    parts: HashMap<Place, Part>,
    /// The shelves that somebody has, also of parts that are gone: there is never a second one
    /// for the same files.
    shelves: HashMap<Place, Weak<Shelf>>,
    running: Vec<Arc<Running>>,
    errands: errands::Errands,
    net: Weak<Client>,
    /// Those that documents share, also some that are ending.
    shared: Vec<Arc<shared::Shared>>,
    /// Who starts a process for a worker, if they run in some.
    starter: Option<Starter>,
    windows: Option<Arc<dyn ServiceWindows>>,
}

/// All service workers of a profile.
#[derive(Default)]
struct Hub {
    state: Mutex<State>,
    /// Something has been activated, or has ended.
    turn: Condvar,
    /// There is an errand.
    call: Condvar,
    due: Arc<Due>,
}

/// Writes down what was changed in a place, when it is dropped. To be made before the hub is
/// locked, so that it is dropped after that is over.
struct Later<'a>(&'a Hub, &'a Place);

impl Drop for Later<'_> {
    fn drop(&mut self) {
        self.0.write_down(self.1);
    }
}

impl Hub {
    /// Writes down what was changed in a place. Not while the hub is locked.
    fn write_down(&self, place: &Place) {
        let due: Vec<Arc<Shelf>> = lock(&self.due).iter().filter(|s| s.place == *place).cloned().collect();
        for shelf in due {
            let written = shelf.settle();
            lock(&self.due).retain(|s| !(Arc::ptr_eq(s, &shelf) && s.is_settled()));
            if written.is_empty() {
                continue;
            }
            let state = &mut *lock(&self.state);
            let Some(part) = state.parts.get_mut(place).filter(|p| Arc::ptr_eq(&p.shelf, &shelf)) else { continue };
            // From now on they are read when they are needed.
            for (id, scripts) in &written {
                if let Some(v) = part.versions.get_mut(id) {
                    v.fresh.take_if(|fresh| Arc::ptr_eq(fresh, scripts));
                }
            }
        }
    }

    fn shelf(&self, place: &Place) -> Option<Arc<Shelf>> {
        lock(&self.state).parts.get(place).map(|p| p.shelf.clone())
    }

    /// Locks the hub, which has the part of a place then, for a document below `framing`: its
    /// workers are third parties where that is one. What is kept is read before that.
    fn open(&self, profile: &Profile, place: &Place, framing: Option<&Arc<Framing>>) -> MutexGuard<'_, State> {
        loop {
            let (shelf, count) = {
                let mut state = lock(&self.state);
                if let Some(part) = state.parts.get_mut(place) {
                    if part.framing.is_none() {
                        part.framing = framing.cloned();
                    }
                    return state;
                }
                let shelf = state.shelf(place, &self.due);
                let count = shelf.count();
                (shelf, count)
            };
            let (registrations, versions) = shelf.load(profile);
            let mut state = lock(&self.state);
            // Another thread may have been faster, or the user has removed the data meanwhile.
            if !state.parts.contains_key(place) && !shelf.is_closed() && shelf.count() == count {
                state.parts.insert(place.clone(), Part::new(shelf, registrations, versions, framing.cloned()));
                return state;
            }
        }
    }

    /// Has the worker of a version run. Its script is read before, if nobody has it.
    fn run(self: &Arc<Self>, place: &Place, version: u32) -> Result<Arc<Running>, String> {
        let shelf = {
            let state = &mut *lock(&self.state);
            let part = state.parts.get(place).ok_or("the user has removed the data of the site")?;
            let found = part.versions.get(&version).ok_or("there is no such worker")?;
            // Held until it runs: the last worker that has it may end just now.
            let held = found.fresh.clone().or_else(|| found.seen.upgrade());
            let shelf = part.shelf.clone();
            if held.is_some() || state.alive(place, version).is_some() {
                return state.run(self, place, version, None);
            }
            shelf
        };
        let scripts = Arc::new(shelf.scripts(version).ok_or("its script is lost")?);
        let state = &mut *lock(&self.state);
        if let Some(v) = state.parts.get_mut(place).and_then(|p| p.versions.get_mut(&version)) {
            v.seen = Arc::downgrade(&scripts);
        }
        state.run(self, place, version, None)
    }
}

/// The hub of a profile. It ends with that, also if nobody opens a page after.
fn hub(client: &Arc<Client>) -> Arc<Hub> {
    let hub = client.profile().companion(Hub::default);
    let mut state = lock(&hub.state);
    if state.net.strong_count() == 0 {
        state.net = Arc::downgrade(client);
    }
    drop(state);
    hub
}

/// A number that nobody else has.
fn fresh_id() -> u32 {
    let bytes = crate::databases::new_key().unwrap_or_default();
    u32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]).max(1)
}

/// Whether a document may have service workers, given what is around it.
fn is_eligible(url: &Url, framing: Option<&Framing>) -> bool {
    matches!(url.scheme(), "http" | "https")
        && is_trustworthy(url)
        && framing.is_none_or(Framing::is_safe)
}

impl Part {
    fn new(shelf: Arc<Shelf>, registrations: Vec<Registration>, versions: Vec<Version>, framing: Option<Arc<Framing>>) -> Part {
        Part {
            shelf,
            registrations,
            versions: versions.into_iter().map(|v| (v.id, v)).collect(),
            seats: Vec::new(),
            number: fresh_id(),
            queued: 0,
            group: None,
            framing,
        }
    }

    /// The registration for a URL: the one with the longest scope.
    fn matching(&self, url: &Url) -> Option<&Registration> {
        let all = self.registrations.iter().filter(|r| !r.gone && r.newest().is_some());
        all.filter(|r| url.as_str().starts_with(&r.scope)).max_by_key(|r| r.scope.len())
    }

    fn registration(&mut self, id: u32) -> Option<&mut Registration> {
        self.registrations.iter_mut().find(|r| r.id == id)
    }

    fn of_version(&self, id: u32) -> Option<&Registration> {
        self.registrations.iter().find(|r| r.slots.contains(&Some(id)))
    }

    /// Whether a document is controlled by a version.
    fn uses(&self, version: u32) -> bool {
        self.seats.iter().any(|s| s.controller == Some(version))
    }

    /// A registration in the words of `prelude_service.js`.
    fn describe(&self, r: &Registration) -> Vec<String> {
        let mut texts = vec![r.id.to_string(), r.scope.clone(), r.via.clone()];
        for slot in r.slots {
            texts.extend(self.about(slot));
        }
        texts
    }

    /// Number, URL and state of a version.
    fn about(&self, id: Option<u32>) -> [String; 3] {
        let version = id.and_then(|id| self.versions.get(&id));
        version.map_or_else(Default::default, |v| [v.id.to_string(), v.url.to_string(), v.phase.name().to_owned()])
    }

    /// Whether nothing would be missed.
    fn is_empty(&self) -> bool {
        self.registrations.is_empty() && self.seats.is_empty() && self.queued == 0
    }

    /// Whether the event of a version that has become the active one is not over.
    fn is_activating(&self, version: Option<u32>) -> bool {
        version.and_then(|v| self.versions.get(&v)).is_some_and(|v| v.phase == Phase::Activating)
    }

    /// A version is of no use any more.
    fn forget(&mut self, version: u32) {
        self.leave_out(version);
        self.shelf.forget(version);
    }

    /// The same for one whose scripts are off the shelf, or have to stay there as
    /// what comes after it could not be written down.
    fn leave_out(&mut self, version: u32) {
        self.versions.remove(&version);
        for seat in &mut self.seats {
            seat.controller.take_if(|c| *c == version);
        }
    }

    /// Tells documents that wait for it that there is an active worker.
    fn tell_ready(&mut self) {
        for i in 0..self.seats.len() {
            let Some(url) = Url::parse(&self.seats[i].url).ok().filter(|_| self.seats[i].wants_ready) else { continue };
            let found = self.matching(&url).filter(|r| r.slots[2].is_some()).map(|r| self.describe(r));
            if let Some(texts) = found {
                self.seats[i].wants_ready = false;
                self.seats[i].post.tell("ready", 0, texts);
            }
        }
    }
}

impl State {
    fn shelf(&mut self, place: &Place, due: &Arc<Due>) -> Arc<Shelf> {
        if let Some(shelf) = self.shelves.get(place).and_then(Weak::upgrade) {
            return shelf;
        }
        self.shelves.retain(|_, shelf| shelf.strong_count() > 0);
        let shelf = Arc::new(Shelf::new(place.clone(), Arc::downgrade(due)));
        self.shelves.insert(place.clone(), Arc::downgrade(&shelf));
        shelf
    }

    /// Tells all documents and workers of a partition what a registration is
    /// now.
    fn broadcast(&self, place: &Place, registration: u32, gone: bool) {
        let Some(part) = self.parts.get(place) else { return };
        let Some(r) = part.registrations.iter().find(|r| r.id == registration) else { return };
        let texts = part.describe(r);
        for seat in &part.seats {
            seat.post.tell("changed", u32::from(gone), texts.clone());
        }
        for running in self.running_at(place).filter(|w| r.slots.contains(&Some(w.version))) {
            running.send(ServiceNote::new("changed", u32::from(gone), texts.clone()));
        }
    }

    /// Those that run for a place. A number of a version means nothing without
    /// that: script may have made it up.
    fn running_at<'a>(&'a self, place: &'a Place) -> impl Iterator<Item = &'a Arc<Running>> {
        self.running.iter().filter(move |w| w.place == *place)
    }

    fn alive(&self, place: &Place, version: u32) -> Option<Arc<Running>> {
        self.running_at(place).find(|w| w.version == version && !w.is_over()).cloned()
    }

    /// Ends the service worker that has had nothing to do for the longest time.
    fn end_idle(&mut self) -> Result<(), String> {
        let idle = self.running.iter().filter(|w| w.is_idle()).min_by_key(|w| w.last_used());
        idle.ok_or("too many service workers run")?.end();
        self.running.retain(|w| !w.is_over());
        Ok(())
    }

    /// For one more worker of either kind.
    fn make_room(&mut self) -> Result<(), String> {
        self.running.retain(|w| !w.is_over());
        if self.running.len() + self.shared.len() >= shared::MAX_TOGETHER { self.end_idle() } else { Ok(()) }
    }

    /// Has the worker of a version run. One that is `new` is given with its
    /// registration, which does not have it yet. Somebody has to have its scripts, see
    /// [`Hub::run`].
    fn run(&mut self, hub: &Arc<Hub>, place: &Place, version: u32, new: Option<u32>) -> Result<Arc<Running>, String> {
        if let Some(running) = self.alive(place, version) {
            return Ok(running);
        }
        self.running.retain(|w| !w.is_over());
        if self.running.len() >= MAX_ALIVE {
            self.end_idle()?;
        }
        self.make_room()?;
        let net = self.net.upgrade().ok_or("the profile is closed")?;
        let part = self.parts.get_mut(place).ok_or("the user has removed the data of the site")?;
        let registration = part.registrations.iter().find(|r| new == Some(r.id) || r.slots.contains(&Some(version)));
        let registration = registration.ok_or("there is no such worker")?;
        let mut about = part.describe(registration);
        about.push(version.to_string());
        let found = part.versions.get_mut(&version).ok_or("there is no such worker")?;
        if new.is_some() {
            about.splice(3..6, [version.to_string(), found.url.to_string(), Phase::Installing.name().to_owned()]);
        }
        let scripts = match found.fresh.clone().or_else(|| found.seen.upgrade()) {
            Some(scripts) => scripts,
            None => return Err("its script is lost".to_owned()),
        };
        found.seen = Arc::downgrade(&scripts);
        let page = PageSecurity::of_service(&found.url, &found.headers, found.space, part.framing.clone());
        let running = Running::start(hub, place, found, new.is_some(), (scripts, about), page, part.group.clone(), &net, self.starter.clone())?;
        self.running.push(running.clone());
        Ok(running)
    }
}

/// A document that may have service workers or shared ones. Dropping it says that it is
/// gone.
pub(crate) struct Guest {
    hub: Arc<Hub>,
    place: Place,
    origin: Origin,
    id: String,
    url: Url,
    framing: Option<Arc<Framing>>,
    post: Arc<Post>,
    /// Whether it may have service workers, and so has a seat.
    serves: bool,
    /// For channels in this process.
    group: Mutex<Option<BroadcastGroup>>,
}

impl std::fmt::Debug for Guest {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Guest").field("url", &self.url.as_str()).finish_non_exhaustive()
    }
}

impl Drop for Guest {
    fn drop(&mut self) {
        let mut state = lock(&self.hub.state);
        self.leave_shared(&state.shared);
        let Some(part) = state.parts.get_mut(&self.place).filter(|_| self.serves) else { return };
        part.seats.retain(|s| s.id != self.id);
        if part.is_empty() {
            let gone = state.parts.remove(&self.place);
            drop(state);
            drop(gone);
            return;
        }
        drop(state);
        self.hub.tend(&self.place);
    }
}

/// Whether script of a document finds service workers. In the process of a page this goes
/// by what the browser has said of what is around it, and the browser has the last word.
pub(crate) fn may_have(page: &PageSecurity) -> bool {
    let (url, framing) = (page.url(), page.framing());
    page.origin().is_origin_of(url) && !page.origin().is_opaque() && is_eligible(url, framing.as_deref())
}

/// Whether a document may have shared workers: one of the web that has the origin of its
/// address.
pub(crate) fn may_share(page: &PageSecurity) -> bool {
    matches!(page.url().scheme(), "http" | "https") && page.origin().is_origin_of(page.url())
}

/// To be called before a document is fetched for a page that stays open.
pub(crate) fn prepare(jitless: bool) {
    // Frames that a page process asks for come without the options of the user, and are no
    // reason to compile after all.
    if jitless {
        JITLESS.store(true, Ordering::Relaxed);
    }
}

/// Makes a document known that has just begun to arrive, and gives it its
/// worker, unless the user has asked for a page without.
pub(crate) fn welcome(client: &Arc<Client>, page: &PageSecurity, bare: bool) {
    // The one of a page asks the browser, which knows them all.
    if is_in_page_process() || !may_share(page) {
        return;
    }
    let serves = may_have(page);
    let framing = page.framing();
    let mut url = page.url().clone();
    url.set_fragment(None);
    let place = Place { origin: page.origin().to_string(), site: page.cache_site() };
    let hub = hub(client);
    let guest = Guest {
        hub: hub.clone(),
        place: place.clone(),
        origin: page.origin().clone(),
        id: crate::databases::new_key().unwrap_or_default().iter().take(16).map(|b| format!("{b:02x}")).collect(),
        framing: framing.clone(),
        url: url.clone(),
        post: Arc::default(),
        serves,
        group: Mutex::default(),
    };
    if !serves {
        return page.set_guest(Arc::new(guest));
    }
    let stale = 'found: {
        let mut state = hub.open(client.profile(), &place, framing.as_ref());
        let Some(part) = state.parts.get_mut(&place) else { break 'found None };
        let found = part.matching(&url).map(|r| (r.id, r.slots[2], r.checked));
        part.seats.push(guest.seat(found.and_then(|(_, active, _)| active).filter(|_| !bare)));
        found.filter(|(.., checked)| checked.elapsed().map_or(true, |age| age > jobs::CHECK_EVERY)).map(|(id, ..)| id)
    };
    page.set_guest(Arc::new(guest));
    // One that was left waiting may take over now.
    hub.tend(&place);
    if let Some(id) = stale {
        hub.look_later(&place, id);
    }
}

/// Removes the workers of a site, in its own pages and as a third party, or all.
/// What is kept of them goes with the databases, after this.
pub(crate) fn clear(profile: &Profile, is_of: &dyn Fn(&str, &str) -> bool) {
    let Some(hub) = profile.known_companion::<Hub>() else { return };
    // Dropped without the lock.
    let mut gone = Vec::new();
    let state = &mut *lock(&hub.state);
    let places: Vec<Place> = state.parts.keys().filter(|place| is_of(&place.origin, &place.site)).cloned().collect();
    gone.extend(places.iter().filter_map(|place| state.parts.remove(place)));
    // Also those that are being read just now.
    state.shelves.retain(|place, shelf| {
        let stays = !is_of(&place.origin, &place.site);
        if let Some(shelf) = shelf.upgrade().filter(|_| !stays) {
            shelf.close();
        }
        stays
    });
    for running in &state.running {
        if is_of(&running.place.origin, &running.place.site) {
            running.end();
        }
    }
    state.shared.iter().filter(|w| is_of(&w.place.origin, &w.place.site)).for_each(|w| w.end());
    state.running.retain(|w| !w.is_over());
    hub.turn.notify_all();
}

type Refusal = (&'static str, String);

impl Guest {
    fn seat(&self, controller: Option<u32>) -> Seat {
        Seat {
            id: self.id.clone(),
            url: self.url.to_string(),
            framed: self.framing.is_some(),
            controller,
            wants_ready: false,
            post: self.post.clone(),
        }
    }

    /// Who hears when there is something for the document. `group` is for channels in
    /// this process.
    pub fn listen(&self, bell: Bell, group: Option<BroadcastGroup>) {
        self.post.listen(bell);
        let Some(group) = group else { return };
        let old = lock(&self.group).replace(group.clone());
        drop(old);
        let old = lock(&self.hub.state).parts.get_mut(&self.place).and_then(|part| part.group.replace(group));
        // Without the lock.
        drop(old);
    }

    pub fn has_news(&self) -> bool {
        self.post.has_news()
    }

    pub fn news(&self) -> VecDeque<ServiceNote> {
        self.post.news()
    }

    /// What waits for the document. Having this does not keep the guest.
    pub fn post(&self) -> Arc<Post> {
        self.post.clone()
    }

    /// What script of the document wants. `page` is what it may do now.
    pub fn told(&self, note: ServiceNote, page: &PageSecurity) -> Result<String, String> {
        self.told_with(note, page, None)
    }

    pub(crate) fn told_with(
        &self,
        mut note: ServiceNote,
        page: &PageSecurity,
        transfer: Option<lean_js::ServiceTransfer<'_>>,
    ) -> Result<String, String> {
        if note.what == "shared-connect" {
            if let Some(transfer) = transfer {
                note.parcel = Some(transfer.accept());
            }
            self.share(note, page);
            return Ok(String::new());
        }
        if !self.serves {
            return Err("there are no service workers here".into());
        }
        let ServiceNote { what, id, texts, parcel, .. } = note;
        let text = |i: usize| texts.get(i).map_or("", String::as_str);
        // Dropped after the lock.
        let net = lock(&self.hub.state).net.upgrade().ok_or("the browser is closing")?;
        // The user may have removed all there was.
        let mut state = self.hub.open(net.profile(), &self.place, self.framing.as_ref());
        let part = state.parts.get_mut(&self.place).ok_or("the browser is closing")?;
        if !part.seats.iter().any(|s| s.id == self.id) {
            part.seats.push(self.seat(None));
        }
        let url_of = |text: &str| Url::parse(text).ok().filter(|u| self.origin.is_origin_of(u));
        match what.as_str() {
            "show" => {
                let registration = text(0).parse().ok();
                drop(state);
                let shown = self.framing.is_none()
                    && self.hub.show(
                        &self.place,
                        registration,
                        texts.get(1..).unwrap_or_default(),
                    );
                if shown {
                    self.post.tell("done", id, Vec::new());
                } else {
                    self.post.tell(
                        "fail",
                        id,
                        vec!["TypeError".into(), "notification denied".into()],
                    );
                }
            }
            "controller" => {
                let controller = part.seats.iter().find(|s| s.id == self.id).and_then(|s| s.controller);
                return Ok(controller.filter(|c| part.versions.contains_key(c)).map(|c| part.about(Some(c)).join("\n")).unwrap_or_default());
            }
            "ready" => {
                part.seats.iter_mut().filter(|s| s.id == self.id).for_each(|s| s.wants_ready = true);
                part.tell_ready();
            }
            "get" => match url_of(text(0)) {
                Some(url) => {
                    let texts = part.matching(&url).map(|r| part.describe(r)).unwrap_or_default();
                    self.post.tell("done", id, texts);
                }
                None => self.post.tell("fail", id, vec!["SecurityError".into(), "the URL has another origin".into()]),
            },
            "list" => {
                let all = part.registrations.iter().filter(|r| !r.gone && r.newest().is_some());
                self.post.tell("done", id, all.flat_map(|r| part.describe(r)).collect());
            }
            "register" => {
                drop(state);
                if let Err((name, why)) = self.register(id, &texts, page) {
                    self.post.tell("fail", id, vec![name.into(), why]);
                }
            }
            "update" | "unregister" => {
                drop(state);
                self.hub.wish(&self.place, &what, text(0), id, jobs::Whom::Page(self.post.clone()));
            }
            "post" => {
                // In this order, so that a message without a worker is dropped after the lock.
                let parcel = parcel.or_else(|| transfer.map(lean_js::ServiceTransfer::accept));
                let Ok(version) = text(0).parse() else { return Ok(String::new()) };
                let Some(parcel) = parcel else { return Ok(String::new()) };
                let from = part.seats.iter().find(|s| s.id == self.id).map(client_texts).unwrap_or_default();
                // One that is redundant may still run.
                let running = state.alive(&self.place, version);
                drop(state);
                let running = running.map_or_else(|| self.hub.run(&self.place, version), Ok);
                let note = ServiceNote { parcel: Some(parcel), ..ServiceNote::new("message", 0, from) };
                match running {
                    Ok(running) => {
                        running.begin(note, false);
                    }
                    Err(why) => page.warn(format!("a message to a service worker is lost: {why}")),
                }
            }
            "drop" => {
                let shelf = part.shelf.clone();
                drop(state);
                shelf.unveil(&texts);
            }
            _ => return Err("this is not for a page".into()),
        }
        Ok(String::new())
    }
}

/// A document as a `Client`.
fn client_texts(seat: &Seat) -> Vec<String> {
    let kind = if seat.framed { "nested" } else { "top-level" };
    vec![seat.id.clone(), seat.url.clone(), kind.to_owned(), "1".to_owned()]
}

impl Hub {
    /// What a worker wants that has to do with documents or its registration.
    fn told_by(self: &Arc<Self>, running: &Arc<Running>, what: &str, id: u32, texts: &[String], parcel: Option<Parcel>) {
        let first = texts.first().map_or("", String::as_str);
        let done = |texts: Vec<String>| running.send(ServiceNote::new("done", id, texts));
        let fail = |name: &str, why: &str| running.send(ServiceNote::new("fail", id, vec![name.to_owned(), why.to_owned()]));
        let (place, version) = (&running.place, running.version);
        let mut state = lock(&self.state);
        let Some(part) = state.parts.get_mut(place) else {
            return fail("InvalidStateError", "the registration is gone");
        };
        match what {
            "focus" | "navigate" | "open" | "show" => {
                drop(state);
                self.window_request(running, what, id, texts);
            }
            "skip" => {
                if let Some(v) = part.versions.get_mut(&version) {
                    v.skips = true;
                }
                drop(state);
                done(Vec::new());
                self.tend(place);
            }
            "claim" => {
                let Some(own) = part.of_version(version).filter(|r| r.slots[2] == Some(version)).map(|r| r.id) else {
                    return fail("InvalidStateError", "only the active worker can claim documents");
                };
                let about = part.about(Some(version)).to_vec();
                for i in 0..part.seats.len() {
                    let Ok(url) = Url::parse(&part.seats[i].url) else { continue };
                    if part.seats[i].controller != Some(version) && part.matching(&url).is_some_and(|r| r.id == own) {
                        part.seats[i].controller = Some(version);
                        part.seats[i].post.tell("controller", 0, about.clone());
                    }
                }
                drop(state);
                done(Vec::new());
                // Another registration may have lost its last document.
                self.tend(place);
            }
            "clients" => {
                let all = part.seats.iter().filter(|s| first == "1" || s.controller == Some(version));
                let texts = all.flat_map(client_texts).collect();
                drop(state);
                done(texts);
            }
            "client" => {
                let texts = part.seats.iter().find(|s| s.id == first).map(client_texts).unwrap_or_default();
                drop(state);
                done(texts);
            }
            "post" => {
                let from = part.about(Some(version)).to_vec();
                let post = part.seats.iter().find(|s| s.id == first).map(|s| s.post.clone());
                let other = first.parse().ok().and_then(|v| state.alive(place, v));
                // Its ports may close if there is no room for it.
                drop(state);
                if let Some(post) = post {
                    post.send(ServiceNote { parcel, ..ServiceNote::new("message", 0, from) });
                } else if let Some(other) = other {
                    // `registration.active.postMessage()` of a worker itself.
                    other.begin(ServiceNote { parcel, ..ServiceNote::new("message", 0, Vec::new()) }, false);
                }
            }
            "drop" => {
                let shelf = part.shelf.clone();
                drop(state);
                shelf.unveil(texts);
            }
            "update" | "unregister" => {
                drop(state);
                self.wish(place, what, first, id, jobs::Whom::Worker(running.clone()));
            }
            _ => {}
        }
    }
}

#[cfg(test)]
mod tests;
