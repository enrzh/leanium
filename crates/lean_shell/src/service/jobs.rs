//! New versions: `register()`, `update()` and `unregister()`, the look for a
//! newer script after a page was opened, installation and activation.

use std::sync::{Arc, Weak};
use std::time::{Duration, SystemTime};

use lean_js::{FetchCache, FetchCredentials, FetchOptions, FetchRedirect, ServiceNote, WorkerRequest, WorkerScriptKind};
use lean_net::{AddressSpace, Client};
use lean_style::Url;

use super::errands::{Errand, MAX_ERRANDS};
use super::keeper::{Running, MAX_SCRIPT};
use super::shelf::{Script, Scripts};
use super::{fresh_id, lock, Guest, Hub, Later, Phase, Place, Post, Refusal, Registration, State, Version, MAX_JOBS, MAX_REGISTRATIONS};
use crate::security::{fetch_for_service, Destination, Origin, PageSecurity, RequestMode, SubresourceRequest, SubresourceResponse};

/// After a page was opened, there is a look for a newer script, if there was
/// none for so long.
pub(super) const CHECK_EVERY: Duration = Duration::from_secs(60);
/// The page has the network for itself for as long.
const LOOK_DELAY: Duration = Duration::from_secs(3);
/// After this long, the cache is not asked for a script.
const STALE: Duration = Duration::from_secs(86_400);
const TIMEOUT: Duration = Duration::from_secs(30);

/// Who has asked for something.
pub(super) enum Whom {
    Page(Arc<Post>),
    Worker(Arc<Running>),
}

impl Whom {
    fn tell(&self, what: &str, id: u32, texts: Vec<String>) {
        match self {
            Whom::Page(post) => post.tell(what, id, texts),
            Whom::Worker(running) => running.send(ServiceNote::new(what, id, texts)),
        }
    }
}

/// A script to be looked for, and who waits for the registration.
pub(super) struct Job {
    pub place: Place,
    /// The number of the part that it is for. Once the user has removed that,
    /// it must not go on with the next one.
    part: u32,
    scope: String,
    url: Url,
    module: bool,
    via: String,
    /// The rules of the page that registers it. Without one, the script is
    /// looked for on its own behalf.
    page: Option<PageSecurity>,
    space: AddressSpace,
    asked: Option<(Whom, u32)>,
}

fn failed(why: impl Into<String>) -> Refusal {
    ("TypeError", why.into())
}

fn insecure(why: &str) -> Refusal {
    ("SecurityError", why.to_owned())
}

/// Whether a path has a slash in it that is none to everybody.
fn is_odd(url: &Url) -> bool {
    let path = url.path().to_ascii_lowercase();
    path.contains("%2f") || path.contains("%5c")
}

/// Fetches a script. Nothing answers this but the network.
pub(super) fn fetch(client: &Arc<Client>, page: &PageSecurity, request: &SubresourceRequest, fresh: bool, follows: bool, most: usize) -> Result<SubresourceResponse, String> {
    fetch_script(client, page, request, fresh, follows, most).map_err(|(_, why)| why)
}

fn fetch_script(client: &Arc<Client>, page: &PageSecurity, request: &SubresourceRequest, fresh: bool, follows: bool, most: usize) -> Result<SubresourceResponse, Refusal> {
    let options = FetchOptions {
        cache: if fresh { FetchCache::NoCache } else { FetchCache::Default },
        redirect: if follows { FetchRedirect::Follow } else { FetchRedirect::Error },
        ..FetchOptions::default()
    };
    fetch_for_service(client, page, request, options, TIMEOUT, most)
}

pub(super) fn text_of(response: SubresourceResponse) -> Result<(Script, Vec<(String, String)>), String> {
    let response = response.into_internal();
    if !(200..300).contains(&response.status) {
        return Err(format!("HTTP {}", response.status));
    }
    let mime = crate::security::declared_type(&response.headers).unwrap_or_default();
    // Scripts of workers are always UTF-8.
    let text = encoding_rs::UTF_8.decode_with_bom_removal(&response.body).0.into_owned();
    Ok((Script { mime, text }, response.headers))
}

/// Fetches what a service worker imports, under its own rules.
pub(super) fn fetch_import(client: &Arc<Client>, page: &PageSecurity, kind: WorkerScriptKind, url: &str, fresh: bool, most: usize) -> Result<Script, String> {
    let request = WorkerRequest {
        id: 0,
        worker: 0,
        kind,
        url: url.to_owned(),
        referrer: page.url().to_string(),
        credentials: FetchCredentials::SameOrigin,
        known: false,
    };
    let url = Url::parse(url).map_err(|e| e.to_string())?;
    let response = fetch(client, page, &PageSecurity::worker_request(&request, url), fresh, true, most)?;
    text_of(response).map(|(script, _)| script)
}

impl Guest {
    /// `register()`: checks what can be checked at once, and leaves the rest to
    /// a job.
    pub(super) fn register(&self, id: u32, texts: &[String], page: &PageSecurity) -> Result<(), Refusal> {
        let [script, scope, kind, via, ..] = texts else { return Err(failed("that is no registration")) };
        let url = Url::parse(script).map_err(|e| failed(e.to_string()))?;
        let scope = if scope.is_empty() { url.join("./") } else { Url::parse(scope) };
        let mut scope = scope.map_err(|e| failed(e.to_string()))?;
        scope.set_fragment(None);
        for url in [&url, &scope] {
            if !matches!(url.scheme(), "http" | "https") {
                return Err(failed("the URL is not one of http or https"));
            }
            if is_odd(url) {
                return Err(failed("the path has a masked slash"));
            }
            if !self.origin.is_origin_of(url) {
                return Err(insecure("the script and the scope must have the origin of the page"));
            }
        }
        let job = Job {
            place: self.place.clone(),
            part: 0,
            scope: scope.into(),
            url,
            module: kind == "module",
            via: via.clone(),
            // Which must not keep the page alive.
            page: Some(page.apart()),
            space: page.space(),
            asked: Some((Whom::Page(self.post.clone()), id)),
        };
        self.hub.queue(job);
        Ok(())
    }
}

impl State {
    /// The part that a job is for, unless the user has removed it.
    fn part_of(&mut self, job: &Job) -> Option<&mut super::Part> {
        self.parts.get_mut(&job.place).filter(|p| p.number == job.part)
    }

    /// Ends a registration that nobody uses.
    fn remove(&mut self, place: &Place, id: u32) {
        let Some(part) = self.parts.get_mut(place) else { return };
        let Some(r) = part.registration(id) else { return };
        let old = std::mem::take(&mut r.slots);
        let scope = r.scope.clone();
        // Another one may have the scope by now.
        if !part.registrations.iter().any(|r| r.scope == scope && r.id != id && !r.gone) {
            part.shelf.forget_registration(&scope);
        }
        old.into_iter().flatten().for_each(|version| part.forget(version));
        self.broadcast(place, id, true);
        for running in self.running_at(place).filter(|w| old.contains(&Some(w.version))) {
            running.end();
        }
        if let Some(part) = self.parts.get_mut(place) {
            part.registrations.retain(|r| r.id != id);
        }
    }

    /// A version that has not come far is of no use.
    fn give_up(&mut self, place: &Place, registration: u32, version: u32) {
        let Some(part) = self.parts.get_mut(place) else { return };
        part.forget(version);
        let Some(r) = part.registration(registration) else { return };
        for slot in &mut r.slots {
            slot.take_if(|v| *v == version);
        }
        let empty = r.newest().is_none();
        self.broadcast(place, registration, false);
        if empty {
            self.remove(place, registration);
        }
    }
}

impl Hub {
    /// Has a job done after those before it.
    fn queue(self: &Arc<Self>, mut job: Job) {
        {
            let state = &mut *lock(&self.state);
            let room = state.errands.len() < MAX_ERRANDS;
            if let Some(part) = state.parts.get_mut(&job.place).filter(|p| room && p.queued < MAX_JOBS) {
                part.queued += 1;
                job.part = part.number;
                return state.send_for(self, Errand::Job(job), Duration::ZERO);
            }
        }
        if let Some((whom, id)) = job.asked {
            whom.tell("fail", id, vec!["TypeError".into(), "too many workers are registered at a time".into()]);
        }
    }

    pub(super) fn do_job(self: &Arc<Self>, job: Job) {
        let (place, number) = (job.place.clone(), job.part);
        self.work(job);
        if let Some(part) = lock(&self.state).parts.get_mut(&place).filter(|p| p.number == number) {
            part.queued = part.queued.saturating_sub(1);
        }
        self.tend(&place);
    }

    fn work(self: &Arc<Self>, mut job: Job) {
        // This stays until the end: it may be the last to know who has asked, and the hub is
        // locked for some answers.
        let asked = job.asked.take();
        let mut is_told = false;
        let mut answer = |result: Result<Vec<String>, Refusal>| {
            let Some((whom, id)) = asked.as_ref().filter(|_| !std::mem::replace(&mut is_told, true)) else { return };
            match result {
                Ok(texts) => whom.tell("done", *id, texts),
                Err((name, why)) => whom.tell("fail", *id, vec![name.to_owned(), why]),
            }
        };
        if let Err(why) = self.renew(&job, &mut answer) {
            answer(Err(why));
        }
    }

    /// Fetches the script of a registration, and installs it if it is new.
    fn renew(self: &Arc<Self>, job: &Job, answer: &mut dyn FnMut(Result<Vec<String>, Refusal>)) -> Result<(), Refusal> {
        let place = &job.place;
        let gone = || failed("the user has removed the data of the site");
        // What is there already.
        let net = lock(&self.state).net.upgrade().ok_or_else(|| failed("the browser is closing"))?;
        let (framing, mut old, kept) = {
            let _later = Later(self, place);
            let state = &mut *lock(&self.state);
            let part = state.part_of(job).ok_or_else(gone)?;
            let framing = part.framing.clone();
            let (mut old, mut kept) = (None, None);
            if let Some(i) = part.registrations.iter().position(|r| r.scope == job.scope && !(r.gone && job.page.is_none())) {
                let newest = part.registrations[i].newest().and_then(|v| part.versions.get(&v));
                let same = newest.is_some_and(|v| v.url == job.url && v.module == job.module);
                let r = &mut part.registrations[i];
                if job.page.is_some() {
                    r.gone = false;
                    if same && r.via == job.via {
                        let texts = part.describe(&part.registrations[i]);
                        // It was taken from there when it was to end.
                        part.keep_installed(i, None);
                        answer(Ok(texts));
                        return Ok(());
                    }
                }
                let (id, checked, version) = (r.id, r.checked, r.newest());
                let found = version.filter(|_| same).and_then(|v| Some((v, part.versions.get(&v)?.fresh.clone())));
                let scripts = match found {
                    Some((_, Some(scripts))) => Some(scripts),
                    Some((v, None)) => {
                        kept = Some((v, part.shelf.clone()));
                        None
                    }
                    None => None,
                };
                old = Some((id, checked, scripts));
            } else if job.page.is_none() {
                return Err(failed("the registration is gone"));
            } else if part.registrations.len() >= MAX_REGISTRATIONS {
                return Err(("QuotaExceededError", "the site has too many service workers".into()));
            }
            (framing, old, kept)
        };
        // Read without the lock.
        if let (Some((_, _, scripts)), Some((version, shelf))) = (&mut old, kept) {
            *scripts = shelf.scripts(version).map(Arc::new);
        }

        // The script, and what it had imported.
        let own = PageSecurity::of_service(&job.url, &[], job.space, framing.clone());
        let age = old.as_ref().map(|(_, checked, _)| checked.elapsed().unwrap_or(STALE));
        let stale = age.is_none_or(|age| age >= STALE);
        let request = SubresourceRequest {
            mode: RequestMode::SameOrigin,
            credentials: crate::security::Credentials::SameOrigin,
            detail: Some("serviceworker"),
            headers: vec![("Service-Worker".into(), "script".into())],
            parser_inserted: false,
            ..SubresourceRequest::new(job.url.clone(), Destination::Worker)
        };
        let response = fetch_script(&net, job.page.as_ref().unwrap_or(&own), &request, stale || job.via != "all", false, MAX_SCRIPT);
        let (script, headers) = response.and_then(|r| text_of(r).map_err(failed))
            .map_err(|(name, why)| (name, format!("the script cannot be used: {why}")))?;
        let allowed = headers.iter().find(|(k, _)| k.eq_ignore_ascii_case("service-worker-allowed"));
        let widest = job.url.join(allowed.map_or("./", |(_, path)| path.trim())).map_err(|e| insecure(&e.to_string()))?;
        let scope = Url::parse(&job.scope).map_err(|e| failed(e.to_string()))?;
        if Origin::of(&widest) != Origin::of(&job.url) || !path_of(&scope).starts_with(&path_of(&widest)) {
            return Err(insecure("the scope is wider than the directory of the script, and there is no Service-Worker-Allowed"));
        }
        let own = PageSecurity::of_service(&job.url, &headers, job.space, framing);
        if ["allow-scripts", "allow-same-origin"].iter().any(|a| own.is_sandboxed(a)) {
            return Err(insecure("its Content-Security-Policy puts it into a sandbox"));
        }
        if let Some((id, _, Some(scripts))) = &old {
            if is_same(&net, &own, job, scripts, &script, stale) {
                let _later = Later(self, place);
                let state = &mut *lock(&self.state);
                let part = state.part_of(job).ok_or_else(gone)?;
                let i = part.registrations.iter().position(|r| r.id == *id).ok_or_else(|| failed("the registration is gone"))?;
                part.registrations[i].checked = SystemTime::now();
                part.registrations[i].via.clone_from(&job.via);
                part.keep_installed(i, None);
                answer(Ok(part.describe(&part.registrations[i])));
                return Ok(());
            }
        }

        // It is new. Its script runs before anybody hears of it.
        let version = fresh_id();
        let known = old.map(|(id, ..)| id);
        let (registration, running) = {
            let _later = Later(self, place);
            let state = &mut *lock(&self.state);
            let part = state.part_of(job).ok_or_else(gone)?;
            let registration = known.filter(|id| part.registrations.iter().any(|r| r.id == *id));
            let registration = registration.unwrap_or_else(|| {
                let id = fresh_id();
                part.registrations.push(Registration {
                    id,
                    scope: job.scope.clone(),
                    via: job.via.clone(),
                    slots: [None; 3],
                    checked: SystemTime::now(),
                    gone: false,
                    moving: false,
                });
                id
            });
            let scripts = Scripts::default();
            lock(&scripts.0).insert(job.url.to_string(), script);
            let new = Version {
                id: version,
                url: job.url.clone(),
                module: job.module,
                phase: Phase::Installing,
                skips: false,
                hears: false,
                space: job.space,
                headers: kept_headers(headers),
                fresh: Some(Arc::new(scripts)),
                seen: Weak::new(),
            };
            part.versions.insert(version, new);
            let running = state.run(self, place, version, Some(registration));
            if running.is_err() {
                state.give_up(place, registration, version);
            }
            (registration, running.map_err(failed)?)
        };
        let Some(hears) = running.has_run() else {
            running.end();
            lock(&self.state).give_up(place, registration, version);
            self.write_down(place);
            return Err(failed("the script of the service worker has failed"));
        };
        {
            let state = &mut *lock(&self.state);
            let part = state.part_of(job).ok_or_else(gone)?;
            if let Some(v) = part.versions.get_mut(&version) {
                v.hears = hears;
            }
            let r = part.registration(registration).ok_or_else(gone)?;
            r.slots[0] = Some(version);
            r.via.clone_from(&job.via);
            r.checked = SystemTime::now();
            state.broadcast(place, registration, false);
            let part = state.parts.get(place).ok_or_else(gone)?;
            let mut texts = part.registrations.iter().find(|r| r.id == registration).map(|r| part.describe(r)).unwrap_or_default();
            texts.extend(known.is_none().then(|| "new".to_owned()));
            answer(Ok(texts));
        }

        let install = running.begin(ServiceNote::new("install", 0, Vec::new()), true);
        let end = install.map_or_else(|| Err("the worker has ended".to_owned()), |id| running.settle(id));
        {
            let _later = Later(self, place);
            let state = &mut *lock(&self.state);
            if end.is_err() {
                running.end();
                state.give_up(place, registration, version);
                return Ok(());
            }
            running.is_installed();
            let part = state.part_of(job).ok_or_else(gone)?;
            let r = part.registration(registration).ok_or_else(gone)?;
            r.slots[0] = None;
            let waited = r.slots[1].replace(version);
            if let Some(v) = part.versions.get_mut(&version) {
                v.phase = Phase::Installed;
            }
            if let Some(i) = part.registrations.iter().position(|r| r.id == registration) {
                part.keep_installed(i, waited);
            }
            if let Some(old) = waited {
                part.leave_out(old);
                state.running_at(place).filter(|w| w.version == old).for_each(|w| w.end());
            }
        }
        // It is written down by now.
        lock(&self.state).broadcast(place, registration, false);
        Ok(())
    }

    /// `update()` and `unregister()`
    pub(super) fn wish(self: &Arc<Self>, place: &Place, what: &str, registration: &str, id: u32, whom: Whom) {
        let mut state = lock(&self.state);
        let part = state.parts.get_mut(place);
        let found = registration.parse().ok().and_then(|id| part?.registration(id).map(|r| (r.id, r.newest())));
        let Some((registration, newest)) = found else {
            drop(state);
            return match what {
                "unregister" => whom.tell("done", id, vec![String::new()]),
                _ => whom.tell("fail", id, vec!["InvalidStateError".into(), "the registration is gone".into()]),
            };
        };
        if what == "unregister" {
            if let Some(part) = state.parts.get_mut(place) {
                let scope = part.registration(registration).map(|r| {
                    r.gone = true;
                    r.scope.clone()
                });
                // It does not come back with the next start.
                if let Some(scope) = scope {
                    part.shelf.forget_registration(&scope);
                }
            }
            drop(state);
            self.write_down(place);
            whom.tell("done", id, vec!["1".into()]);
            return self.tend(place);
        }
        // Not by a worker that is not there yet: it would install itself for ever.
        let installs = matches!(&whom, Whom::Worker(w) if newest == Some(w.version) && state.parts.get(place).and_then(|p| p.versions.get(&w.version)).is_some_and(|v| v.phase == Phase::Installing));
        let job = if installs { None } else { state.job_for(place, registration) };
        drop(state);
        match job {
            Some(job) => self.queue(Job { asked: Some((whom, id)), ..job }),
            None => whom.tell("fail", id, vec!["InvalidStateError".into(), "there is no worker to be renewed".into()]),
        }
    }

    /// Looks for a newer script in a moment, for a page that was just opened.
    pub(super) fn look_later(self: &Arc<Self>, place: &Place, registration: u32) {
        let state = &mut *lock(&self.state);
        // Once for all pages that are opened until then.
        let known = state.errands.waiting().any(|e| e.looks_for(registration));
        if !known && state.errands.len() < MAX_ERRANDS {
            state.send_for(self, Errand::Look(place.clone(), registration), LOOK_DELAY);
        }
    }

    pub(super) fn look(self: &Arc<Self>, place: &Place, registration: u32) {
        let job = {
            let state = &mut *lock(&self.state);
            // Others may have looked, or the page may be gone already.
            let recent = |r: &mut Registration| r.moving || r.checked.elapsed().is_ok_and(|age| age < CHECK_EVERY);
            match state.parts.get_mut(place).and_then(|p| p.registration(registration)).map(recent) {
                Some(false) => state.job_for(place, registration),
                _ => None,
            }
        };
        if let Some(job) = job {
            self.queue(job);
        }
    }

    /// Does what has become possible: a version that waits takes over if no
    /// document uses the one before it, or it does not want to wait; a
    /// registration that was taken back ends.
    pub(super) fn tend(self: &Arc<Self>, place: &Place) {
        let mut ready = Vec::new();
        // Dropped without the lock.
        let mut _gone = None;
        {
            let _later = Later(self, place);
            let state = &mut *lock(&self.state);
            let Some(part) = state.parts.get_mut(place) else { return };
            let ends = |r: &&Registration| r.gone && r.slots[0].is_none() && !r.moving && !r.slots.iter().flatten().any(|v| part.uses(*v));
            let ends: Vec<u32> = part.registrations.iter().filter(ends).map(|r| r.id).collect();
            for r in part.registrations.iter().filter(|r| !r.gone && !r.moving) {
                // The browser has ended in the middle of it.
                if part.is_activating(r.slots[2]) {
                    ready.push(r.id);
                    continue;
                }
                let Some(waiting) = r.slots[1] else { continue };
                let skips = part.versions.get(&waiting).is_some_and(|v| v.skips);
                if skips || r.slots[2].is_none_or(|active| !part.uses(active)) {
                    ready.push(r.id);
                }
            }
            for id in &ready {
                if let Some(r) = part.registration(*id) {
                    r.moving = true;
                }
            }
            ends.into_iter().for_each(|id| state.remove(place, id));
            if state.parts.get(place).is_some_and(super::Part::is_empty) {
                _gone = state.parts.remove(place);
            }
        }
        // There are no more of them than registrations.
        let state = &mut *lock(&self.state);
        for id in ready {
            state.send_for(self, Errand::Activate(place.clone(), id), Duration::ZERO);
        }
    }

    /// The version that waits becomes the active one. What was begun before the
    /// browser had ended is done again.
    pub(super) fn activate(self: &Arc<Self>, place: &Place, registration: u32) {
        let version = {
            let _later = Later(self, place);
            let state = &mut *lock(&self.state);
            let Some(part) = state.parts.get_mut(place) else { return };
            let Some(r) = part.registration(registration) else { return };
            let [_, waiting, old] = r.slots;
            let begun = old.filter(|_| part.is_activating(old));
            if begun.is_none() {
                if let Some(r) = part.registration(registration) {
                    match waiting {
                        Some(new) => r.slots = [r.slots[0], None, Some(new)],
                        None => r.moving = false,
                    }
                }
            }
            let Some(new) = begun.or(waiting) else { return };
            if begun.is_none() {
                if let Some(v) = part.versions.get_mut(&new) {
                    v.phase = Phase::Activating;
                }
                // Its documents go over to the new one.
                let about = part.about(Some(new)).to_vec();
                for seat in part.seats.iter_mut().filter(|s| old.is_some() && s.controller == old) {
                    seat.controller = Some(new);
                    seat.post.tell("controller", 0, about.clone());
                }
                // Before its event, as that may clear away what the old one needs.
                if let Some(i) = part.registrations.iter().position(|r| r.id == registration) {
                    part.keep_installed(i, old);
                }
                if let Some(old) = old {
                    part.leave_out(old);
                }
            }
            part.tell_ready();
            state.broadcast(place, registration, false);
            // The old one ends by itself once it has nothing to do.
            new
        };
        if let Ok(running) = self.run(place, version) {
            // Whether that works makes no difference any more.
            if let Some(id) = running.begin(ServiceNote::new("activate", 0, Vec::new()), true) {
                let _ = running.settle(id);
            }
        }
        {
            let _later = Later(self, place);
            let state = &mut *lock(&self.state);
            // If the browser is closing, its event may not have come to its end.
            let closing = state.net.strong_count() == 0;
            if let Some(part) = state.parts.get_mut(place) {
                if let Some(v) = part.versions.get_mut(&version) {
                    v.phase = Phase::Activated;
                }
                if let Some(i) = part.registrations.iter().position(|r| r.id == registration) {
                    part.registrations[i].moving = false;
                    if !closing {
                        part.keep_installed(i, None);
                    }
                }
            }
        }
        lock(&self.state).broadcast(place, registration, false);
        self.turn.notify_all();
        // Another one may wait by now.
        self.tend(place);
    }
}

impl State {
    /// A look for a newer script of a registration.
    fn job_for(&self, place: &Place, registration: u32) -> Option<Job> {
        let part = self.parts.get(place)?;
        let r = part.registrations.iter().find(|r| r.id == registration && !r.gone)?;
        let v = part.versions.get(&r.newest()?)?;
        Some(Job {
            place: place.clone(),
            part: 0,
            scope: r.scope.clone(),
            url: v.url.clone(),
            module: v.module,
            via: r.via.clone(),
            page: None,
            space: v.space,
            asked: None,
        })
    }
}

impl super::Part {
    /// Has a registration be written down, with its versions that are installed, see
    /// [`Later`]. The scripts of `old` are of no use after that.
    fn keep_installed(&self, i: usize, old: Option<u32>) {
        let Some(r) = self.registrations.get(i).filter(|r| !r.gone) else { return };
        let [_, waiting, active] = r.slots;
        let find = |id: Option<u32>| id.and_then(|id| self.versions.get(&id));
        self.shelf.keep(r, find(active), find(waiting), old);
    }
}

fn path_of(url: &Url) -> String {
    url.path().to_owned()
}

/// The headers of a script that count for its worker.
fn kept_headers(all: Vec<(String, String)>) -> Vec<(String, String)> {
    let counts = |name: &str| ["content-security-policy", "content-security-policy-report-only", "referrer-policy"].iter().any(|n| name.eq_ignore_ascii_case(n));
    all.into_iter().filter(|(name, _)| counts(name)).collect()
}

/// Whether a script is still the same, byte for byte, with all it imports.
fn is_same(net: &Arc<Client>, page: &PageSecurity, job: &Job, old: &Scripts, new: &Script, stale: bool) -> bool {
    let old = lock(&old.0).clone();
    if old.get(job.url.as_str()).is_none_or(|s| s.text != new.text) {
        return false;
    }
    let fresh = stale || job.via == "none";
    old.iter().filter(|(url, _)| *url != job.url.as_str()).all(|(url, script)| {
        let kind = match () {
            () if !job.module => WorkerScriptKind::Import,
            () if script.mime.contains("json") => WorkerScriptKind::JsonImport,
            () => WorkerScriptKind::ModuleImport,
        };
        // One that is not to be had now is no reason for a new version.
        fetch_import(net, page, kind, url, fresh, MAX_SCRIPT).map_or(true, |now| now.text == script.text)
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn slashes_cannot_be_masked() {
        let odd = |url: &str| is_odd(&Url::parse(url).unwrap());
        assert!(odd("https://a.test/x%2Fy") && odd("https://a.test/x%5cy"));
        assert!(!odd("https://a.test/x/y?z=%2f"));
    }
}
