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

use lean_ipc::frame_want::{Framed, MAX_SANDBOX, MAX_SANDBOXES, UNKNOWN};
use lean_js::{FetchCache, FetchRedirect};
use lean_net::Response;
use lean_ipc::want::{Got, Want, MAX_BODY_BACK, MAX_FORM, MAX_SENT, MAX_SMALL, MAX_UPLOAD, MAX_URL};

use super::*;
use crate::security::frame::Embedding;
use crate::security::Judge;
use crate::session::Navigation;

/// Longest a request may take.
const PATIENCE: Duration = Duration::from_secs(60);

const DESTINATIONS: [Destination; 11] = [
    Destination::Script, Destination::Module, Destination::Style, Destination::Image, Destination::Font, Destination::Media,
    Destination::Object, Destination::Connect, Destination::Worker, Destination::WorkerImport, Destination::AudioWorklet,
];
// Additional destination codes distinguish uses with the same policy.
// The browser supplies the actual header values, never the page process.
const DETAILS: &[(Destination, &str)] = &[
    (Destination::Media, "audio"), (Destination::Media, "video"), (Destination::Media, "track"),
    (Destination::Object, "object"), (Destination::Object, "embed"),
    (Destination::Worker, "sharedworker"), (Destination::Connect, "json"),
];

fn destination_code(request: &SubresourceRequest) -> u8 {
    let extra = DETAILS.iter().position(|&(d, name)| request.destination == d && request.detail == Some(name));
    match extra {
        Some(i) => (DESTINATIONS.len() + i) as u8,
        None => code(&DESTINATIONS, &request.destination),
    }
}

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

/// Asks the browser, and waits for what it says: the head and the body. A body longer than
/// [`MAX_SENT`] has to be taken out of the [`Want`] first.
type Ask = Box<dyn Fn(Want) -> Result<(Got, Vec<u8>), String> + Send + Sync>;

/// The rest of an answer that comes bit by bit: waits for the next bytes, `None` after
/// the last. If it is dropped before, no more is wanted.
pub type Pieces = Box<dyn FnMut() -> Option<Result<Vec<u8>, String>> + Send>;

/// The same, but it only waits for the head, and no longer than until the request is
/// cancelled.
type AskForStream = Box<dyn Fn(Want, &CancelHandle) -> Result<(Got, Pieces), String> + Send + Sync>;

/// One process has one browser.
static BROKER: OnceLock<Ask> = OnceLock::new();
static STREAMS: OnceLock<AskForStream> = OnceLock::new();

/// Longest that the head of a stream may take, and most bytes of it: more than script
/// gets of one in any page.
const STREAM_PATIENCE: Duration = Duration::from_secs(86_400);
const MAX_STREAM: usize = 512 << 20;

/// A part of an answer that comes bit by bit, as the page may have it.
pub enum StreamPart<'a> {
    /// The head.
    Head(Got),
    /// The next bytes.
    Data(&'a [u8]),
}

impl Judge {
    /// For a process without a network: the requests of this document, and of
    /// those in it, go to `ask` from now on.
    pub fn fetch_through(&self, ask: impl Fn(Want) -> Result<(Got, Vec<u8>), String> + Send + Sync + 'static) {
        // The first one stays.
        let _ = BROKER.set(Box::new(ask));
    }

    /// The same for answers that script reads while they arrive.
    pub fn stream_through(&self, ask: impl Fn(Want, &CancelHandle) -> Result<(Got, Pieces), String> + Send + Sync + 'static) {
        let _ = STREAMS.set(Box::new(ask));
    }

    /// In the browser: fetches what the page process of this document wants,
    /// and returns what it may have.
    pub fn fetch(&self, want: Want) -> Result<(Got, Vec<u8>), String> {
        self.fetch_with(want, None)
    }

    /// The same with the body, if that does not come with the request.
    pub fn fetch_with(&self, want: Want, upload: Option<Upload>) -> Result<(Got, Vec<u8>), String> {
        let timeout = Duration::from_millis(u64::from(want.timeout_ms)).min(PATIENCE);
        let max = (want.max_bytes as usize).min(MAX_BODY_BACK);
        let (request, options) = understood(want, upload)?;
        let destination = request.destination;
        // The page hears of refusals in its own process, not here.
        let (page, watch) = self.security.silent().watched();
        let done = run(&self.client, &page, &request, timeout, max, None, Some((options, true)))
            .map_err(|failure| failure.tell(&page, &request))?;

        let hidden = done.tainting == Tainting::Opaque;
        let seen = Seen::of(&done);
        // What script is to read is cut here, not where script runs.
        let mut response = if destination == Destination::Connect { done.filtered() } else { done.into_internal() };
        response.headers.retain(|(k, _)| !k.eq_ignore_ascii_case("set-cookie") && !k.eq_ignore_ascii_case("set-cookie2"));
        if hidden && destination != Destination::Connect {
            response = needed(response, destination, request.url.as_str());
        }
        if response.body.len() > max {
            return Err("the response is too large".into());
        }
        let (got, body) = seen.got(response);
        Ok((Got { timed: watch.told(), ..got }, body))
    }

    /// The same for what script reads while it arrives. Every piece comes to `sink`; if
    /// that returns `false`, or `cancel` is used, the request ends.
    pub fn stream(&self, want: Want, upload: Option<Upload>, cancel: &CancelHandle, sink: &mut dyn FnMut(StreamPart) -> bool) -> Result<(), String> {
        let timeout = Duration::from_millis(u64::from(want.timeout_ms)).min(STREAM_PATIENCE);
        let max = (want.max_bytes as usize).min(MAX_STREAM);
        let (request, options) = understood(want, upload)?;
        // The others are looked at as a whole before a page process gets them.
        if request.destination != Destination::Connect {
            return Err("only script reads what is still arriving".into());
        }
        // This is kept here until all of it is there.
        let max = if checks_integrity(&request) { max.min(MAX_BODY_BACK) } else { max };
        let how = Carriage { cancel: cancel.clone(), patient: true, unhurried: false };
        // The process sees itself when it ends.
        let (page, _) = self.security.silent().watched();
        let mut hidden = false;
        let parts: &mut dyn FnMut(Part) -> bool = &mut |part: Part| match part {
            Part::Head(done) => {
                hidden = done.tainting == Tainting::Opaque;
                let seen = Seen::of(&done);
                let (got, first) = seen.got(done.filtered());
                sink(StreamPart::Head(Got { length: 0, ..got })) && (first.is_empty() || sink(StreamPart::Data(&first)))
            }
            // The page hears only when it ends, as in one process.
            Part::Data(_) if hidden => true,
            Part::Data(bytes) => sink(StreamPart::Data(bytes)),
        };
        run(&self.client, &page, &request, timeout, max, Some((&how, parts)), Some((options, true)))
            .map(drop)
            .map_err(|failure| failure.tell(&page, &request))
    }
}

/// What a page may know of an answer besides that itself.
struct Seen {
    tainting: Tainting,
    redirected: bool,
    exposed: Vec<String>,
}

impl Seen {
    fn of(done: &SubresourceResponse) -> Seen {
        let hidden = done.tainting == Tainting::Opaque;
        let (redirected, exposed) = if hidden { (false, Vec::new()) } else { (done.redirected, done.exposed.clone()) };
        Seen { tainting: done.tainting, redirected, exposed }
    }

    fn got(self, response: Response) -> (Got, Vec<u8>) {
        let got = Got {
            status: response.status,
            headers: response.headers,
            final_url: response.final_url,
            mime: response.mime,
            charset: response.charset,
            tainting: code(&TAINTINGS, &self.tainting),
            redirected: self.redirected,
            exposed: self.exposed,
            length: response.body.len() as u32,
            shown: None,
            timed: None,
        };
        (got, response.body)
    }
}

/// The request that a page process means, as far as it may choose.
fn understood(want: Want, upload: Option<Upload>) -> Result<(SubresourceRequest, FetchOptions), String> {
    let url = Url::parse(&want.url).map_err(|e| e.to_string())?;
    if !matches!(url.scheme(), "http" | "https") {
        return Err("the URL is not allowed".into());
    }
    if want.length as usize != upload.as_ref().map_or(0, Upload::len) {
        return Err("a body that is not there".into());
    }
    let (destination, detail) = match want.destination.checked_sub(DESTINATIONS.len() as u8) {
        Some(i) => {
            let (destination, name) = of(DETAILS, i)?;
            (destination, Some(name))
        }
        None => (of(&DESTINATIONS, want.destination)?, None),
    };
    let mut request = SubresourceRequest::new(url, destination);
    request.detail = detail;
    request.mode = of(&MODES, want.mode)?;
    request.credentials = of(&CREDENTIALS, want.credentials)?;
    // What only `fetch` and `XMLHttpRequest` can choose. Elements ask with
    // `GET` and nothing else, or other sites would get with the user's
    // cookies what no page can send them.
    if destination == Destination::Connect {
        request.method = want.method;
        request.headers = want.headers;
        request.body = want.body;
        request.upload = upload;
    } else if destination == Destination::Media {
        // A player asks for a file in parts, and for nothing else.
        let part = want.headers.iter().find(|(name, _)| name.eq_ignore_ascii_case("range"));
        request.headers = part.and_then(|(_, range)| one_range(range)).map(|r| ("Range".to_owned(), r)).into_iter().collect();
    }
    match destination {
        Destination::AudioWorklet | Destination::Module | Destination::Font if request.mode == RequestMode::NoCors => request.mode = RequestMode::Cors,
        Destination::Worker => request.mode = RequestMode::SameOrigin,
        _ => {}
    }
    // As if the page was here. Some servers refuse a picture to who does not say so.
    match destination {
        Destination::Style => request.accept = "text/css,*/*;q=0.1",
        Destination::Image => request.accept = crate::images::accept_image(),
        Destination::Font => request.accept = crate::fonts::ACCEPT_FONT,
        _ => {}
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
    Ok((request, options))
}

/// `bytes=N-M` as it is sent, `None` if it is anything else.
fn one_range(range: &str) -> Option<String> {
    let (from, to) = range.strip_prefix("bytes=")?.split_once('-')?;
    let (from, to) = (from.parse::<u64>().ok()?, to.parse::<u64>().ok()?);
    (from <= to).then(|| format!("bytes={from}-{to}"))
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
        Destination::AudioWorklet | Destination::Module | Destination::Font | Destination::Connect | Destination::Worker => false,
    }
}

/// In the page process: whether requests go to the browser.
pub(crate) fn installed() -> bool {
    BROKER.get().is_some()
}

/// In the page process: the number by which the browser knows a document, `None`
/// if it knows none that may speak for it.
pub(crate) fn document_of(page: &PageSecurity) -> Option<u32> {
    BROKER.get().and(page.document)
}

/// In a page process: asks the browser for something that is no file, and waits for the answer.
pub(crate) fn ask_plainly(want: Want) -> Option<Vec<u8>> {
    BROKER.get()?(want).ok().map(|(_, answer)| answer)
}

/// In a page process: has the browser fetch the document of a frame, if that is
/// on the web. What the page around it says is asked here once more, as the
/// page hears of it here and `<meta>` policies count.
pub(crate) fn ask_for_frame(client: &Client, frame: &Embedding, url: &Url, to: &Navigation) -> Option<Result<(Got, Vec<u8>), String>> {
    let ask = BROKER.get().filter(|_| matches!(url.scheme(), "http" | "https"))?;
    let answer = || -> Result<(Got, Vec<u8>), String> {
        let led = to.initiator.as_ref();
        // Where others lead the frame is not for the page around it to know.
        let quiet = !led.is_some_and(|by| !by.rewritten && frame.is_led_by(&by.origin));
        let mut url = url.clone();
        if quiet { frame.silent().admit(client.profile(), &mut url, None)? } else { frame.admit(client.profile(), &mut url, None)? }
        let rules = led.and_then(|by| by.form.as_ref());
        if rules.is_some_and(|r| !r.policies.iter().all(|p| p.allows_form_action(&url, &r.origin, false))) {
            return Err("the content security policy of the page forbids sending the form there (form-action)".into());
        }
        let around = frame.document_around().ok_or("a document in the page with an origin like no other cannot have frames yet")?;
        let sandbox = frame.sandbox_words();
        let post = to.post.as_ref();
        let long = url.as_str().len() > MAX_URL
            || sandbox.len() > MAX_SANDBOXES
            || sandbox.iter().any(|words| words.len() > MAX_SANDBOX)
            || post.is_some_and(|body| body.kind.len() > MAX_SMALL);
        if long {
            return Err("the request is too large to be sent from here".into());
        }
        let led_by = led.map_or(around, |by| by.document.unwrap_or(UNKNOWN));
        ask(Want {
            url: url.into(),
            method: if post.is_some() { "POST" } else { "GET" }.into(),
            headers: post.map(|body| ("Content-Type".to_owned(), body.kind.clone())).into_iter().collect(),
            // What is too long for the message follows in pieces.
            body: post.map_or(Ok(Vec::new()), |body| body.whole(MAX_FORM))?,
            document: around,
            frame: Some(Framed { sandbox, led_by, form: rules.is_some(), replace: frame.replace, lent: frame.lent() }),
            ..Want::default()
        })
    };
    // The page hears of it as of any frame that stays empty.
    Some(answer())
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
    how: Option<&Carriage>,
    sink: Option<&mut dyn FnMut(Part) -> bool>,
) -> Result<SubresourceResponse, Failure> {
    let Some(ask) = BROKER.get() else { return refuse("there is no network") };
    let began = Instant::now();
    // The browser judges by the document that it knows. One with another origin
    // must not borrow that.
    let Some(document) = page.document else {
        return refuse("a document in the page with an origin like no other cannot load yet");
    };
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
    // A long body of script goes there bit by bit.
    let most = if request.destination == Destination::Connect { MAX_UPLOAD } else { MAX_SENT };
    let long = [url.as_str().len(), options.referrer.as_ref().map_or(0, String::len)].iter().any(|n| *n > MAX_URL)
        || request.body.len() > most
        || request.method.len() > 64
        || request.nonce.len() > MAX_SMALL
        || request.integrity.iter().any(|i| i.len() > MAX_SMALL);
    if long {
        return refuse("the request is too large to be sent from here");
    }
    let want = Want {
        url: url.to_string(),
        destination: destination_code(request),
        mode: code(&MODES, &request.mode),
        credentials: code(&CREDENTIALS, &request.credentials),
        method: request.method.clone(),
        headers: request.headers.clone(),
        body: request.body.clone(),
        length: 0,
        integrity: request.integrity.clone(),
        nonce: request.nonce.clone(),
        parser_inserted: request.parser_inserted,
        of_sheet: request.of_sheet,
        // Always said: the browser is not told of one that a `<meta>` loosens, nor
        // of that of a document in this one.
        referrer_policy: code(&POLICIES, &request.referrer_policy.unwrap_or(page.referrer_policy)) + 1,
        referrer: options.referrer.clone(),
        cache: code(&CACHES, &options.cache),
        redirect: code(&REDIRECTS, &options.redirect),
        timeout_ms: u32::try_from(timeout.as_millis()).unwrap_or(u32::MAX),
        max_bytes: u32::try_from(max_bytes).unwrap_or(u32::MAX),
        stream: false,
        outlives: request.destination == Destination::Connect && how.is_some_and(|how| how.unhurried),
        document,
        frame: None,
    };
    // Only script reads what is not complete, and only of its own requests. What outlives the
    // page (`keepalive`) must not end with its process.
    let reads = request.destination == Destination::Connect && how.is_some_and(|how| !how.unhurried);
    let (got, body, more) = match (how, STREAMS.get()) {
        (Some(how), Some(ask)) if reads && sink.is_some() => {
            let (got, more) = ask(Want { stream: true, ..want }, &how.cancel).map_err(Failure::Network)?;
            (got, Vec::new(), Some(more))
        }
        _ => {
            let (got, body) = ask(want).map_err(Failure::Network)?;
            (got, body, None)
        }
    };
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
    let head = Instant::now();
    let note = |head, size| {
        if !request.unseen {
            page.note_far_timing(request.url.as_str(), request.destination, began, got.timed, head, (&result.response, result.redirected, size));
        }
    };
    if more.is_none() {
        note(None, result.response.body.len());
    }
    let unfollowed = options.redirect == FetchRedirect::Manual && tainting == Tainting::Opaque;
    page.note_response(request.destination, id, &result, &result.response.final_url, unfollowed);
    if let Some(sink) = sink {
        let mut wanted = sink(Part::Head(result.clone()));
        let (mut more, mut size) = (more, 0_usize);
        while wanted {
            let Some(next) = &mut more else { break };
            let Some(piece) = next() else {
                note(Some(head), size);
                break;
            };
            let piece = piece.map_err(Failure::Network)?;
            size = size.saturating_add(piece.len());
            wanted = sink(Part::Data(&piece));
        }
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

    /// A server for map tiles refuses pictures to who takes anything.
    #[test]
    fn the_browser_says_what_a_page_here_would_take() {
        use std::io::{BufRead, BufReader, Write};
        let all = [Destination::Image, Destination::Font, Destination::Style, Destination::Script];
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let home = Url::parse(&format!("http://{}/", listener.local_addr().unwrap())).unwrap();
        let server = std::thread::spawn(move || {
            all.map(|_| {
                let (mut stream, _) = listener.accept().unwrap();
                let lines = BufReader::new(stream.try_clone().unwrap()).lines().map_while(Result::ok);
                let head: Vec<String> = lines.take_while(|l| !l.is_empty()).map(|l| l.to_ascii_lowercase()).collect();
                stream.write_all(b"HTTP/1.1 204 X\r\nconnection: close\r\n\r\n").unwrap();
                head.iter().find_map(|l| l.strip_prefix("accept: ").map(str::to_owned)).unwrap_or_default()
            })
        });
        let judge = Judge {
            security: PageSecurity::new(&home, &[], Some(lean_net::AddressSpace::Loopback)),
            client: std::sync::Arc::new(Client::new(lean_net::ClientConfig::default())),
        };
        for to in all {
            // What the page process says of it does not count.
            let headers = vec![("Accept".to_owned(), "x/y".to_owned())];
            let want = Want { url: home.to_string(), destination: code(&DESTINATIONS, &to), method: "GET".into(), headers, max_bytes: 9, timeout_ms: 5000, ..Want::default() };
            judge.fetch(want).unwrap();
        }
        assert_eq!(server.join().unwrap(), [crate::images::accept_image(), crate::fonts::ACCEPT_FONT, "text/css,*/*;q=0.1", "*/*"]);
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
    fn a_player_asks_for_one_part() {
        assert_eq!(one_range("bytes=0-99").as_deref(), Some("bytes=0-99"));
        for odd in ["bytes=9-1", "bytes=0-", "bytes=-5", "bytes=0-1,3-4", "bytes=0-1\r\nCookie: a", "items=0-1"] {
            assert_eq!(one_range(odd), None, "{odd:?}");
        }
    }

    /// The page process may ask for any socket: the browser goes by the policies
    /// and the address that it knows.
    #[test]
    fn sockets_are_judged_by_the_browser() {
        let socket = |page: &str, policy: &str, to: &str| {
            let client = std::sync::Arc::new(Client::new(lean_net::ClientConfig::default()));
            let headers = [("content-security-policy".to_owned(), policy.to_owned())];
            let security = PageSecurity::new(&Url::parse(page).unwrap(), &headers, None);
            Judge { security, client }.socket(to, Vec::new(), Default::default(), std::sync::Arc::new(|| ())).err()
        };
        // Refused before anything is sent.
        assert!(socket("http://127.0.0.1:1/", "connect-src 'none'", "ws://127.0.0.1:1/").is_some());
        assert!(socket("https://a.test/", "", "ws://b.test/").is_some());
        assert!(socket("http://127.0.0.1:1/", "", "file:///etc/hosts").is_some());
        assert!(socket("http://127.0.0.1:1/", "connect-src *", "ws://127.0.0.1:1/").is_none());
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
