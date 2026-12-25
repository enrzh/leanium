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

        let hidden = done.tainting == Tainting::Opaque;
        let tainting = done.tainting;
        let (redirected, exposed) = if hidden { (false, Vec::new()) } else { (done.redirected, done.exposed.clone()) };
        // What script is to read is cut here, not where script runs.
        let mut response = if destination == Destination::Connect { done.filtered() } else { done.into_internal() };
        response.headers.retain(|(k, _)| !k.eq_ignore_ascii_case("set-cookie") && !k.eq_ignore_ascii_case("set-cookie2"));
        if hidden && destination != Destination::Connect {
            response = needed(response, destination, request.url.as_str());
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

/// What a page process has to know of a response that the page cannot read:
/// whether it is there, and what it draws, plays or runs. A document or data
/// of another site has no business in that process, even as a picture that does
/// not show, nor has the address that a redirect leads to. References in a
/// style sheet are relative to the one that was asked for, then.
fn needed(response: Response, destination: Destination, asked: &str) -> Response {
    let fits = fits(&response, destination);
    let status = match response.status {
        206 if destination == Destination::Media => 206,
        200..=299 => 200,
        _ => 404,
    };
    // A part of a film is of no use without its place.
    let kept = |name: &str| status == 206 && fits && name.eq_ignore_ascii_case("content-range");
    let headers = response.headers.into_iter().filter(|(name, _)| kept(name)).collect();
    let (body, mime, charset) = if fits { (response.body, response.mime, response.charset) } else { Default::default() };
    Response { status, headers, body, final_url: asked.to_owned(), mime, charset }
}

/// Whether the type of a response is one for this destination.
fn fits(response: &Response, destination: Destination) -> bool {
    let said = declared_type(&response.headers);
    let body = &response.body;
    // Without a type, text that is neither markup nor JSON may be meant.
    let text = || {
        let first = body.iter().find(|b| !b.is_ascii_whitespace());
        said.is_none() && !matches!(first, Some(b'{' | b'[' | b'<')) && lean_net::compute_mime(None, false, body) == "text/plain"
    };
    let is = |kinds: &[&str]| {
        let nosniff = combined(response, "x-content-type-options").is_some_and(|v| v.to_ascii_lowercase().contains("nosniff"));
        let mut kind = lean_net::compute_mime(response.header("content-type"), nosniff, body);
        if !nosniff && kind.ends_with("/octet-stream") {
            kind = lean_net::compute_mime(None, true, body);
        }
        kinds.iter().any(|k| kind.starts_with(k))
    };
    match destination {
        Destination::Script => said.as_deref().is_some_and(is_javascript) || text(),
        Destination::WorkerImport => said.as_deref().is_some_and(is_javascript),
        Destination::Style => said.as_deref() == Some("text/css") || text(),
        Destination::Image | Destination::Object => is(&["image/"]),
        Destination::Media => is(&["audio/", "video/", "application/ogg"]),
        // These come with CORS or from the same origin, or script reads them.
        Destination::Module | Destination::Font | Destination::Connect | Destination::Worker => false,
    }
}

/// In the page process: whether requests go to the browser.
pub(super) fn installed() -> bool {
    BROKER.get().is_some()
}

/// Has the browser make a request. The rules that only the page process knows,
/// what a frame or a worker has set for itself among them, are applied here, in
/// the same order as in [`super::run`]. The browser judges all of it once more by
/// what it knows itself, HSTS included, and by the `<meta>` policies that it was
/// told of (`security::meta`), so nothing here allows more than it does.
pub(super) fn through(
    client: &Client,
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
    // Upgraded here, too, as the policies are asked about what it becomes.
    // The client here has no profile, so it does not know which hosts want it.
    let mut url = request.url.clone();
    upgrade(client, page, &mut url, request.destination)?;
    let subject = CspSubject {
        nonce: &request.nonce,
        integrity: request.integrity.first().map_or("", String::as_str),
        parser_inserted: request.parser_inserted,
        redirected_from: None,
        of_sheet: request.of_sheet,
    };
    page.check_url(request.destination.csp(), &url, subject).map_err(Failure::Refused)?;
    // The browser ends the connection for what is longer than it takes.
    let long = [url.as_str().len(), options.referrer.as_ref().map_or(0, String::len)].iter().any(|n| *n > MAX_URL)
        || request.body.len() > MAX_SENT
        || request.method.len() > 64
        || request.nonce.len() > MAX_SMALL
        || request.integrity.iter().any(|i| i.len() > MAX_SMALL);
    if long {
        return refuse("the request is too large to be sent from here");
    }
    let want = Want {
        url: url.to_string(),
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
        // The browser may not know that of the document, if a `<meta>` has set it.
        referrer_policy: code(&POLICIES, &request.referrer_policy.unwrap_or(page.referrer_policy)) + 1,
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

#[cfg(test)]
mod tests {
    use super::*;

    fn response(status: u16, kind: &str, body: &[u8]) -> Response {
        let mut headers = vec![("Location".to_owned(), "https://b.test/user/7".to_owned()), ("Content-Range".to_owned(), "bytes 0-1/9".to_owned())];
        if !kind.is_empty() {
            headers.push(("Content-Type".to_owned(), kind.to_owned()));
        }
        Response { status, headers, body: body.to_vec(), final_url: "https://b.test/user/7".into(), mime: kind.to_owned(), charset: None }
    }

    #[test]
    fn only_what_fits_reaches_the_page_process() {
        use Destination::*;
        const PNG: &[u8] = b"\x89PNG\r\n\x1a\n";
        let cases: [(Destination, &str, &[u8], bool); 21] = [
            (Script, "text/javascript; charset=utf-8", b"a()", true),
            (Script, "", b"a()", true),
            (Script, "", b" {\"a\": 1}", false),
            (Script, "", b"<p>secret", false),
            (Script, "text/plain", b"secret", false),
            (Script, "application/json", b"[1]", false),
            (Script, "text/html", b"<p>", false),
            (WorkerImport, "text/javascript", b"a()", true),
            (Style, "text/css", b"p {}", true),
            (Style, "text/plain", b"p {}", false),
            (Image, "image/png", PNG, true),
            (Image, "image/svg+xml", b"<svg/>", true),
            (Image, "application/octet-stream", PNG, true),
            (Image, "", PNG, true),
            (Image, "text/html", PNG, false),
            (Image, "text/csv", b"a,b", false),
            (Image, "", b"secret", false),
            (Object, "application/pdf", b"%PDF-", false),
            (Media, "video/mp4", b"..", true),
            (Media, "application/json", b"{}", false),
            (Font, "font/woff2", b"..", false),
        ];
        for (destination, kind, body, want) in cases {
            let got = needed(response(200, kind, body), destination, "https://b.test/me");
            assert_eq!(!got.body.is_empty(), want, "{destination:?} {kind} {body:?}");
            assert_eq!((got.final_url.as_str(), got.headers.len()), ("https://b.test/me", 0));
            assert!(want || got.mime.is_empty());
        }
    }

    /// What the page process asks for over http is judged as what it becomes: a
    /// host that wants https is of another origin than an insecure page.
    #[test]
    fn hosts_that_want_https() {
        let judge = |page: &str| {
            let client = std::sync::Arc::new(Client::new(lean_net::ClientConfig::default()));
            client.profile().hsts_note(&Url::parse("https://a.test/").unwrap(), "max-age=100");
            let security = PageSecurity::new(&Url::parse(page).unwrap(), &[], None);
            Judge { security, client }
        };
        let want = |destination, mode| Want {
            url: "http://a.test/x".into(),
            destination: code(&DESTINATIONS, &destination),
            mode: code(&MODES, &mode),
            method: "GET".into(),
            timeout_ms: 1000,
            max_bytes: 1000,
            ..Want::default()
        };
        // Both are refused before anything is sent.
        let why = judge("http://a.test/").fetch(want(Destination::Connect, RequestMode::SameOrigin)).unwrap_err();
        assert!(why.contains("another origin"), "{why}");
        // A secure page does not learn that the host is known.
        let why = judge("https://c.test/").fetch(want(Destination::Connect, RequestMode::Cors)).unwrap_err();
        assert!(why.contains("mixed content"), "{why}");
    }

    /// The browser refuses by itself what a `<meta>` forbids, also if the page
    /// process asks for it nevertheless.
    #[test]
    fn a_meta_policy_holds_against_the_page_process() {
        let client = std::sync::Arc::new(Client::new(lean_net::ClientConfig::default()));
        let mut judge = Judge { security: PageSecurity::new(&Url::parse("https://a.test/").unwrap(), &[], None), client };
        let want = |url: &str| Want {
            url: url.into(),
            destination: code(&DESTINATIONS, &Destination::Script),
            mode: code(&MODES, &RequestMode::NoCors),
            timeout_ms: 1000,
            max_bytes: 1000,
            ..Want::default()
        };
        // All are refused before anything is sent.
        let why = judge.fetch(want("http://b.test/x.js")).unwrap_err();
        assert!(why.contains("mixed content"), "{why}");
        judge.restrict(&lean_ipc::want::Meta::Policy("script-src 'self'; upgrade-insecure-requests".into()));
        for url in ["https://b.test/x.js", "http://b.test/x.js"] {
            let why = judge.fetch(want(url)).unwrap_err();
            assert!(why.contains("content security policy"), "{url}: {why}");
        }
    }

    #[test]
    fn a_status_only_says_whether_it_is_there() {
        let status = |status, destination| needed(response(status, "video/mp4", b".."), destination, "https://b.test/").status;
        assert_eq!([200, 201, 206, 302, 403, 500].map(|s| status(s, Destination::Image)), [200, 200, 200, 404, 404, 404]);
        let part = needed(response(206, "video/mp4", b".."), Destination::Media, "https://b.test/");
        assert_eq!((part.status, part.headers.len()), (206, 1));
        assert_eq!(part.header("content-range"), Some("bytes 0-1/9"));
    }
}
