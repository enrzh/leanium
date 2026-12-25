//! Requests of a page whose process has no network, on both sides of the
//! connection to the browser.
//!
//! In the page process [`Judge::fetch_through`] names who is asked; from then
//! on [`super::run`] hands every request for `http` and `https` to that. In the
//! browser [`Judge::fetch`] takes such a request and does everything with what
//! the browser knows of the document: origin, CORS, cookies, partition,
//! address space, the policies of the response. A page process that is taken
//! over gets no more than its document may have.

use std::sync::OnceLock;

use lean_js::{FetchCache, FetchRedirect};
use lean_net::Response;
use lean_ipc::want::{Got, Want, MAX_BODY_BACK, MAX_SENT, MAX_SMALL, MAX_URL};

use super::*;
use crate::security::Judge;

/// Longest a request may take.
const PATIENCE: Duration = Duration::from_secs(60);

const DESTINATIONS: [Destination; 10] = [
    Destination::Script, Destination::Module, Destination::Style, Destination::Image, Destination::Font, Destination::Media,
    Destination::Object, Destination::Connect, Destination::Worker, Destination::WorkerImport,
];
const MODES: [RequestMode; 3] = [RequestMode::NoCors, RequestMode::Cors, RequestMode::SameOrigin];
const CREDENTIALS: [Credentials; 3] = [Credentials::Omit, Credentials::SameOrigin, Credentials::Include];
const TAINTINGS: [Tainting; 3] = [Tainting::Basic, Tainting::Cors, Tainting::Opaque];
const CACHES: [FetchCache; 6] = [
    FetchCache::Default, FetchCache::NoStore, FetchCache::Reload, FetchCache::NoCache, FetchCache::ForceCache, FetchCache::OnlyIfCached,
];
const REDIRECTS: [FetchRedirect; 3] = [FetchRedirect::Follow, FetchRedirect::Error, FetchRedirect::Manual];
/// After "that of the document".
const POLICIES: [ReferrerPolicy; 8] = [
    ReferrerPolicy::NoReferrer, ReferrerPolicy::NoReferrerWhenDowngrade, ReferrerPolicy::SameOrigin, ReferrerPolicy::Origin,
    ReferrerPolicy::StrictOrigin, ReferrerPolicy::OriginWhenCrossOrigin, ReferrerPolicy::StrictOriginWhenCrossOrigin,
    ReferrerPolicy::UnsafeUrl,
];

fn code<T: PartialEq>(all: &[T], one: &T) -> u8 {
    all.iter().position(|a| a == one).unwrap_or(0) as u8
}

fn of<T: Copy>(all: &[T], code: u8) -> Result<T, String> {
    all.get(usize::from(code)).copied().ok_or_else(|| "an impossible request".to_owned())
}

/// Asks the browser, and waits for what it says: the head and the body.
type Ask = Box<dyn Fn(Want) -> Result<(Got, Vec<u8>), String> + Send + Sync>;

/// One process shows one document.
static BROKER: OnceLock<(Origin, Ask)> = OnceLock::new();

impl Judge {
    /// For a process without a network: the requests of this document, and of
    /// what has the same origin, go to `ask` from now on.
    pub fn fetch_through(&self, ask: impl Fn(Want) -> Result<(Got, Vec<u8>), String> + Send + Sync + 'static) {
        // The first one stays.
        let _ = BROKER.set((self.security.origin.clone(), Box::new(ask)));
    }

    /// In the browser: fetches what the page process of this document wants,
    /// and returns what it may have.
    pub fn fetch(&self, want: Want) -> Result<(Got, Vec<u8>), String> {
        let url = Url::parse(&want.url).map_err(|e| e.to_string())?;
        if !matches!(url.scheme(), "http" | "https") {
            return Err("the URL is not allowed".into());
        }
        let destination = of(&DESTINATIONS, want.destination)?;
        let mut request = SubresourceRequest::new(url, destination);
        request.mode = of(&MODES, want.mode)?;
        request.credentials = of(&CREDENTIALS, want.credentials)?;
        // What only `fetch` and `XMLHttpRequest` can choose. Elements ask with
        // `GET` and nothing else, or other sites would get with the user's
        // cookies what no page can send them.
        if destination == Destination::Connect {
            request.method = want.method;
            request.headers = want.headers;
            request.body = want.body;
        }
        match destination {
            Destination::Module | Destination::Font if request.mode == RequestMode::NoCors => request.mode = RequestMode::Cors,
            Destination::Worker => request.mode = RequestMode::SameOrigin,
            _ => {}
        }
        if destination == Destination::Style {
            request.accept = "text/css,*/*;q=0.1";
        }
        request.integrity = want.integrity;
        request.nonce = want.nonce;
        request.parser_inserted = want.parser_inserted;
        request.of_sheet = want.of_sheet;
        request.referrer_policy = want.referrer_policy.checked_sub(1).and_then(|i| POLICIES.get(usize::from(i)).copied());
        let options = FetchOptions {
            redirect: of(&REDIRECTS, want.redirect)?,
            cache: of(&CACHES, want.cache)?,
            referrer: want.referrer,
            ..FetchOptions::default()
        };
        let timeout = Duration::from_millis(u64::from(want.timeout_ms)).min(PATIENCE);
        let max = (want.max_bytes as usize).min(MAX_BODY_BACK);
        // The page hears of refusals in its own process, not here.
        let page = self.security.silent();
        let done = run(&self.client, &page, &request, timeout, max, None, Some(options))
            .map_err(|failure| failure.tell(&page, &request))?;

        let (tainting, redirected, exposed) = (done.tainting, done.redirected, done.exposed.clone());
        // What script is to read is cut here, not where script runs.
        let mut response = if destination == Destination::Connect { done.filtered() } else { done.into_internal() };
        response.headers.retain(|(k, _)| !k.eq_ignore_ascii_case("set-cookie") && !k.eq_ignore_ascii_case("set-cookie2"));
        // A document or data of another site has no business in this process,
        // even as a picture that does not show.
        let data = ["html", "xml", "json"].iter().any(|kind| response.mime.ends_with(kind));
        if tainting == Tainting::Opaque && data {
            response.body.clear();
        }
        if response.body.len() > max {
            return Err("the response is too large".into());
        }
        let got = Got {
            status: response.status,
            headers: response.headers,
            final_url: response.final_url,
            mime: response.mime,
            charset: response.charset,
            tainting: code(&TAINTINGS, &tainting),
            redirected,
            exposed,
            length: response.body.len() as u32,
        };
        Ok((got, response.body))
    }
}

/// In the page process: whether requests go to the browser.
pub(super) fn installed() -> bool {
    BROKER.get().is_some()
}

/// Has the browser make a request. The rules that only the page process knows,
/// policies from `<meta>` among them, are applied here.
pub(super) fn through(
    page: &PageSecurity,
    request: &SubresourceRequest,
    options: &FetchOptions,
    id: Option<u32>,
    (timeout, max_bytes): (Duration, usize),
    sink: Option<&mut dyn FnMut(Part) -> bool>,
) -> Result<SubresourceResponse, Failure> {
    let Some((origin, ask)) = BROKER.get() else { return refuse("there is no network") };
    // The browser judges by the document of the tab. A frame with another
    // origin must not borrow it.
    if page.origin != *origin {
        return refuse("frames of another origin cannot load yet");
    }
    let subject = CspSubject {
        nonce: &request.nonce,
        integrity: request.integrity.first().map_or("", String::as_str),
        parser_inserted: request.parser_inserted,
        redirected_from: None,
        of_sheet: request.of_sheet,
    };
    page.check_url(request.destination.csp(), &request.url, subject).map_err(Failure::Refused)?;
    // The browser ends the connection for what is longer than it takes.
    let long = [request.url.as_str().len(), options.referrer.as_ref().map_or(0, String::len)].iter().any(|n| *n > MAX_URL)
        || request.body.len() > MAX_SENT
        || request.method.len() > 64
        || request.nonce.len() > MAX_SMALL
        || request.integrity.iter().any(|i| i.len() > MAX_SMALL);
    if long {
        return refuse("the request is too large to be sent from here");
    }
    let want = Want {
        url: request.url.to_string(),
        destination: code(&DESTINATIONS, &request.destination),
        mode: code(&MODES, &request.mode),
        credentials: code(&CREDENTIALS, &request.credentials),
        method: request.method.clone(),
        headers: request.headers.clone(),
        body: request.body.clone(),
        integrity: request.integrity.clone(),
        nonce: request.nonce.clone(),
        parser_inserted: request.parser_inserted,
        of_sheet: request.of_sheet,
        referrer_policy: request.referrer_policy.map_or(0, |p| code(&POLICIES, &p) + 1),
        referrer: options.referrer.clone(),
        cache: code(&CACHES, &options.cache),
        redirect: code(&REDIRECTS, &options.redirect),
        timeout_ms: u32::try_from(timeout.as_millis()).unwrap_or(u32::MAX),
        max_bytes: u32::try_from(max_bytes).unwrap_or(u32::MAX),
    };
    let (got, body) = ask(want).map_err(Failure::Network)?;
    let tainting = of(&TAINTINGS, got.tainting).map_err(Failure::Network)?;
    let response = Response {
        status: got.status,
        headers: got.headers,
        body,
        final_url: got.final_url,
        mime: got.mime,
        charset: got.charset,
    };
    let result = SubresourceResponse { response, tainting, redirected: got.redirected, exposed: got.exposed };
    let unfollowed = options.redirect == FetchRedirect::Manual && tainting == Tainting::Opaque;
    page.note_response(request.destination, id, &result, &result.response.final_url, unfollowed);
    if let Some(sink) = sink {
        sink(Part::Head(result.clone()));
    }
    Ok(result)
}
