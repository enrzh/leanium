//! The extensions of a profile: which there are, whether they are on, and their files for pages.
//!
//! The list is the file `extensions` of the profile. An extension is a folder that the user has
//! chosen, or a `.zip` or `.crx` file of which the profile keeps a copy. Nothing is fetched by itself:
//! only what the user names comes from the store, see [`super::market`].

use std::collections::{BTreeMap, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{mpsc, Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use lean_net::{Challenge, OwnAnswer, Profile, ProfileMode};
use lean_shell::blocker::Sight;
use lean_shell::session::World;
use lean_update::package;

use super::host::LoginAsk;
use super::installed::{allowed_in, is_id, joined, owner, Extension, ZONE};
use super::json::Json;
use super::manifest::{ContentScript, Manifest, Place};
use super::pattern::Pattern;
use crate::pages::escape;
use crate::settings::FORM;

/// The name of the list in the profile.
const LIST: &str = "extensions";
const MAX_LIST: usize = 1 << 20;
/// Longest file with what an extension has stored.
const MAX_STORED: usize = 160 << 20;
/// Requests that wait to be told. The first ones go.
const MAX_SEEN: usize = 2000;
/// Requests that wait for a name and a password.
const MAX_LOGINS: usize = 100;
/// Most extensions.
const MOST: usize = 50;
/// The folder in the profile for the copies.
const COPIES: &str = "extensions";
const NO_ID: &str = "No name could be made for the extension";
/// Longest picture in the settings.
const MAX_ICON: usize = 100 << 10;

#[derive(Default)]
struct Inner {
    /// Preserve the unreadable list before replacing it.
    unreadable: bool,
    all: Vec<Arc<Extension>>,
    /// Those that cannot be read now: the line of the list, and why.
    broken: Vec<(Json, String)>,
    /// Where a page with something of an extension is, by its number.
    pages: BTreeMap<u64, String>,
    /// Scripts that extensions have added since they run, in private windows or the others.
    added: BTreeMap<(String, bool), Arc<Vec<ContentScript>>>,
}

type Write = Box<dyn FnOnce() + Send>;

/// See the module.
#[derive(Default)]
pub struct Extensions {
    inner: Mutex<Inner>,
    writer: std::sync::OnceLock<Option<mpsc::SyncSender<Write>>>,
    // Also serialize direct callers of add and change with the worker.
    editing: Mutex<()>,
    /// Changes with the list.
    version: AtomicU64,
    /// How many are on.
    on: AtomicU64,
    /// Requests that nobody has been told of yet, in ordinary windows and in private ones.
    seen: Mutex<[VecDeque<Sight>; 2]>,
    /// The same for servers that want a name and a password.
    logins: Mutex<[Vec<LoginAsk>; 2]>,
    languages: Vec<String>,
}

/// Has a page in the list as long as it is there.
pub struct Noted(Arc<Extensions>, u64);

impl Drop for Noted {
    fn drop(&mut self) {
        self.0.lock().pages.remove(&self.1);
    }
}

fn is_on(e: &Extension, private: bool) -> bool {
    e.on && (e.private || !private)
}

/// A name that no page can guess.
fn random_id() -> Option<String> {
    let mut bytes = [0; 16];
    std::io::Read::read_exact(&mut std::fs::File::open("/dev/urandom").ok()?, &mut bytes).ok()?;
    Some(bytes.iter().flat_map(|b| [b >> 4, b & 15]).map(|n| char::from(b'a' + n)).collect())
}

/// Deletes a folder that this has made, and nothing else.
fn remove_copy(profile: &Profile, dir: &Path) {
    if profile.mode() != ProfileMode::ReadWrite {
        return;
    }
    let ours = profile.path().and_then(|p| p.join(COPIES).canonicalize().ok());
    if ours.is_some_and(|ours| dir.parent() == Some(&ours)) {
        let _ = std::fs::remove_dir_all(dir);
    }
}

impl Extensions {
    /// What the profile has.
    pub fn load(profile: &Profile, languages: &[String]) -> Extensions {
        let list = profile.read_own(LIST, MAX_LIST).and_then(|b| Json::parse(&String::from_utf8(b).ok()?));
        let unreadable = !matches!(list, Some(Json::List(_))) && profile.has_own(LIST);
        let mut inner = Inner { unreadable, ..Inner::default() };
        for line in list.iter().flat_map(Json::items).take(MOST) {
            let of = |name: &str| line.get(name).and_then(Json::text).unwrap_or_default();
            let is = |name: &str| line.get(name).is_some_and(Json::is_true);
            if !is_id(of("id")) {
                continue;
            }
            match Extension::read(of("id").to_owned(), Path::new(of("dir")), languages) {
                Ok(e) => {
                    let sites = line.get("sites").filter(|s| matches!(s, Json::List(_))).map(|_| line.texts("sites"));
                    let rights = line.get("rights").filter(|r| matches!(r, Json::List(_))).map(|_| line.texts("rights"));
                    let mut e = e;
                    e.set_granted(&line.texts("granted"));
                    let mut e = Extension { copied: is("copied"), shop: is("shop"), private: is("private"), sites, allowed: allowed_in(line.texts("allowed"), rights), ..e };
                    // A new version in the folder that wants more has to be allowed again.
                    e.on = is("on") && e.is_as_allowed();
                    inner.all.push(Arc::new(e));
                }
                Err(why) => inner.broken.push((line.clone(), why)),
            }
        }
        let out = Extensions { languages: languages.to_vec(), inner: Mutex::new(inner), ..Extensions::default() };
        out.changed(&out.lock());
        out
    }

    fn lock(&self) -> MutexGuard<'_, Inner> {
        self.inner.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn changed(&self, inner: &Inner) {
        let on = inner.all.iter().filter(|e| e.on).count();
        self.on.store(on as u64, Ordering::Release);
        self.version.fetch_add(1, Ordering::AcqRel);
    }

    /// Whether any is on. Looks at one number, as it is asked for every page.
    pub fn is_used(&self) -> bool {
        self.on.load(Ordering::Acquire) > 0
    }

    /// Another number after each change.
    pub fn version(&self) -> u64 {
        self.version.load(Ordering::Acquire)
    }

    /// Those that are on, in private windows or the others.
    pub fn in_use(&self, private: bool) -> Vec<Arc<Extension>> {
        self.lock().all.iter().filter(|e| is_on(e, private)).cloned().collect()
    }

    fn find(&self, id: &str, private: bool) -> Option<Arc<Extension>> {
        self.lock().all.iter().find(|e| e.id == id && is_on(e, private)).cloned()
    }

    // ----- for pages -----

    /// The answer to a request, if it is for a host of extensions. It never gets to the network.
    pub fn answer(&self, url: &str, private: bool) -> Option<OwnAnswer> {
        let host = url.strip_prefix("https://").or_else(|| url.strip_prefix("http://"))?;
        let host = host.split(['/', '?', '#']).next()?;
        if !host.split(':').next()?.ends_with(ZONE) {
            return None;
        }
        let found = owner(url).and_then(|id| self.find(id, private)).and_then(|e| {
            let path = url.splitn(4, '/').nth(3).unwrap_or_default();
            e.answer(&format!("/{}", path.split(['?', '#']).next()?))
        });
        Some(found.map(|(kind, body, policy)| (kind.to_owned(), body, policy)))
    }

    /// Whether pages of an extension, given their origin, may read what is at an address of the web
    /// without asking its server: the user has allowed that site.
    pub fn reaches(&self, origin: &str, url: &str, private: bool) -> bool {
        self.is_used() && owner(url).is_none() && owner(origin).and_then(|id| self.find(id, private)).is_some_and(|e| e.may_see(url))
    }

    /// Whether a page with this origin may have the file of an extension at this address.
    pub fn lends(&self, origin: &str, url: &str, private: bool) -> bool {
        self.is_used() && owner(url).and_then(|id| self.find(id, private)).is_some_and(|e| e.lends(origin, url))
    }

    /// What a page at this address gets of the extensions. Reads their files, so this is for the
    /// thread of the page. It is noted under its number until the second value is dropped.
    pub fn world(self: &Arc<Self>, page: u64, url: &str, private: bool) -> Option<(World, Noted)> {
        if !self.is_used() {
            return None;
        }
        let world = match owner(url) {
            Some(id) => {
                let url = url.split(['?', '#']).next()?;
                World { own: true, text: self.find(id, private).filter(|e| !e.is_boxed(url))?.for_own(url, private) }
            }
            None => World { own: false, text: self.scripts_for(url, private, Place::Page)? },
        };
        self.lock().pages.insert(page, url.to_owned());
        Some((world, Noted(self.clone(), page)))
    }

    /// What the document of a frame gets, and whether it is a page of an extension. `inline`: the
    /// one at the address has made it.
    pub fn world_in_frame(&self, url: &str, inline: bool, private: bool) -> Option<(bool, String)> {
        if !self.is_used() {
            return None;
        }
        match owner(url) {
            // Such a one can reach into the page of the extension that has made it.
            Some(_) if inline => None,
            Some(id) => {
                let url = url.split(['?', '#']).next()?;
                Some((true, self.find(id, private).filter(|e| !e.is_boxed(url))?.for_own(url, private)))
            }
            None => Some((false, self.scripts_for(url, private, if inline { Place::Made } else { Place::Frame })?)),
        }
    }

    fn scripts_for(&self, url: &str, private: bool, place: Place) -> Option<String> {
        let all = self.in_use(private).into_iter().filter(|e| e.is_at(url, place));
        let of = |e: Arc<Extension>| {
            let added = self.lock().added.get(&(e.id.clone(), private)).cloned().unwrap_or_default();
            (e.manifest.name.clone(), move |room| e.for_page(url, private, place, &added, room))
        };
        let (text, left_out) = joined(all.map(of));
        for name in left_out {
            eprintln!("leanium: the scripts of the extension {name} are too long for a page");
        }
        text
    }

    /// An extension has these scripts for pages from now on, besides those of its manifest.
    pub fn set_added(&self, id: &str, private: bool, scripts: Vec<ContentScript>) {
        let mut inner = self.lock();
        let key = (id.to_owned(), private);
        if scripts.is_empty() {
            inner.added.remove(&key);
        } else if inner.all.iter().any(|e| e.id == id && is_on(e, private)) {
            inner.added.insert(key, Arc::new(scripts));
        }
    }

    /// A page has asked for something. True if whoever looks at that has to be woken.
    pub fn saw(&self, sight: Sight, private: bool) -> bool {
        let mut all = self.seen.lock().unwrap_or_else(PoisonError::into_inner);
        let all = &mut all[usize::from(private)];
        if all.len() >= MAX_SEEN {
            all.pop_front();
        }
        all.push_back(sight);
        all.len() == 1
    }

    /// What was seen since the last time.
    pub fn take_seen(&self, private: bool) -> VecDeque<Sight> {
        std::mem::take(&mut self.seen.lock().unwrap_or_else(PoisonError::into_inner)[usize::from(private)])
    }

    /// The name and the password that an extension knows for a server. The thread of the request
    /// waits here; `wake` has the one of the windows look for the question.
    pub fn login(&self, asked: &Challenge, private: bool, wait: Duration, over: &dyn Fn() -> bool, wake: &dyn Fn()) -> Option<(String, String)> {
        if !self.in_use(private).iter().any(|e| e.answers_logins(&asked.url, &asked.request.by)) {
            return None;
        }
        let (reply, came) = mpsc::channel();
        {
            let mut all = self.logins.lock().unwrap_or_else(PoisonError::into_inner);
            let all = &mut all[usize::from(private)];
            if all.len() >= MAX_LOGINS {
                return None;
            }
            all.push(LoginAsk { challenge: asked.clone(), reply });
        }
        wake();
        let until = Instant::now() + wait;
        loop {
            let left = until.saturating_duration_since(Instant::now());
            match came.recv_timeout(left.min(Duration::from_millis(100))) {
                Ok(answer) => return Some(answer),
                Err(mpsc::RecvTimeoutError::Timeout) if !left.is_zero() && !over() => {}
                Err(_) => return None,
            }
        }
    }

    /// Those that have been asked since the last time.
    pub fn take_logins(&self, private: bool) -> Vec<LoginAsk> {
        std::mem::take(&mut self.logins.lock().unwrap_or_else(PoisonError::into_inner)[usize::from(private)])
    }

    /// Where that page is, as the browser has loaded it.
    pub fn address_of(&self, page: u64) -> Option<String> {
        self.lock().pages.get(&page).cloned()
    }

    // ----- changes -----

    /// One bounded queue per profile, shared by ordinary and private windows.
    pub(crate) fn enqueue(&self, write: impl FnOnce() + Send + 'static) -> bool {
        let writer = self.writer.get_or_init(|| {
            let (send, receive) = mpsc::sync_channel::<Write>(32);
            let work = move || {
                for write in receive {
                    write();
                }
            };
            std::thread::Builder::new().name("extension list".into()).spawn(lean_sys::same_job(work)).ok()?;
            Some(send)
        });
        writer.as_ref().is_some_and(|w| w.try_send(Box::new(write)).is_ok())
    }

    // Only the list goes to disk. Pages and registered scripts can change during I/O.
    fn snapshot(&self) -> Inner {
        let inner = self.lock();
        Inner { all: inner.all.clone(), broken: inner.broken.clone(), unreadable: inner.unreadable, ..Inner::default() }
    }

    fn publish(&self, mut next: Inner, profile: &Profile, removed: Option<&str>) -> Result<(), String> {
        Self::save(&mut next, profile)?;
        let mut inner = self.lock();
        std::mem::swap(&mut inner.all, &mut next.all);
        std::mem::swap(&mut inner.broken, &mut next.broken);
        inner.unreadable = next.unreadable;
        if let Some(id) = removed {
            inner.added.retain(|(x, _), _| x != id);
        }
        self.changed(&inner);
        Ok(())
    }

    fn save(inner: &mut Inner, profile: &Profile) -> Result<(), String> {
        match profile.mode() {
            ProfileMode::Ephemeral => return Ok(()),
            ProfileMode::ReadOnly => return Err("The profile is read-only".into()),
            ProfileMode::ReadWrite => {}
        }
        let text = |t: &str| Json::Text(t.to_owned());
        let list = |all: &[String]| Json::List(all.iter().map(|t| text(t)).collect());
        let lines = inner.all.iter().map(|e| {
            let (sites, rights): (Vec<_>, Vec<_>) = e.allowed.iter().cloned().partition(|a| Pattern::parse(a).is_some());
            Json::Object(vec![
                ("id".into(), text(&e.id)),
                ("dir".into(), text(&e.dir.to_string_lossy())),
                ("copied".into(), Json::Bool(e.copied)),
                ("shop".into(), Json::Bool(e.shop)),
                ("on".into(), Json::Bool(e.on)),
                ("private".into(), Json::Bool(e.private)),
                ("sites".into(), e.sites.as_deref().map_or(Json::Null, list)),
                ("allowed".into(), list(&sites)),
                ("rights".into(), list(&rights)),
                ("granted".into(), list(&e.granted)),
            ])
        });
        let lines = lines.chain(inner.broken.iter().map(|b| b.0.clone())).collect();
        let bytes = Json::List(lines).write();
        if bytes.len() > MAX_LIST {
            return Err("The extension list is too large".into());
        }
        if inner.unreadable {
            profile.set_aside_own(LIST).map_err(|e| e.to_string())?;
            inner.unreadable = false;
        }
        profile.write_own_through(LIST, bytes.as_bytes()).map_err(|e| e.to_string())
    }

    /// Adds what the user has chosen: a folder, or a file that is unpacked into the profile. It is
    /// off until it is allowed.
    ///
    /// # Errors
    ///
    /// Says to the user why it cannot be used.
    pub fn add(&self, profile: &Profile, path: &Path) -> Result<String, String> {
        if profile.mode() == ProfileMode::ReadOnly {
            return Err("The profile is read-only".into());
        }
        if path.is_dir() {
            return self.install(profile, path, None, false, false);
        }
        let length = std::fs::metadata(path).map_err(|e| e.to_string())?.len();
        if length > package::MAX_PACKED {
            return Err("The file is too large for an extension".into());
        }
        self.add_packed(profile, &std::fs::read(path).map_err(|e| e.to_string())?, None)
    }

    /// The same for the bytes of such a file. One that was fetched as the extension `meant` has to
    /// be signed as that.
    ///
    /// # Errors
    ///
    /// Says to the user why it cannot be used.
    pub(crate) fn add_packed(&self, profile: &Profile, bytes: &[u8], meant: Option<&str>) -> Result<String, String> {
        if profile.mode() == ProfileMode::ReadOnly {
            return Err("The profile is read-only".into());
        }
        let copies = profile.path().ok_or("This window keeps no extensions")?.join(COPIES);
        let dir: PathBuf = copies.join(random_id().ok_or(NO_ID)?);
        std::fs::create_dir_all(&copies).and_then(|_| std::fs::create_dir(&dir)).map_err(|e| e.to_string())?;
        let dir = dir.canonicalize().map_err(|e| e.to_string())?;
        let added = package::unpack(bytes, &dir).map_err(|e| format!("The file cannot be used: {e}")).and_then(|id| {
            if meant.is_some() && id.as_deref() != meant {
                return Err("Not added: what came is not signed as this extension".into());
            }
            self.install(profile, &dir, id, true, meant.is_some())
        });
        added.inspect_err(|_| remove_copy(profile, &dir))
    }

    /// Whether there is one with this name, on or off.
    pub(crate) fn has(&self, id: &str) -> bool {
        let inner = self.lock();
        inner.all.iter().any(|e| e.id == id) || inner.broken.iter().any(|b| b.0.get("id").and_then(Json::text) == Some(id))
    }

    fn install(&self, profile: &Profile, dir: &Path, id: Option<String>, copied: bool, shop: bool) -> Result<String, String> {
        let install = || {
            // Only unpack can establish a publisher ID. A manifest key is public.
            let id = id.or_else(random_id).filter(|id| is_id(id)).ok_or(NO_ID)?;
            let mut e = Extension::read(id, dir, &self.languages)?;
            let _editing = self.editing.lock().unwrap_or_else(PoisonError::into_inner);
            let mut inner = self.snapshot();
            if inner.all.len() + inner.broken.len() >= MOST {
                return Err("There are too many extensions".into());
            }
            if inner.all.iter().any(|o| o.id == e.id || o.dir == e.dir)
                || inner.broken.iter().any(|b| b.0.get("id").and_then(Json::text) == Some(e.id.as_str())) {
                return Err(self.tr("This extension is already installed", "Diese Erweiterung ist schon installiert").to_owned());
            }
            (e.copied, e.shop) = (copied, shop);
            let name = e.manifest.name.clone();
            inner.all.push(Arc::new(e));
            self.publish(inner, profile, None)?;
            Ok(name)
        };
        let name = install().map_err(|why: String| format!("{}: {why}", self.tr("Not added", "Nicht hinzugefügt")))?;
        Ok(format!("{name} {}", self.tr("is there, and off. Allow it below to turn it on", "ist da, aber aus. Unten erlauben, um sie einzuschalten")))
    }

    /// The words for the user, who reads German or English.
    fn tr(&self, en: &'static str, de: &'static str) -> &'static str {
        let german = self.languages.first().and_then(|l| l.split('-').next()).is_some_and(|l| l.eq_ignore_ascii_case("de"));
        if german { de } else { en }
    }

    /// Takes a form of `about:settings`: what to do, for which one, and more words. `None` if there
    /// is no such one, else what to say.
    pub fn change(&self, profile: &Profile, what: &str, id: &str, more: &str) -> Option<String> {
        let _editing = self.editing.lock().unwrap_or_else(PoisonError::into_inner);
        let mut inner = self.snapshot();
        if what == "remove" {
            let gone = inner.all.iter().position(|e| e.id == id).map(|at| inner.all.remove(at));
            let is_it = |b: &(Json, String)| b.0.get("id").and_then(Json::text) == Some(id);
            let broken = inner.broken.iter().any(is_it);
            inner.broken.retain(|b| !is_it(b));
            if gone.is_none() && !broken {
                return None;
            }
            if let Err(why) = self.publish(inner, profile, Some(id)) {
                return Some(format!("Not removed: {why}"));
            }
            if let Some(e) = gone.filter(|e| e.copied) {
                remove_copy(profile, &e.dir);
            }
            if profile.mode() == ProfileMode::ReadWrite {
                if let Err(why) = profile.remove_own(id) {
                    return Some(format!("Extension removed but storage could not be deleted: {why}"));
                }
            }
            return Some(self.tr("Extension removed, with what it had stored", "Erweiterung und ihre Daten entfernt").into());
        }
        let e = Arc::make_mut(inner.all.iter_mut().find(|e| e.id == id)?);
        let name = e.manifest.name.clone();
        let says = match what {
            // `more` is what the user has read there; it may be another one by now.
            "allow" if !more.is_empty() && more != seen(e) => {
                return Some(self.tr("Not turned on: it wants something else by now. Please look again", "Nicht eingeschaltet: Sie will inzwischen etwas anderes. Bitte noch einmal ansehen").into());
            }
            "allow" => {
                (e.on, e.allowed) = (true, e.wants());
                format!("{name} {}", self.tr("is on. Pages that are open get it when they are loaded again", "ist an. Offene Seiten bekommen sie beim nächsten Laden"))
            }
            "forget" => {
                e.set_granted(&[]);
                format!("{name} {}", self.tr("has only what it wanted from the start", "darf nur noch, was sie anfangs wollte"))
            }
            "off" => {
                e.on = false;
                format!("{name} {}", self.tr("is off", "ist aus"))
            }
            "private" => {
                e.private = !e.private;
                let now = if e.private { self.tr("is on in private windows", "ist in privaten Fenstern an") } else { self.tr("is off in private windows", "ist in privaten Fenstern aus") };
                format!("{name} {now}")
            }
            "sites" => {
                let clean = |s: &str| {
                    let s = s.trim().trim_start_matches("https://").trim_start_matches("http://");
                    s.split(['/', ':']).next().unwrap_or_default().trim_start_matches("*.").to_ascii_lowercase()
                };
                let sites: Vec<String> = more.split([' ', ',']).map(clean).filter(|s| !s.is_empty() && s.len() < 254).take(200).collect();
                e.sites = (!sites.is_empty()).then_some(sites);
                let sites = e.sites.as_ref().map_or_else(|| self.tr("all sites that it wants", "allen gewünschten Websites").to_owned(), |s| s.join(", "));
                format!("{name} {} {sites}", self.tr("is on", "ist aktiv auf"))
            }
            _ => return None,
        };
        if let Err(why) = self.publish(inner, profile, None) {
            return Some(format!("Not changed: {why}"));
        }
        Some(says)
    }

    /// Apply a delta to the latest saved rights so queued edits cannot undo one another.
    pub(crate) fn edit_rights(&self, profile: &Profile, id: &str, rights: &[String], grant: bool) -> Result<(), String> {
        let _editing = self.editing.lock().unwrap_or_else(PoisonError::into_inner);
        let mut inner = self.snapshot();
        let e = inner.all.iter_mut().find(|e| e.on && e.id == id).ok_or("the extension is off")?;
        let e = Arc::make_mut(e);
        let mut all = e.granted.clone();
        if grant {
            for right in rights {
                if !all.contains(right) {
                    all.push(right.clone());
                }
            }
        } else {
            all.retain(|r| !rights.contains(r));
        }
        e.set_granted(&all);
        if e.granted != all {
            return Err("the requested permissions cannot be granted".into());
        }
        self.publish(inner, profile, None)
    }

    /// What an extension has stored: nothing that can be read if there is something else.
    pub fn stored(profile: &Profile, id: &str) -> Option<String> {
        let text = profile.read_own(id, MAX_STORED).and_then(|t| String::from_utf8(t).ok());
        text.or_else(|| profile.has_own(id).then(String::new))
    }

    /// The part of `about:settings`.
    pub fn section(&self) -> String {
        self.section_in(false)
    }

    /// The settings panel in the window's language: how to add one, and a card for each.
    pub(crate) fn section_in(&self, german: bool) -> String {
        let tr = |en, de| if german { de } else { en };
        let mut out = format!(
            "<h2>{}</h2><div id=ext-drop><form method=get action=\"{FORM}\" class=ext-store><input type=hidden name=extension value=store><input type=hidden name=extension-id value=new>\
             <label for=ext-from><b>{}</b></label><span class=ext-row><input id=ext-from name=extension-from autocomplete=off placeholder=\"{}\"><button class=primary>{}</button></span></form>\
             <div class=ext-local><span>{}</span><span class=actions>{}{}</span></div></div><p><small>{}</small></p>",
            tr("Extensions", "Erweiterungen"),
            tr("Chrome Web Store address or extension ID", "Adresse im Chrome Web Store oder ID der Erweiterung"),
            "https://chromewebstore.google.com/detail/\u{2026}",
            tr("Get extension", "Erweiterung laden"),
            tr("Or drop a folder, .zip or .crx file here", "Oder einen Ordner, eine .zip- oder .crx-Datei hierher ziehen"),
            button("folder", "new", "", tr("Choose a folder", "Ordner auswählen")),
            button("file", "new", "", tr("Choose a file", "Datei auswählen")),
            tr("A new extension stays off until you have seen what it may do and allowed it. Some features may be unavailable.",
               "Eine neue Erweiterung bleibt aus, bis du gesehen hast, was sie darf, und es erlaubst. Einige Funktionen sind noch nicht verfügbar.")
        );
        let (all, broken) = {
            let inner = self.lock();
            (inner.all.clone(), inner.broken.clone())
        };
        if all.is_empty() && broken.is_empty() {
            out.push_str(&format!("<p class=none>{}</p>", tr("No extensions installed.", "Keine Erweiterungen installiert.")));
        }
        // What waits for an answer comes first.
        let (asks, others): (Vec<_>, Vec<_>) = all.iter().partition(|e| asks(e));
        for e in asks.into_iter().chain(others) {
            out.push_str(&card(e, german));
        }
        for (line, why) in &broken {
            let of = |name: &str| line.get(name).and_then(Json::text).unwrap_or_default();
            out.push_str(&format!(
                "<article class=ext><div class=ext-head><span class=ext-icon aria-hidden=true>!</span><div class=ext-name><h3>{}</h3><p><small>{}<br>{}</small></p></div><div class=actions>{}</div></div></article>",
                tr("This extension cannot be used", "Diese Erweiterung ist nicht verwendbar"),
                escape(of("dir")), escape(why), button("remove", of("id"), "danger", tr("Remove", "Entfernen"))
            ));
        }
        out
    }
}

/// Whether the user has to say first what it may do: it is new, or wants more than it did.
fn asks(e: &Extension) -> bool {
    !e.on && !e.is_as_allowed() || !e.on && e.allowed.is_empty()
}

/// What the user reads of one before they allow it, as a word for the form.
fn seen(e: &Extension) -> String {
    use std::hash::{DefaultHasher, Hash, Hasher};
    let mut all = DefaultHasher::new();
    (e.wants(), &e.dir, &e.granted).hash(&mut all);
    format!("{:016x}", all.finish())
}

/// The button that turns one on.
fn allow(e: &Extension, label: &str) -> String {
    button("allow", &e.id, "primary", label).replacen("<button", &format!("<input type=hidden name=extension-seen value={}><button", seen(e)), 1)
}

fn button(what: &str, id: &str, class: &str, label: &str) -> String {
    let class = if class.is_empty() { String::new() } else { format!(" class={class}") };
    format!("<form method=get action=\"{FORM}\"><input type=hidden name=extension value={what}><input type=hidden name=extension-id value={}><button{class}>{label}</button></form>", escape(id))
}

/// Its picture, or the first letter of its name.
fn icon(e: &Extension) -> String {
    use base64::Engine;
    let m = &e.manifest.whole;
    let all = [m.get("icons"), m.get("action").and_then(|a| a.get("default_icon"))];
    let found = all.into_iter().flatten().filter_map(super::host::picture_of).find_map(|name| {
        let (kind, bytes, _) = e.answer(&format!("/{name}"))?;
        (kind.starts_with("image/") && bytes.len() <= MAX_ICON).then(|| format!("data:{kind};base64,{}", base64::engine::general_purpose::STANDARD.encode(bytes)))
    });
    match found {
        Some(url) => format!("<img class=ext-icon alt=\"\" width=40 height=40 src=\"{url}\">"),
        None => format!("<span class=ext-icon aria-hidden=true>{}</span>", escape(&e.manifest.name.chars().next().unwrap_or('?').to_uppercase().to_string())),
    }
}

/// What the settings show of one.
fn card(e: &Extension, german: bool) -> String {
    let tr = |en, de| if german { de } else { en };
    let m = &e.manifest;
    let name = escape(&m.name);
    let asks = asks(e);
    let (state, class) = if e.on { (tr("On", "An"), " on") } else if asks { (tr("Needs your OK", "Wartet auf Erlaubnis"), " waits") } else { (tr("Off", "Aus"), "") };
    let mut main = String::new();
    if e.on {
        for (page, what, label) in [(&m.popup, "popup", tr("Open its popup", "Popup öffnen")), (&m.options, "options", tr("Open its options", "Optionen öffnen"))] {
            if page.is_some() {
                main.push_str(&button(what, &e.id, "", label));
            }
        }
        main.push_str(&button("off", &e.id, "", tr("Turn off", "Ausschalten")));
    } else if !asks {
        main.push_str(&allow(e, tr("Turn on", "Einschalten")));
    }
    main.push_str(&button("remove", &e.id, "danger", tr("Remove", "Entfernen")));
    let mut out = format!(
        "<article class=\"ext{}\"><div class=ext-head>{}<div class=ext-name><h3>{name} <small>{}</small> <span class=\"state{class}\">{state}</span></h3><p>{}</p></div><div class=actions>{main}</div></div>",
        if asks { " asks" } else { "" }, icon(e), escape(&m.version), escape(&m.description)
    );
    let later = says(&e.granted.iter().filter(|g| Pattern::parse(g).is_none()).cloned().collect::<Vec<_>>(), sites_of(&e.granted, german), german);
    let may: Vec<String> = means(e, german).into_iter().chain(later).collect();
    let may = if may.is_empty() {
        format!("<p>{}</p>", tr("It needs no special access.", "Sie braucht keinen besonderen Zugriff."))
    } else {
        format!("<ul>{}</ul>", may.iter().map(|w| format!("<li>{}", escape(w))).collect::<String>())
    };
    let missing = if m.missing.is_empty() {
        String::new()
    } else {
        format!("<p><small>{} {}.</small></p>", tr("It also wants what is not there, so parts of it will not work:", "Sie will auch, was es hier nicht gibt. Teile davon funktionieren nicht:"), escape(&m.missing.join(", ")))
    };
    if asks {
        out.push_str(&format!(
            "<div class=ext-ask><p><b>{}</b></p>{may}{missing}{}</div>",
            if german { format!("Darf {name} das?") } else { format!("May {name} do this?") },
            allow(e, tr("Allow, and turn on", "Erlauben und einschalten"))
        ));
    }
    out.push_str(&format!("<details><summary>{}</summary>", tr("Details and site access", "Details und Websitezugriff")));
    if !asks {
        out.push_str(&format!("<p><b>{}</b></p>{may}{missing}", tr("It may:", "Sie darf:")));
    }
    out.push_str(&format!(
        "<form method=get action=\"{FORM}\"><input type=hidden name=extension value=sites><input type=hidden name=extension-id value={}><p class=field><label><b>{}</b><input name=extension-sites value=\"{}\" placeholder=\"{}\"></label></p><button>{}</button></form>",
        e.id,
        tr("Only on these sites", "Nur auf diesen Websites"),
        escape(&e.sites.as_ref().map(|s| s.join(", ")).unwrap_or_default()),
        tr("All that it wants", "Alle, die sie will"),
        tr("Confirm site access", "Websitezugriff bestätigen")
    ));
    out.push_str("<div class=actions>");
    out.push_str(&button("private", &e.id, "", if e.private { tr("Turn off in private windows", "In privaten Fenstern ausschalten") } else { tr("Allow in private windows", "In privaten Fenstern erlauben") }));
    if !e.granted.is_empty() {
        out.push_str(&button("forget", &e.id, "", tr("Take back what it has asked for later", "Später Erlaubtes zurücknehmen")));
    }
    let from = match (e.shop, e.copied) {
        (true, _) => "Chrome Web Store".to_owned(),
        (_, true) => tr("a file, copied into the profile", "einer Datei, ins Profil kopiert").to_owned(),
        _ => escape(&e.dir.to_string_lossy()),
    };
    out.push_str(&format!("</div><p class=ext-facts><small>{} {from}<br>ID: {}</small></p></details></article>", tr("From:", "Aus:"), e.id));
    out
}

/// The sites that patterns among these rights mean; `None` is all.
fn sites_of(rights: &[String], german: bool) -> Option<Vec<String>> {
    let mut all = rights.iter().filter_map(|r| Pattern::parse(r)).map(|p| {
        let site = p.site()?;
        Some(match (p.is_below(), german) {
            (false, _) => site.to_owned(),
            (true, false) => format!("all sites of {site}"),
            (true, true) => format!("allen Websites von {site}"),
        })
    }).collect::<Option<Vec<_>>>()?;
    all.sort();
    all.dedup();
    Some(all)
}

/// What the user allows if an extension gets these rights, in plain words.
pub fn means_of(rights: &[String]) -> Vec<String> {
    let names: Vec<String> = rights.iter().filter(|r| Pattern::parse(r).is_none()).cloned().collect();
    let mut out = says(&names, sites_of(rights, false), false);
    // Nothing is given away without a word.
    out.extend(names.iter().filter(|n| says(std::slice::from_ref(n), Some(Vec::new()), false).is_empty()).map(|n| format!("use \u{201c}{n}\u{201d}")));
    out
}

/// What the user allows, in plain words.
fn means(e: &Extension, german: bool) -> Vec<String> {
    let m = &e.manifest;
    let mut out = says(&m.permissions, sites_of(&e.wants(), german), german);
    if m.background.is_some() {
        out.push(if german { "im Hintergrund laufen, wenn etwas passiert, worauf sie wartet" } else { "run in the background when something happens that it waits for" }.into());
    }
    out
}

fn says(permissions: &[String], sites: Option<Vec<String>>, german: bool) -> Vec<String> {
    let tr = |en: &str, de: &str| if german { de.to_owned() } else { en.to_owned() };
    let mut out = Vec::new();
    match sites {
        None => out.push(tr("read and change everything on every site you visit, also what you type there", "auf jeder Website, die du besuchst, alles lesen und ändern, auch was du dort eingibst")),
        Some(sites) if !sites.is_empty() => {
            let sites = sites.join(", ");
            out.push(if german { format!("auf {sites} alles lesen und ändern, auch was du dort eingibst") } else { format!("read and change everything on {sites}, also what you type there") });
        }
        Some(_) => {}
    }
    for p in permissions {
        out.extend(match p.as_str() {
            "tabs" => Some(tr("see the address and the title of all tabs", "Adresse und Titel aller Tabs sehen")),
            "activeTab" => Some(tr("read and change the page in front when you choose the extension in the menu", "die Seite im Vordergrund lesen und ändern, wenn du die Erweiterung auswählst")),
            "contextMenus" => Some(tr("add entries to the menu of the secondary button", "Einträge zum Kontextmenü hinzufügen")),
            "notifications" => Some(tr("show notifications", "Mitteilungen anzeigen")),
            "clipboardRead" => Some(tr("read what you have copied, at any time", "jederzeit lesen, was du kopiert hast")),
            "clipboardWrite" => Some(tr("change what you have copied, at any time", "jederzeit ändern, was du kopiert hast")),
            "webRequest" => Some(tr("see what the pages of its sites load", "sehen, was die Seiten ihrer Websites laden")),
            "webRequestAuthProvider" => Some(tr("sign in to its sites when they ask for a name and a password", "sich bei ihren Websites anmelden, wenn diese Name und Passwort verlangen")),
            "declarativeNetRequest" => Some(tr("keep pages from loading what it does not want", "verhindern, dass Seiten etwas laden, was sie nicht will")),
            "idle" => Some(tr("know whether you are using the computer", "wissen, ob du den Computer benutzt")),
            "storage" => Some(tr("keep data of its own in the profile", "eigene Daten im Profil speichern")),
            "scripting" => Some(tr("run script and styles in the pages that it may change", "in Seiten, die sie ändern darf, Skripte und Stile ausführen")),
            "webNavigation" => Some(tr("know when pages of its sites are loaded", "wissen, wann Seiten ihrer Websites geladen werden")),
            "offscreen" => Some(tr("have a page that is not seen", "eine unsichtbare Seite öffnen")),
            "sidePanel" => Some(tr("show a page beside the others", "eine Seite neben den anderen anzeigen")),
            "alarms" => Some(tr("do something at set times", "zu festen Zeiten etwas tun")),
            "unlimitedStorage" => Some(tr("keep more data than others", "mehr Daten speichern als andere")),
            _ => None,
        });
    }
    out
}

#[test]
fn adding_preserves_an_unreadable_extension_list() {
    let dir = std::env::temp_dir().join(format!("leanium-list-{}", random_id().unwrap()));
    std::fs::create_dir(&dir).unwrap();
    let profile = Profile::open(dir.join("profile")).unwrap();
    std::fs::write(dir.join("manifest.json"), r#"{"manifest_version":3,"name":"Test","version":"1"}"#).unwrap();
    profile.write_own(LIST, b"[broken").unwrap();
    let extensions = Extensions::load(&profile, &[]);
    // No destination for the backup. A later save must try again.
    for suffix in ["old", "old2", "old3"] {
        std::fs::create_dir(dir.join(format!("profile/own-extensions.{suffix}"))).unwrap();
    }
    assert!(extensions.add(&profile, &dir).is_err());
    assert!(extensions.lock().all.is_empty());
    assert_eq!(profile.read_own(LIST, MAX_LIST).unwrap(), b"[broken");
    std::fs::remove_dir(dir.join("profile/own-extensions.old")).unwrap();
    extensions.add(&profile, &dir).unwrap();
    assert_eq!(std::fs::read(dir.join("profile/own-extensions.old")).unwrap(), b"[broken");
    assert_eq!(Extensions::load(&profile, &[]).lock().all.len(), 1);
    drop(profile);
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn unsigned_folders_cannot_claim_a_manifest_key() {
    let dir = std::env::temp_dir().join(format!("leanium-ids-{}", random_id().unwrap()));
    let profile = Profile::ephemeral();
    let extensions = Extensions::default();
    for folder in ["one", "two"] {
        let path = dir.join(folder);
        std::fs::create_dir_all(&path).unwrap();
        std::fs::write(path.join("manifest.json"), r#"{"manifest_version":3,"name":"Test","version":"1","key":"YWJj"}"#).unwrap();
        extensions.add(&profile, &path).unwrap();
    }
    let inner = extensions.lock();
    assert_eq!(inner.all.len(), 2);
    assert_ne!(inner.all[0].id, inner.all[1].id);
    assert!(inner.all.iter().all(|e| e.id != package::id_of_key(b"abc")));
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn removal_needs_a_writable_list_and_clears_both_script_sets() {
    let dir = std::env::temp_dir().join(format!("leanium-remove-{}", random_id().unwrap()));
    let profile = Profile::open(&dir).unwrap();
    let copy = dir.join(COPIES).join("test");
    std::fs::create_dir_all(&copy).unwrap();
    std::fs::write(copy.join("manifest.json"), r#"{"manifest_version":3,"name":"Test","version":"1"}"#).unwrap();
    let id = random_id().unwrap();
    let list = format!(r#"[{{"id":"{id}","dir":"{}","copied":true}}]"#, copy.display());
    profile.write_own(LIST, list.as_bytes()).unwrap();
    let reader = Profile::open(&dir).unwrap();
    assert_eq!(reader.mode(), ProfileMode::ReadOnly);
    let other = Extensions::load(&reader, &[]);
    assert!(other.add(&reader, &copy).is_err());
    assert!(other.change(&reader, "remove", &id, "").unwrap().contains("read-only"));
    assert!(copy.exists() && other.lock().all.len() == 1);
    drop(reader);
    let extensions = Extensions::load(&profile, &[]);
    for private in [true, false] {
        extensions.lock().added.insert((id.clone(), private), Arc::default());
    }
    let file = dir.join("own-extensions");
    std::fs::rename(&file, dir.join("saved")).unwrap();
    std::fs::create_dir(&file).unwrap();
    assert!(extensions.change(&profile, "remove", &id, "").unwrap().contains("Not removed"));
    assert!(copy.exists() && extensions.lock().added.len() == 2);
    std::fs::remove_dir(&file).unwrap();
    extensions.change(&profile, "remove", &id, "").unwrap();
    assert!(!copy.exists() && extensions.lock().added.is_empty());
    assert_eq!(profile.read_own(LIST, MAX_LIST).unwrap(), b"[]");
    drop(profile);
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn a_failed_revocation_keeps_the_published_permissions() {
    let dir = std::env::temp_dir().join(format!("leanium-rights-{}", random_id().unwrap()));
    let profile = Profile::open(&dir).unwrap();
    let manifest = r#"{"manifest_version":3,"name":"Test","version":"1","optional_host_permissions":["https://a.test/*"]}"#;
    std::fs::write(dir.join("manifest.json"), manifest).unwrap();
    let list = Extensions::default();
    list.add(&profile, &dir).unwrap();
    let id = list.lock().all[0].id.clone();
    list.change(&profile, "allow", &id, "").unwrap();
    let rights = ["https://a.test/*".to_owned()];
    list.edit_rights(&profile, &id, &rights, true).unwrap();
    let origin = format!("https://{id}{ZONE}");
    let reader = Profile::open(&dir).unwrap();
    let version = list.version();
    assert!(list.edit_rights(&reader, &id, &rights, false).is_err());
    assert_eq!(list.version(), version);
    assert!(list.reaches(&origin, "https://a.test/", false));
    list.edit_rights(&profile, &id, &rights, false).unwrap();
    assert!(!list.reaches(&origin, "https://a.test/", false));
    assert!(!Extensions::load(&profile, &[]).reaches(&origin, "https://a.test/", false));
    drop((reader, profile));
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn the_list_worker_serializes_changes_without_locking_out_readers() {
    let list = Arc::new(Extensions::default());
    let (started, ready) = mpsc::channel();
    let (resume, wait) = mpsc::channel();
    let (done, finished) = mpsc::channel();
    let first = list.clone();
    let timeout = Duration::from_secs(5);
    assert!(list.enqueue(move || {
        let _editing = first.editing.lock().unwrap();
        let next = first.snapshot();
        started.send(std::thread::current().id()).unwrap();
        wait.recv_timeout(timeout).unwrap();
        first.publish(next, &Profile::ephemeral(), None).unwrap();
    }));
    let worker = ready.recv_timeout(timeout).unwrap();
    assert_ne!(worker, std::thread::current().id());
    let second = list.clone();
    assert!(list.enqueue(move || done.send((std::thread::current().id(), second.version())).unwrap()));
    assert!(list.inner.try_lock().is_ok());
    assert_eq!(list.version(), 0);
    list.lock().pages.insert(1, "https://a.test/".into());
    assert!(finished.try_recv().is_err());
    resume.send(()).unwrap();
    assert_eq!(finished.recv_timeout(timeout).unwrap(), (worker, 1));
    assert_eq!(list.address_of(1).as_deref(), Some("https://a.test/"));
}

#[test]
fn the_settings_show_each_extension_with_its_picture_and_what_it_asks() {
    let dir = std::env::temp_dir().join(format!("leanium-cards-{}", random_id().unwrap()));
    std::fs::create_dir(&dir).unwrap();
    let manifest = r#"{"manifest_version":3,"name":"<b>Cards","version":"1.2","description":"About <i>","icons":{"48":"a.png"},"permissions":["tabs","nativeMessaging"],"action":{"default_popup":"p.html"}}"#;
    std::fs::write(dir.join("manifest.json"), manifest).unwrap();
    std::fs::write(dir.join("a.png"), b"abc").unwrap();
    let (profile, list) = (Profile::ephemeral(), Extensions::default());
    assert!(list.section().contains("No extensions installed."));
    list.add(&profile, &dir).unwrap();
    let id = list.lock().all[0].id.clone();
    let asks = list.section();
    for part in ["data:image/png;base64,YWJj", "&lt;b&gt;Cards", "About &lt;i&gt;", "Allow, and turn on", "see the address and the title of all tabs", "nativeMessaging", "Needs your OK"] {
        assert!(asks.contains(part), "{part}");
    }
    assert!(!asks.contains("<b>Cards") && !asks.contains("Open its popup"));
    let german = list.section_in(true);
    assert!(german.contains("Erlauben und einschalten") && german.contains("Adresse und Titel aller Tabs sehen") && !german.contains("May "));
    list.change(&profile, "allow", &id, "").unwrap();
    assert!(list.section().contains(">Turn off<") && list.section().contains("Open its popup") && !list.section().contains("Allow, and turn on"));
    // It was allowed once, and wants nothing new.
    list.change(&profile, "off", &id, "").unwrap();
    assert!(list.section().contains(">Turn on<") && !list.section().contains("Allow, and turn on"));
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn only_what_the_user_has_read_is_allowed() {
    let dir = std::env::temp_dir().join(format!("leanium-seen-{}", random_id().unwrap()));
    std::fs::create_dir(&dir).unwrap();
    let write = |rights: &str| std::fs::write(dir.join("manifest.json"), format!(r#"{{"manifest_version":3,"name":"Seen","version":"1","permissions":[{rights}],"host_permissions":["https://*.a.test/*","https://b.test/*"]}}"#)).unwrap();
    write(r#""offscreen""#);
    let (profile, list) = (Profile::ephemeral(), Extensions::default());
    list.add(&profile, &dir).unwrap();
    let id = list.lock().all[0].id.clone();
    let page = list.section();
    assert!(page.contains("on all sites of a.test, b.test, also") && page.contains("have a page that is not seen"));
    let first = seen(&list.lock().all[0]);
    assert!(page.contains(&format!("name=extension-seen value={first}>")));
    // Another one is there by now.
    list.change(&profile, "remove", &id, "").unwrap();
    write(r#""offscreen","tabs""#);
    list.add(&profile, &dir).unwrap();
    let id = list.lock().all[0].id.clone();
    assert!(list.change(&profile, "allow", &id, &first).unwrap().contains("Not turned on") && !list.lock().all[0].on);
    let now = seen(&list.lock().all[0]);
    list.change(&profile, "allow", &id, &now).unwrap();
    assert!(list.lock().all[0].on);
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn each_right_has_words() {
    for right in super::installed::WORKS {
        for german in [false, true] {
            assert_eq!(says(&[right.to_owned()], Some(Vec::new()), german).len(), 1, "{right}");
        }
    }
}

#[test]
fn a_background_that_comes_later_has_to_be_allowed() {
    let dir = std::env::temp_dir().join(format!("leanium-later-{}", random_id().unwrap()));
    let folder = dir.join("folder");
    std::fs::create_dir_all(&folder).unwrap();
    std::fs::write(folder.join("b.js"), "1").unwrap();
    let write = |more: &str| std::fs::write(folder.join("manifest.json"), format!(r#"{{"manifest_version":3,"name":"Later","version":"1","permissions":["storage"]{more}}}"#)).unwrap();
    const BACK: &str = r#","background":{"service_worker":"b.js"}"#;
    let profile = Profile::open(dir.join("profile")).unwrap();
    let again = || Extensions::load(&profile, &[]);
    let asks_for_it = |list: &Extensions| {
        let page = list.section();
        !list.is_used() && page.contains("Allow, and turn on") && page.contains("run in the background")
    };
    write("");
    let list = again();
    list.add(&profile, &folder).unwrap();
    let id = list.lock().all[0].id.clone();
    list.change(&profile, "allow", &id, "").unwrap();
    let before = seen(&list.lock().all[0]);
    assert!(again().is_used(), "the same is on after a restart");

    write(BACK);
    let list = again();
    assert!(asks_for_it(&list));
    assert!(list.change(&profile, "allow", &id, &before).unwrap().contains("Not turned on"), "a page from before does not count");
    list.change(&profile, "allow", &id, "").unwrap();
    assert!(again().is_used(), "once is enough");

    // A list from before this was written down does not say whether there was one.
    let old = String::from_utf8(profile.read_own(LIST, MAX_LIST).unwrap()).unwrap().replace(r#""background","#, "");
    profile.write_own(LIST, old.as_bytes()).unwrap();
    assert!(asks_for_it(&again()));
    write("");
    assert!(again().is_used(), "without one nothing is asked");

    // What is no site is not shown, and so not allowed by the way.
    write(r#","host_permissions":["background","tabs"],"content_scripts":[{"matches":["https://a.test/*","alarms"],"js":["b.js"]}]"#);
    again().change(&profile, "allow", &id, "").unwrap();
    assert!(again().is_used());
    write(BACK);
    assert!(asks_for_it(&again()));
    write("");
    std::fs::write(folder.join("manifest.json"), r#"{"manifest_version":3,"name":"Later","version":"1","permissions":["storage","tabs"]}"#).unwrap();
    assert!(!again().is_used());
    drop(profile);
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn an_old_list_with_names_among_its_sites_allows_none_of_them() {
    let dir = std::env::temp_dir().join(format!("leanium-old-list-{}", random_id().unwrap()));
    let folder = dir.join("folder");
    std::fs::create_dir_all(&folder).unwrap();
    std::fs::write(folder.join("b.js"), "1").unwrap();
    let folder = folder.canonicalize().unwrap();
    let write = |rights: &str, more: &str| std::fs::write(folder.join("manifest.json"), format!(r#"{{"manifest_version":3,"name":"Old","version":"1","permissions":[{rights}],"host_permissions":["https://a.test/*","background","tabs"]{more}}}"#)).unwrap();
    const BACK: &str = r#","background":{"service_worker":"b.js"}"#;
    let profile = Profile::open(dir.join("profile")).unwrap();
    let id = "abcdefghijklmnopabcdefghijklmnop";
    // As it was written when the sites were kept as they stood in the manifest.
    let old = Json::List(vec![Json::Object(vec![
        ("id".into(), Json::Text(id.into())),
        ("dir".into(), Json::Text(folder.to_string_lossy().into_owned())),
        ("on".into(), Json::Bool(true)),
        ("allowed".into(), Json::List(["background", "https://a.test/*", "storage", "tabs"].map(|t| Json::Text(t.into())).to_vec())),
    ])]).write();
    let again = || Extensions::load(&profile, &[]);
    for (rights, more, on) in [
        (r#""storage""#, "", true),
        (r#""storage","tabs""#, "", false),
        (r#""storage""#, BACK, false),
        (r#""storage","tabs""#, BACK, false),
    ] {
        profile.write_own(LIST, old.as_bytes()).unwrap();
        write(rights, more);
        let list = again();
        assert_eq!(list.is_used(), on, "{rights} {more}");
        assert_eq!(list.section().contains("Allow, and turn on"), !on, "{rights} {more}");
        assert!(list.lock().all[0].allowed.iter().all(|a| a != "tabs" && a != "background"));
        // Writing it again makes nothing of it that the user has allowed.
        list.change(&profile, "private", id, "").unwrap();
        assert_eq!(again().is_used(), on, "{rights} {more}, written again");
        write(r#""storage","tabs""#, BACK);
        assert!(!again().is_used());
        // What they allow now is kept for good.
        let list = again();
        list.change(&profile, "allow", id, "").unwrap();
        assert!(again().is_used());
    }
    // Nor do names that somebody has put among the sites of a new list.
    let new = String::from_utf8(profile.read_own(LIST, MAX_LIST).unwrap()).unwrap();
    let (before, after) = new.split_once(r#""allowed":["#).unwrap();
    let bad = format!(r#"{before}"allowed":["webRequest",{after}"#);
    profile.write_own(LIST, bad.as_bytes()).unwrap();
    assert!(again().is_used());
    write(r#""storage","tabs","webRequest""#, BACK);
    assert!(!again().is_used());
    drop(profile);
    std::fs::remove_dir_all(dir).unwrap();
}
