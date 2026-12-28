//! The event `fetch`: requests of documents, and for documents, that a service
//! worker may answer.

use std::sync::Arc;
use std::time::{Duration, Instant};

use lean_js::{FetchCache, FetchOptions, FetchRedirect, ServiceNote};
use lean_net::{compute_mime, parse_content_type, AddressSpace, CancelHandle, Client, Response};
use lean_style::Url;

use super::keeper::Running;
use super::shelf::Veil;
use super::{hub, is_eligible, lock, Hub, Phase, Place};
use crate::security::{asks_for, Credentials, Destination, Embedding, Initiator, Origin, PageSecurity, RequestMode, SubresourceRequest, Tainting};

/// A worker has so long to begin an answer, before the network is asked.
const PATIENCE: Duration = Duration::from_secs(20);
/// And so long for a version that is being activated.
const ACTIVATION: Duration = Duration::from_secs(10);
/// Larger bodies are not for script.
const MAX_BODY: usize = 32 << 20;
/// Bytes of a body that are given out at once.
const PIECE: usize = 1 << 20;

const REFUSED: &str = "the service worker has answered with an error";

/// A request of a document that has passed the checks before it is sent.
pub(crate) struct Asked<'a> {
    pub request: &'a SubresourceRequest,
    pub options: &'a FetchOptions,
    pub url: &'a Url,
    pub method: &'a str,
    pub headers: &'a [(String, String)],
    pub body: &'a [u8],
    pub referrer: Option<&'a Url>,
    pub until: Instant,
    pub cancel: Option<&'a CancelHandle>,
}

/// The answer of a service worker.
pub(crate) struct Reply {
    /// Without a body.
    pub head: Response,
    pub tainting: Tainting,
    pub redirected: bool,
    /// It is a redirect that was not followed.
    pub moved: bool,
    pub body: Body,
}

/// A body that is here, or that the worker still sends.
pub(crate) enum Body {
    /// One that nobody may read, and how much of it was given out.
    Veiled(Arc<Veil>, usize),
    Arriving(Arriving),
}

impl Body {
    /// The next bytes. `None` at the end.
    pub fn next(&mut self) -> Option<Result<Vec<u8>, String>> {
        match self {
            Body::Veiled(veil, at) => {
                let piece = veil.body.get(*at..)?.chunks(PIECE).next()?;
                *at += piece.len();
                Some(Ok(piece.to_vec()))
            }
            Body::Arriving(a) => a.running.piece(a.id, Instant::now() + a.patience, a.cancel.as_ref()),
        }
    }
}

/// Tells the worker when nobody wants the rest.
pub(crate) struct Arriving {
    running: Arc<Running>,
    id: u32,
    cancel: Option<CancelHandle>,
    patience: Duration,
}

impl Drop for Arriving {
    fn drop(&mut self) {
        self.running.leave(self.id);
    }
}

/// What a worker did with a request.
enum End {
    /// It does not want to answer.
    Passed,
    /// It may have wanted to, but took too long, was ended, or its answer is
    /// more than there is room for here.
    Lost,
    /// It has answered with an error, or with what is no answer to this. That is
    /// what the document gets.
    Failed,
    Reply(Reply),
}

/// Whether a service worker answers requests of a document, and may get a body of so many
/// bytes. It may still leave one to the network.
pub(crate) fn may_answer(page: &PageSecurity, bytes: usize) -> bool {
    let Some(guest) = page.guest().filter(|_| bytes <= MAX_BODY) else { return false };
    let state = lock(&guest.hub.state);
    let seat = state.parts.get(&guest.place).and_then(|part| part.seats.iter().find(|s| s.id == guest.id));
    seat.is_some_and(|seat| seat.controller.is_some())
}

/// Asks the service worker of a document. `None` leads to the network.
///
/// # Errors
///
/// If the worker has answered with an error, or if the request may have had an
/// effect already, so that it must not be sent again.
pub(crate) fn ask(page: &PageSecurity, asked: &Asked) -> Result<Option<Reply>, String> {
    let Some(guest) = page.guest().filter(|g| g.origin == *page.origin()) else { return Ok(None) };
    let is_event_stream = asked.headers.iter().any(|(k, v)| k.eq_ignore_ascii_case("accept") && v.contains("text/event-stream"));
    let has_name = !asked.url.username().is_empty() || asked.url.password().is_some();
    if !matches!(asked.url.scheme(), "http" | "https") || is_event_stream || has_name || asked.body.len() > MAX_BODY {
        return Ok(None);
    }
    let controller = || {
        let state = lock(&guest.hub.state);
        let seat = state.parts.get(&guest.place)?.seats.iter().find(|s| s.id == guest.id)?;
        seat.controller
    };
    let Some(running) = controller().and_then(|version| guest.hub.awake(&guest.place, version, asked.until, asked.cancel)) else {
        return Ok(None);
    };
    let (request, options) = (asked.request, asked.options);
    let mut url = asked.url.clone();
    url.set_fragment(None);
    let mode = match request.mode {
        RequestMode::NoCors => "no-cors",
        RequestMode::Cors => "cors",
        RequestMode::SameOrigin => "same-origin",
    };
    let credentials = match request.credentials {
        Credentials::Omit => "omit",
        Credentials::SameOrigin => "same-origin",
        Credentials::Include => "include",
    };
    let redirect = match options.redirect {
        FetchRedirect::Follow => "follow",
        FetchRedirect::Error => "error",
        FetchRedirect::Manual => "manual",
    };
    let cache = match options.cache {
        FetchCache::Default => "default",
        FetchCache::NoStore => "no-store",
        FetchCache::Reload => "reload",
        FetchCache::NoCache => "no-cache",
        FetchCache::ForceCache => "force-cache",
        FetchCache::OnlyIfCached => "only-if-cached",
    };
    let destination = match request.destination {
        Destination::Script | Destination::Module | Destination::WorkerImport => "script",
        Destination::Style => "style",
        Destination::Image => "image",
        Destination::Font => "font",
        Destination::Media => "video",
        Destination::Object => "object",
        Destination::Connect => "",
        Destination::AudioWorklet => "audioworklet",
        Destination::Worker => "worker",
    };
    let referrer = asked.referrer.map(|r| {
        let mut r = r.clone();
        r.set_fragment(None);
        String::from(r)
    });
    let mut texts: Vec<String> = [url.as_str(), asked.method, mode, credentials, redirect, cache, destination].map(str::to_owned).into();
    texts.extend([referrer.unwrap_or_default(), options.referrer_policy.clone(), request.integrity.join(" "), guest.id.clone()]);
    texts.extend([String::new(), String::new()]);
    if !asked.headers.iter().any(|(k, _)| k.eq_ignore_ascii_case("accept")) {
        texts.extend(["accept".to_owned(), request.accept.to_owned()]);
    }
    texts.extend(asked.headers.iter().flat_map(|(k, v)| [k.clone(), v.clone()]));
    let is_safe = matches!(asked.method, "GET" | "HEAD");
    let note = ServiceNote { body: Some(asked.body.to_vec()).filter(|b| !b.is_empty()), ..ServiceNote::new("fetch", 0, texts) };
    let ranged = asked.headers.iter().any(|(k, _)| k.eq_ignore_ascii_case("range"));
    let takes = |kind: &str, redirected: bool| {
        let typed = match kind {
            "opaque" => request.mode == RequestMode::NoCors,
            "cors" => request.mode != RequestMode::SameOrigin,
            "opaqueredirect" => options.redirect == FetchRedirect::Manual,
            _ => true,
        };
        typed && (!redirected || options.redirect == FetchRedirect::Follow)
    };
    match exchange(&guest.hub, &running, note, &url, (asked.until, asked.cancel), &takes) {
        // A redirect that the document wants to see as such: this has no way to
        // tell it so, but the network has.
        End::Reply(r) if r.moved => match is_safe {
            true => Ok(None),
            false => Err("the service worker passes on a redirect".to_owned()),
        },
        // The player here that wants a part has no use for all of it.
        End::Reply(r) if is_safe && request.destination == Destination::Media && ranged && r.head.status == 200 && r.tainting != Tainting::Opaque => Ok(None),
        End::Reply(reply) => Ok(Some(reply)),
        End::Passed => Ok(None),
        End::Lost if is_safe => Ok(None),
        End::Lost => Err("the service worker did not answer".to_owned()),
        End::Failed => Err(REFUSED.to_owned()),
    }
}

/// Asks the service worker whose scope a document is in for that. `None` leads
/// to the network, an error to no document.
pub(crate) fn ask_document(
    client: &Arc<Client>,
    url: &Url,
    frame: Option<&Embedding>,
    by: Option<&Initiator>,
    cancel: &CancelHandle,
    until: Instant,
) -> Option<Result<(Reply, AddressSpace), String>> {
    let has_name = !url.username().is_empty() || url.password().is_some();
    if has_name || !is_eligible(url, frame.map(|f| &*f.framing)) {
        return None;
    }
    let origin = Origin::of(url);
    let (site, asker) = asks_for(&origin, frame, by)?;
    let place = Place { origin: origin.to_string(), site };
    let hub = hub(client);
    let mut bare = url.clone();
    bare.set_fragment(None);
    let (version, space, begun) = {
        // Dropped without the lock.
        let _gone;
        let mut state = hub.open(client.profile(), &place, frame.map(|f| &f.framing));
        let part = state.parts.get_mut(&place)?;
        let found = part.matching(&bare).and_then(|r| r.slots[2]).and_then(|v| part.versions.get(&v));
        // A public page does not reach what is more private, not even here.
        let found = found.filter(|v| asker <= v.space).map(|v| (v.id, v.space, v.phase == Phase::Activating));
        if part.is_empty() {
            _gone = state.parts.remove(&place);
        }
        found?
    };
    if begun {
        // It may have been cut off by the end of the browser.
        hub.tend(&place);
    }
    let running = hub.awake(&place, version, until, Some(cancel))?;
    let referrer = by.filter(|i| i.origin == origin).map(|i| {
        let mut url = i.url.clone();
        url.set_fragment(None);
        String::from(url)
    });
    let destination = if frame.is_some() { "iframe" } else { "document" };
    let mut texts: Vec<String> = [bare.as_str(), "GET", "navigate", "include", "manual", "default", destination].map(str::to_owned).into();
    texts.extend([referrer.unwrap_or_default(), String::new(), String::new(), String::new(), String::new(), String::new()]);
    texts.extend(["accept", "text/html,application/xhtml+xml,application/xml;q=0.9,*/*;q=0.8"].map(str::to_owned));
    let takes = |kind: &str, redirected: bool| kind != "opaque" && !redirected;
    match exchange(&hub, &running, ServiceNote::new("fetch", 0, texts), &bare, (until, Some(cancel)), &takes) {
        End::Reply(mut reply) => {
            // A redirect leads on from where it was found.
            let base = Url::parse(&reply.head.final_url).unwrap_or(bare);
            if let Some((_, to)) = reply.head.headers.iter_mut().find(|(k, _)| k == "location") {
                if let Ok(next) = base.join(to) {
                    *to = next.into();
                }
            }
            // Whatever it was made of, this is what was asked for.
            reply.head.final_url = url.to_string();
            Some(Ok((reply, space)))
        }
        End::Passed | End::Lost => None,
        End::Failed => Some(Err(REFUSED.to_owned())),
    }
}

impl Hub {
    /// The worker of a version that listens to `fetch`, started if it does not
    /// run. Waits until it is activated.
    fn awake(self: &Arc<Self>, place: &Place, version: u32, until: Instant, cancel: Option<&CancelHandle>) -> Option<Arc<Running>> {
        let until = until.min(Instant::now() + ACTIVATION);
        let mut state = lock(&self.state);
        loop {
            let v = state.parts.get(place)?.versions.get(&version).filter(|v| v.hears)?;
            if v.phase == Phase::Activated {
                drop(state);
                return self.run(place, version).ok();
            }
            let left = until.saturating_duration_since(Instant::now());
            if left.is_zero() || cancel.is_some_and(CancelHandle::is_cancelled) {
                return None;
            }
            state = match self.turn.wait_timeout(state, left.min(Duration::from_millis(100))) {
                Ok((state, _)) => state,
                Err(e) => e.into_inner().0,
            };
        }
    }
}

/// Tells a worker of a request and waits for the start of its answer. `takes`
/// says whether one of a type, which may have been redirected, can be used.
fn exchange(
    hub: &Hub,
    running: &Arc<Running>,
    note: ServiceNote,
    url: &Url,
    (until, cancel): (Instant, Option<&CancelHandle>),
    takes: &dyn Fn(&str, bool) -> bool,
) -> End {
    // Without it, nothing has happened.
    let Some(id) = running.begin(note, true) else { return End::Passed };
    let arriving = Arriving { running: running.clone(), id, cancel: cancel.cloned(), patience: 3 * PATIENCE };
    let Some(texts) = running.answer(id, until.min(Instant::now() + PATIENCE), cancel) else { return End::Lost };
    let Some(texts) = texts else { return End::Failed };
    let [status, _, kind, veil, source, redirected, headers @ ..] = texts.as_slice() else { return End::Passed };
    let status = status.parse().unwrap_or(0);
    // Where it came from is on record here. What is not has been made by the
    // worker, or was in a cache: it is from the address that was asked for.
    let source = source.parse().ok().and_then(|id| running.source(id));
    let mut redirected = redirected == "1";
    let (mut from, mut tainting) = (url.to_string(), if kind == "cors" { Tainting::Cors } else { Tainting::Basic });
    let mut moved = None;
    if let Some(source) = source {
        (from, tainting, moved) = (source.url, source.tainting, source.moved);
        redirected |= source.redirected;
    }
    let real = if kind != "opaque" && tainting == Tainting::Cors { "cors" } else { kind.as_str() };
    if !takes(real, redirected) {
        return End::Failed;
    }
    if kind == "opaque" {
        // Script has only passed on a name for it.
        let found = match veil.parse() {
            Ok(id) => running.veil(id),
            Err(_) => hub.shelf(&running.place).and_then(|shelf| shelf.veiled(veil)).map(Arc::new),
        };
        let Some(veil) = found else { return End::Lost };
        let Veil { status, url, headers, body } = &*veil;
        let head = head_of(*status, url.clone(), headers.clone(), body);
        return End::Reply(Reply { head, tainting: Tainting::Opaque, redirected: false, moved: false, body: Body::Veiled(veil.clone(), 0) });
    }
    if kind == "opaqueredirect" {
        // One from a cache, or from long ago, leads nowhere.
        let Some((status, headers)) = moved else { return End::Failed };
        let headers = headers.into_iter().map(|(k, v)| (k.to_ascii_lowercase(), v)).collect();
        return End::Reply(Reply { head: head_of(status, from, headers, &[]), tainting: Tainting::Opaque, redirected: false, moved: true, body: Body::Arriving(arriving) });
    }
    if !matches!(kind.as_str(), "basic" | "cors" | "default") || !(200..600).contains(&status) {
        return End::Failed;
    }
    let headers: Vec<(String, String)> = headers.chunks_exact(2).map(|p| (p[0].to_ascii_lowercase(), p[1].clone())).collect();
    End::Reply(Reply { head: head_of(status, from, headers, &[]), tainting, redirected, moved: false, body: Body::Arriving(arriving) })
}

/// The head of a response, as the network would give it.
fn head_of(status: u16, final_url: String, mut headers: Vec<(String, String)>, start: &[u8]) -> Response {
    // The body is not packed any more, whatever was said of it.
    headers.retain(|(name, _)| !matches!(name.as_str(), "content-encoding" | "content-length" | "set-cookie" | "set-cookie2"));
    let find = |name: &str| headers.iter().find(|(k, _)| k == name).map(|(_, v)| v.as_str());
    let nosniff = find("x-content-type-options").is_some_and(|v| v.trim().eq_ignore_ascii_case("nosniff"));
    let said = find("content-type");
    let mime = compute_mime(said, nosniff, start);
    let charset = said.and_then(|said| parse_content_type(said).1);
    Response { status, headers, body: Vec::new(), final_url, mime, charset }
}
