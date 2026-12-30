//! A document that is being loaded: it is parsed as it arrives, and what it
//! needs is sent for as soon as its markup is seen.
//!
//! A child of `scripts`, as the parser and the scripts of a page take turns.
//! [`Loading`] works without a script engine until the first script; from then
//! on the [`Driver`] owns it and steps the parser from inside the engine.
//!
//! # What is fetched ahead of time
//!
//! Elements that the parser has made are checked against the policies of the
//! response and of each `<meta>` in front of them. Style sheets, scripts and
//! preloads (see `preload.rs`) are sent for at once. Images, of
//! which it is not sure that they are needed, only if they stand before the
//! first script that holds up the parser: that script may add a policy, and
//! nothing behind it is fetched that this policy could forbid without need.
//!
//! While the parser stands still, [`Scan`] looks through the text behind it for
//! style sheets and scripts. These requests obey the policies so far and those
//! of the `<meta>` tags on the way. The result is only used if the parser finds
//! the same element later, and if by then no policy is in force that the
//! request was not checked against; otherwise it is made again. Elements that
//! scripts make never get it. See [`crate::security`] for the whole rule.

use super::*;
use crate::arrive::{Incoming, Kind, Text};
use crate::css::{import_request, imports_of, sheets_of};
use crate::feed::{Edits, Feed, Stop};
use crate::images::Asset;
use crate::{paper_page, picture_page};
use crate::pictures::Loader;
use crate::pool::Wake;
use crate::scan::Scan;
use crate::warm::{self, Early, Warm};

/// Longest chain of `@import`s.
const MAX_IMPORTS: usize = 8;

/// The requests for scripts, also while there is no engine yet.
pub(super) struct Orders {
    pub(super) client: Arc<Client>,
    pub(super) budget: Arc<Budget>,
    workers: usize,
    pub wake: Wake,
    fetcher: Option<Fetcher<(u64, Tag)>>,
    /// Requests that were not answered yet.
    pub in_flight: usize,
    /// The same, by number.
    flights: HashMap<u64, Flight>,
    last: u64,
    /// What has landed since [`watch`](Self::watch).
    landed: Option<Vec<(Flight, Instant)>>,
    /// Answers that were here before anybody wanted them.
    pub(super) ready: VecDeque<(Tag, Result<SubresourceResponse, String>)>,
    /// Scripts sent for because of markup that the parser has not reached, by
    /// URL and whether they are modules.
    pub(super) ahead: HashMap<(String, bool), Ahead>,
}

/// Threads that fetch style sheets at a time.
const SHEET_WORKERS: usize = 16;

/// A request under way.
struct Flight {
    url: Url,
    what: &'static str,
    sent: Instant,
    patience: Patience,
}

impl Flight {
    fn is_awaited(&self) -> bool {
        match self.patience {
            Patience::None => false,
            Patience::Until(most) => self.sent.elapsed() < most,
            Patience::Endless => true,
        }
    }

    fn tell(&self, loaded: Instant, landed: Option<Instant>) -> SettleRequest {
        let mut url = self.url.clone();
        if url.scheme() == "data" {
            url.set_path("...");
        }
        url.set_query(None);
        url.set_fragment(None);
        SettleRequest {
            url: url.into(),
            what: self.what,
            sent: self.sent.saturating_duration_since(loaded),
            answered: landed.map(|at| at.saturating_duration_since(loaded)),
            awaited: self.patience != Patience::None,
        }
    }
}

pub(super) struct Ahead {
    /// Of the request.
    number: u64,
    pub request: SubresourceRequest,
    pub page: Arc<PageSecurity>,
    pub state: AheadState,
    /// `<link rel=preload>`s for the same that the parser has found meanwhile.
    pub links: Vec<Tag>,
}

pub(super) enum AheadState {
    Flying,
    Here(Result<SubresourceResponse, String>),
    /// The parser has found the element meanwhile.
    Wanted(Tag),
}

impl Orders {
    fn new(client: &Arc<Client>, budget: &Arc<Budget>, workers: usize, wake: &Wake) -> Orders {
        Orders {
            client: client.clone(),
            budget: budget.clone(),
            workers,
            wake: wake.clone(),
            fetcher: None,
            in_flight: 0,
            flights: HashMap::new(),
            last: 0,
            landed: None,
            ready: VecDeque::new(),
            ahead: HashMap::new(),
        }
    }

    pub fn send(&mut self, tag: Tag, job: Job, page: &Arc<PageSecurity>) {
        self.send_with(tag, job, page, Patience::Endless);
    }

    /// Sends a request that the page is not finished without for that long.
    pub fn send_with(&mut self, tag: Tag, job: Job, page: &Arc<PageSecurity>, patience: Patience) {
        self.last += 1;
        let what = match &tag {
            Tag::Script(_) => "script",
            Tag::Module(_) | Tag::Data(_) => "module",
            Tag::Inserted(_) | Tag::Ordered(..) | Tag::Import(..) => "resource",
            Tag::Ahead(..) => "guess",
            Tag::Worker(..) => "worker",
            Tag::Preload(..) => "preload",
        };
        let flight = Flight { url: job.request.url.clone(), what, sent: Instant::now(), patience };
        self.flights.insert(self.last, flight);
        let (client, budget) = (&self.client, &self.budget);
        let fetcher = self.fetcher.get_or_insert_with(|| Fetcher::new(client, page, budget, self.workers, &self.wake));
        fetcher.set_page(page);
        fetcher.submit((self.last, tag), job);
        self.in_flight += 1;
    }

    /// Notes a request of script that [`Streams`] sends. Returns its number.
    pub fn note(&mut self, url: Url, patience: Patience) -> u64 {
        self.last += 1;
        self.flights.insert(self.last, Flight { url, what: "fetch", sent: Instant::now(), patience });
        self.last
    }

    /// Such a request has its answer, or needs none any more.
    pub fn landed(&mut self, number: u64) {
        if let (Some(flight), Some(landed)) = (self.flights.remove(&number), &mut self.landed) {
            landed.push((flight, Instant::now()));
        }
    }

    /// Has the page wait for a request until this long after it was sent, if it
    /// does at all.
    pub fn be_patient(&mut self, number: u64, most: Duration) {
        if let Some(flight) = self.flights.get_mut(&number).filter(|f| f.patience != Patience::None) {
            flight.patience = Patience::Until(most);
        }
    }

    /// Sends for a script of the document, unless that was done already.
    fn want(&mut self, tag: Tag, module: bool, request: &SubresourceRequest, opts: &LoadOptions, page: &Arc<PageSecurity>) {
        let key = (request.url.to_string(), module);
        match self.ahead.remove(&key) {
            Some(a) if a.request.is_like(request) && page.asks_no_more_than(&a.page) => match a.state {
                AheadState::Here(result) => {
                    page.guessed(&key.0, true);
                    self.in_flight += 1;
                    self.ready.push_back((tag, result));
                    return;
                }
                AheadState::Flying => {
                    page.guessed(&key.0, true);
                    if let Some(flight) = self.flights.get_mut(&a.number) {
                        flight.patience = Patience::Endless;
                    }
                    self.ahead.insert(key, Ahead { state: AheadState::Wanted(tag), ..a });
                    return;
                }
                // Another element has claimed it.
                AheadState::Wanted(_) => drop(self.ahead.insert(key, a)),
            },
            Some(_) => page.guessed(&key.0, false),
            None => {}
        }
        self.send(tag, script_job(request.clone(), opts), page);
    }

    fn guess(&mut self, module: bool, request: SubresourceRequest, opts: &LoadOptions, page: &Arc<PageSecurity>) {
        let key = (request.url.to_string(), module);
        if self.ahead.contains_key(&key) {
            return;
        }
        page.guess(&key.0);
        self.send_with(Tag::Ahead(key.0.clone(), module), script_job(request.clone(), opts), page, Patience::None);
        self.ahead.insert(key, Ahead { number: self.last, request, page: page.clone(), state: AheadState::Flying, links: Vec::new() });
    }

    /// The next answer that somebody waits for, waiting at most `wait` for it.
    pub fn next(&mut self, wait: Duration) -> Option<(Tag, Result<SubresourceResponse, String>)> {
        let mut wait = wait;
        loop {
            let (tag, result) = match self.ready.pop_front() {
                Some(next) => next,
                None => {
                    let ((number, tag), result) = self.fetcher.as_ref()?.next(wait)?;
                    self.landed(number);
                    (tag, result)
                }
            };
            wait = Duration::ZERO;
            self.in_flight -= 1;
            let Tag::Ahead(url, module) = tag else { return Some((tag, result)) };
            let key = (url, module);
            // Without an entry it was asked for again in another way.
            let Some(mut a) = self.ahead.remove(&key) else { continue };
            for link in std::mem::take(&mut a.links) {
                self.in_flight += 1;
                self.ready.push_back((link, hollow(&result)));
            }
            match a.state {
                AheadState::Wanted(tag) => return Some((tag, result)),
                _ => drop(self.ahead.insert(key, Ahead { state: AheadState::Here(result), ..a })),
            }
        }
    }

    /// Ends the threads; fewer are started when there is something to do.
    pub fn rest(&mut self, workers: usize) {
        self.workers = workers;
        self.fetcher = None;
        self.ahead = HashMap::new();
        self.ready.shrink_to_fit();
        // Streaming requests can still be tracked independently of the pool.
        self.flights.shrink_to_fit();
    }

    /// How many requests the page is not finished without.
    pub fn awaited(&self) -> usize {
        self.ready.len() + self.flights.values().filter(|f| f.is_awaited()).count()
    }

    /// Has the requests from now on listed.
    pub fn watch(&mut self) {
        self.landed = Some(Vec::new());
    }

    /// The requests since [`watch`](Self::watch), in the order they were sent.
    pub fn watched(&mut self, loaded: Instant) -> Vec<SettleRequest> {
        let landed = self.landed.take().unwrap_or_default();
        let mut all: Vec<(Instant, SettleRequest)> = landed.iter().map(|(f, at)| (f.sent, f.tell(loaded, Some(*at)))).collect();
        all.extend(self.flights.values().map(|f| (f.sent, f.tell(loaded, None))));
        all.sort_by_key(|r| r.0);
        all.truncate(MAX_LISTED);
        all.into_iter().map(|r| r.1).collect()
    }
}

struct Sheet {
    request: SubresourceRequest,
    page: Arc<PageSecurity>,
    /// Number of the request whose answer counts.
    id: usize,
    here: bool,
    /// An element asks for it, not only markup that is not parsed yet.
    real: bool,
    /// How many `@import`s lead to it.
    depth: usize,
    imports: Vec<String>,
    error: Option<String>,
    /// Whether there was an answer.
    answered: bool,
    /// Whether it is a style sheet.
    usable: bool,
    /// `<link rel=preload>`s that wait for it, with the numbers of their requests.
    /// `true` for one that is this style sheet: it hears whether that can be used.
    links: Vec<(NodeId, u64, bool)>,
}

/// The style sheets of the document. Their texts go to [`Services::css`].
struct Sheets {
    fetcher: Option<Fetcher<usize>>,
    known: HashMap<String, Sheet>,
    /// URLs by number of request.
    sent: Vec<String>,
    in_flight: usize,
}

/// What a step of [`Loading::advance`] came to.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Advance {
    /// The document has grown, or something has arrived.
    Moved,
    /// Nothing to do until more arrives.
    Waiting,
    /// A script engine is needed to go on; see [`Driver::start`].
    Engine,
    /// The document is complete.
    Done,
}

/// What a `<script>` means for the driver.
enum Role {
    /// Nothing.
    None,
    ImportMap(String),
    Run(Box<Script>, String),
}

pub(crate) struct Loading {
    client: Arc<Client>,
    budget: Arc<Budget>,
    opts: Rc<LoadOptions>,
    page_url: Rc<Url>,
    cx: StyleContext<'static>,
    services: Rc<RefCell<Services>>,
    pub wake: Wake,
    incoming: Option<Incoming>,
    text: Text,
    /// The bytes of a document that is a picture.
    picture: Option<Vec<u8>>,
    /// The same of a PDF file.
    paper: Option<paper_page::Reader>,
    scripting: bool,
    /// Whether any event handler attribute needs scripts, not only `onload`.
    interactive: bool,
    handlers: bool,
    parsed: bool,
    quirks: bool,
    base: Url,
    has_base: bool,
    scan: Scan,
    scanned: usize,
    sheets: Sheets,
    pub(super) orders: Option<Orders>,
    warm: Warm,
    /// Requests for images and fonts to be sent by the owner...
    pub assets: Vec<(Asset, Job)>,
    /// ...or, if it has no use for the results until later, sent from here and
    /// kept in the budget.
    keeps_assets: bool,
    /// The first scripts, until there is a driver.
    pub(super) first: Vec<Script>,
    pub(super) import_maps: Vec<String>,
    pub(super) preloads: Vec<String>,
    /// Those of the driver are lent to [`Loading::look`].
    pub(super) links: Links,
    /// Links whose style sheets are here, and whether there was an answer.
    pub(super) landed: Vec<(NodeId, u64, bool)>,
    pub(super) nonce: String,
    /// Nodes and report of the end of the parse.
    news: Vec<NodeId>,
    pub report: lean_dom::ParseReport,
    /// What is wrong with an XML document.
    malformed: Option<String>,
    /// The changes of a document without an engine.
    pub edits: Edits,
    /// When the last byte arrived, and how long the parser took.
    pub arrived: Option<Instant>,
    pub parse_time: Duration,
}

/// What a [`Loading`] is made from.
pub(crate) struct Start<'s> {
    pub client: &'s Arc<Client>,
    pub budget: &'s Arc<Budget>,
    pub opts: Rc<LoadOptions>,
    pub page_url: Rc<Url>,
    pub cx: &'s StyleContext<'static>,
    pub services: &'s Rc<RefCell<Services>>,
}

impl Loading {
    /// Those that the requests of the page name.
    pub fn languages(&self) -> &[String] {
        self.client.languages()
    }

    /// Begins to parse a document that arrives. For a page that is only
    /// captured, requests for images and fonts are kept in the [`Budget`];
    /// one that is `interactive` finds them in [`Loading::assets`].
    pub fn new(start: Start<'_>, incoming: Incoming, charset: Option<String>, interactive: bool) -> (Loading, Document) {
        let Start { client, budget, opts, page_url, cx, services } = start;
        // The document around a PDF file is made here and has none.
        let scripting = incoming.kind != Kind::Paper && opts.scripts.enabled && services.borrow().page.security.allows_scripts();
        let base = services.borrow().page.security.base(&Document::new());
        let (feed, document) = Feed::new(scripting, incoming.kind);
        services.borrow_mut().feed = Some(Box::new(feed));
        services.borrow_mut().pictures.live = interactive;
        services.borrow_mut().pictures.loader =
            (opts.load_images || opts.load_fonts).then(|| Loader { client: client.clone(), budget: budget.clone(), opts: (*opts).clone() });
        let wake = incoming.wake().clone();
        let loading = Loading {
            client: client.clone(),
            budget: budget.clone(),
            opts: opts.clone(),
            page_url: page_url.clone(),
            cx: cx.clone(),
            services: services.clone(),
            text: Text::new(charset, incoming.kind),
            picture: (incoming.kind == Kind::Image).then(Vec::new),
            paper: (incoming.kind == Kind::Paper).then(Default::default),
            incoming: Some(incoming),
            scripting,
            interactive,
            handlers: false,
            parsed: false,
            quirks: false,
            base,
            has_base: false,
            scan: Scan::new(scripting),
            scanned: 0,
            sheets: Sheets { fetcher: None, known: HashMap::new(), sent: Vec::new(), in_flight: 0 },
            orders: Some(Orders::new(client, budget, opts.workers, &wake)),
            wake,
            warm: Warm::default(),
            assets: Vec::new(),
            keeps_assets: !interactive,
            first: Vec::new(),
            import_maps: Vec::new(),
            preloads: Vec::new(),
            links: Links::default(),
            landed: Vec::new(),
            nonce: String::new(),
            news: Vec::new(),
            report: Default::default(),
            malformed: None,
            edits: Edits::default(),
            arrived: None,
            parse_time: Duration::ZERO,
        };
        (loading, document)
    }

    /// The base of the URLs in the document.
    pub(super) fn base(&self) -> &Url {
        &self.base
    }

    /// What styles depend on.
    pub(super) fn context(&self) -> &StyleContext<'static> {
        &self.cx
    }

    /// Whether scripts would run in the document.
    pub fn runs_scripts(&self) -> bool {
        self.scripting
    }

    /// Whether the parser is done.
    pub fn is_parsed(&self) -> bool {
        self.parsed
    }

    /// Whether the document, a style sheet or an import is under way.
    pub fn is_busy(&self) -> bool {
        self.incoming.is_some() || self.sheets.in_flight > 0
    }

    /// Whether a style sheet of the elements so far is missing. Scripts wait
    /// for those, and so does the first frame.
    pub fn lacks_sheets(&self) -> bool {
        self.sheets.in_flight > 0 && self.sheets.known.values().any(|s| s.real && !s.here)
    }

    /// Waits for a missing style sheet for `wait`. Returns whether there is one.
    pub fn await_sheets(&self, wait: Duration) -> bool {
        let lacking = self.lacks_sheets();
        if lacking {
            self.wake.wait(wait);
        }
        lacking
    }

    /// Takes what has arrived. Returns whether there was anything.
    pub fn receive(&mut self) -> bool {
        let mut any = false;
        if self.paper.is_some() {
            any = self.receive_paper();
        } else if let Some(incoming) = &mut self.incoming {
            let bytes = incoming.take();
            let end = incoming.end().cloned();
            if !bytes.is_empty() || end.is_some() {
                any = true;
                self.budget.record_document(bytes.len(), matches!(self.page_url.scheme(), "http" | "https"));
                let services = &mut *self.services.borrow_mut();
                let mut page = None;
                if let Some(picture) = &mut self.picture {
                    // Bounded like any document that arrives.
                    picture.extend_from_slice(&bytes);
                    page = Some(match end {
                        Some(Ok(())) => picture_page::make(services, &self.page_url, std::mem::take(picture), self.opts.max_image_bytes),
                        _ => String::new(),
                    });
                }
                if let Some(feed) = &mut services.feed {
                    feed.append(end.is_some(), |out| match &page {
                        Some(page) => out.push_str(page),
                        None => self.text.push(&bytes, end.is_some(), out),
                    });
                }
                if let Some(encoding) = self.text.encoding() {
                    services.encoding = encoding;
                }
            }
            if let Some(end) = end {
                self.incoming = None;
                self.arrived = Some(Instant::now());
                if let Err(why) = end {
                    self.document_error(why);
                }
            }
        }
        while let Some((id, result)) = self.sheets.fetcher.as_ref().and_then(|f| f.next(Duration::ZERO)) {
            any = true;
            self.sheet_arrived(id, result);
        }
        any
    }

    /// The same for a PDF file: its document begins when the file is open.
    fn receive_paper(&mut self) -> bool {
        let (Some(incoming), Some(reader)) = (&mut self.incoming, &mut self.paper) else { return false };
        let bytes = incoming.take();
        self.budget.record_document(bytes.len(), matches!(self.page_url.scheme(), "http" | "https"));
        reader.push(&bytes);
        let page = match incoming.end().cloned() {
            None => return !bytes.is_empty(),
            Some(Ok(())) => {
                let Some(opened) = reader.poll(&self.wake) else { return !bytes.is_empty() };
                paper_page::make(&mut self.services.borrow_mut(), self.page_url.as_str(), opened)
            }
            Some(Err(why)) => {
                self.document_error(why);
                String::new()
            }
        };
        if let Some(feed) = &mut self.services.borrow_mut().feed {
            feed.append(true, |out| out.push_str(&page));
        }
        self.incoming = None;
        self.arrived = Some(Instant::now());
        true
    }

    fn document_error(&mut self, message: String) {
        let services = &mut *self.services.borrow_mut();
        services.failure = Some(message.clone());
        services.errors.push(ResourceError { url: self.page_url.to_string(), kind: ResourceKind::Document, message });
    }

    /// Says so if a limit ended the parse.
    fn note_report(&mut self, report: lean_dom::ParseReport) {
        let message = match report.stopped {
            Some(limit) => format!("the document is not shown completely, as it is too large or too complex ({limit:?})"),
            None if report.attributes_dropped => "an element has too many attributes; some were ignored".to_owned(),
            None => return,
        };
        self.note(message);
    }

    fn note(&self, message: String) {
        eprintln!("leanium: {}: {message}", self.page_url);
        let services = &mut *self.services.borrow_mut();
        services.notes.push(message.clone());
        services.errors.push(ResourceError { url: self.page_url.to_string(), kind: ResourceKind::Document, message });
    }

    /// Goes on without a script engine, for about `slice` at most. If there is
    /// nothing to do, waits for that for `wait`.
    pub fn advance(&mut self, doc: &mut Document, slice: Option<Duration>, wait: Duration) -> Advance {
        let moved = self.receive();
        if self.parsed {
            return Advance::Done;
        }
        let until = slice.map(|s| Instant::now() + s);
        loop {
            let stop = {
                let services = &mut *self.services.borrow_mut();
                let Some(feed) = &mut services.feed else { return Advance::Done };
                feed.run(doc, &mut services.page.security, until)
            };
            match stop {
                Stop::Script(node) => {
                    self.look(doc);
                    let security = self.security();
                    match role(doc, node, &self.base, &security, false) {
                        Role::None => {}
                        Role::ImportMap(map) => self.import_maps.push(map),
                        Role::Run(script, nonce) => {
                            self.order(0, &script, &nonce);
                            self.first.push(*script);
                            return Advance::Engine;
                        }
                    }
                }
                Stop::Time => {
                    self.look(doc);
                    return Advance::Moved;
                }
                Stop::Hungry => {
                    let new = self.look(doc);
                    if moved || new {
                        return Advance::Moved;
                    }
                    self.wake.wait(wait);
                    return Advance::Waiting;
                }
                Stop::End => {
                    self.end(doc);
                    return if self.handlers && self.scripting { Advance::Engine } else { Advance::Done };
                }
            }
        }
    }

    /// Sends for a script of the document.
    pub(super) fn order(&mut self, index: usize, script: &Script, nonce: &str) {
        let page = self.security();
        let mut orders = self.orders.take();
        if let Some(orders) = &mut orders {
            self.order_from(orders, &page, index, script, nonce);
        }
        self.orders = orders;
    }

    pub(super) fn order_from(&mut self, orders: &mut Orders, page: &Arc<PageSecurity>, index: usize, script: &Script, nonce: &str) {
        if self.nonce.is_empty() {
            self.nonce = nonce.to_owned();
        }
        let Some(request) = &script.request else { return };
        if script.module {
            self.preload(orders, page, request);
        } else {
            orders.want(Tag::Script(index), false, request, &self.opts, page);
        }
    }

    /// Sends for a module, once.
    fn preload(&mut self, orders: &mut Orders, page: &Arc<PageSecurity>, request: &SubresourceRequest) {
        let url = request.url.to_string();
        orders.want(Tag::Module(url.clone()), true, request, &self.opts, page);
        self.links.module_sent(&url);
        self.preloads.push(url);
    }

    /// Sends for what a link asks for that the parser has made.
    fn mind_link(&mut self, orders: &mut Orders, page: &Arc<PageSecurity>, doc: &Document, link: NodeId) {
        let (page_url, base, scripting) = (&*self.page_url, &self.base, self.scripting);
        let at = Place { security: page, page_url, base, cx: &self.cx, opts: &self.opts, scripting };
        match self.links.next(doc, link, false, &at) {
            Next::Nothing => {}
            Next::Tell(loaded) => self.links.told.push((link, loaded)),
            Next::Send(tag, job) => {
                // The style sheet itself may be on its way, on a guess for example.
                if let (Destination::Style, Tag::Preload(_, number)) = (job.request.destination, &tag) {
                    let known = self.sheets.known.get_mut(job.request.url.as_str());
                    if let Some(sheet) = known.filter(|s| job.request.is_like(&s.request) && page.asks_no_more_than(&s.page)) {
                        match sheet.here {
                            true => self.links.told.push((link, sheet.answered)),
                            false => sheet.links.push((link, *number, false)),
                        }
                        return;
                    }
                }
                orders.send_preload(tag, job, page);
            }
            Next::Sheet(number, request) => {
                let known = self.sheets.known.get_mut(request.url.as_str());
                match known.filter(|s| request.is_like(&s.request) && page.asks_no_more_than(&s.page)) {
                    Some(sheet) if sheet.here => self.links.told.push((link, sheet.usable)),
                    Some(sheet) => sheet.links.push((link, number, true)),
                    None => self.links.want_late(link, request.url.to_string()),
                }
            }
        }
    }

    fn security(&self) -> Arc<PageSecurity> {
        self.services.borrow().page.security.clone()
    }

    /// Ends the parse.
    fn end(&mut self, doc: &mut Document) {
        let feed = self.services.borrow_mut().feed.take();
        let Some(feed) = feed else { return };
        let services = self.services.clone();
        self.finish(feed, doc, &mut services.borrow_mut().page.security);
        self.look_at_end(doc);
    }

    /// The first half of [`end`](Self::end): only touches the document.
    pub(super) fn finish(&mut self, feed: Box<Feed>, doc: &mut Document, security: &mut Arc<PageSecurity>) {
        self.parse_time = feed.time;
        let error = feed.error().map(|e| format!("the XML is not well-formed: {e}"));
        let t = Instant::now();
        let (report, news, edits) = feed.finish(doc, security);
        self.parse_time += t.elapsed();
        self.report = report;
        self.malformed = error;
        self.edits = edits;
        self.news = news;
        self.parsed = true;
    }

    /// The second half: sends for what the last elements need.
    pub(super) fn look_at_end(&mut self, doc: &Document) {
        self.look(doc);
        self.note_report(self.report);
        if let Some(error) = self.malformed.take() {
            self.note(error);
        }
    }

    /// Looks at the nodes that the parser has made and sends for what they
    /// need. Returns whether there were any.
    pub(super) fn look(&mut self, doc: &Document) -> bool {
        let mut news = std::mem::take(&mut self.news);
        if let Some(feed) = &mut self.services.borrow_mut().feed {
            news.extend(feed.take_news());
            if self.interactive && !feed.scripted {
                let edits = std::mem::take(&mut feed.edits);
                self.edits.inserted.extend(edits.inserted);
                self.edits.text.extend(edits.text);
                self.edits.other |= edits.other;
            }
        }
        if news.is_empty() {
            return false;
        }
        self.quirks = doc.quirks_mode() == lean_dom::QuirksMode::Quirks;
        // Those that can need something.
        let relevant = |n: &NodeId| {
            let tag = doc.tag(*n);
            let known = matches!(tag, Some(a::BASE | a::LINK | a::STYLE | a::SCRIPT | a::IMG | a::BODY));
            known && crate::shadow::is_connected(doc, *n)
        };
        if self.interactive && self.scripting && !self.handlers {
            let is_handler = |n: &NodeId| doc.attrs(*n).any(|a| doc.atom_str(a.name).starts_with("on") || crate::urls::is_code(a.value));
            self.handlers = news.iter().any(|n| doc.is_element(*n) && is_handler(n));
        }
        news.retain(relevant);
        if self.scripting && self.opts.load_images {
            let pictures = news.iter().copied().filter(|&n| doc.tag(n) == Some(a::IMG));
            self.services.borrow_mut().pictures.found.extend(pictures);
        }
        if news.is_empty() {
            return true;
        }
        let page = self.security();
        let mut orders = self.orders.take();
        for &n in &news {
            match doc.tag(n) {
                Some(a::BASE) if !self.has_base && doc.is_html_element(n) && doc.attr(n, a::HREF).is_some() => {
                    self.has_base = true;
                    self.base = page.base(doc);
                }
                Some(a::BODY) => self.handlers |= doc.attr(n, a::ONLOAD).is_some(),
                Some(a::LINK) if self.scripting && preload::is_plain_module(doc, n) => {
                    let url = doc.attr(n, a::HREF).and_then(|h| script_url(&self.base, h));
                    if let (Some(url), Some(orders)) = (url, &mut orders) {
                        let request = SubresourceRequest::of_element(url, Destination::Module, doc, n).with_nonce(&page, doc, n);
                        self.preload(orders, &page, &request);
                    }
                }
                Some(a::LINK | a::STYLE) => {
                    for request in sheets_of(Some(&page), doc, n, &self.base, &self.cx, self.quirks) {
                        self.want_sheet(request, true, 0, &page);
                    }
                }
                _ => {}
            }
            if doc.tag(n) == Some(a::LINK) && doc.is_html_element(n) && self.picture.is_none() {
                if let Some(orders) = &mut orders {
                    self.mind_link(orders, &page, doc, n);
                }
            }
        }
        self.orders = orders;
        let (at, cx) = ((&*self.page_url, &self.base), &self.cx);
        let mut jobs = warm::look(&mut self.warm, &self.client, &page, doc, news.iter().copied(), at, cx, &self.opts);
        if self.picture.is_some() {
            // It is here already.
            jobs.clear();
        }
        if self.keeps_assets && !jobs.is_empty() {
            let (client, budget, wake) = (&self.client, &self.budget, &self.wake);
            let pictures = &mut self.services.borrow_mut().pictures;
            budget.with_early(|early| {
                let early = early.get_or_insert_with(|| Early::new(client, &page, budget, wake));
                early.fetcher.set_page(&page);
                for (asset, job) in jobs {
                    if !matches!(&asset, Asset::Image(key) if !pictures.begin(key)) {
                        early.send(asset, job);
                    }
                }
            });
        } else {
            self.assets.extend(jobs);
        }
        true
    }

    /// While the parser stands still: sends for the style sheets and scripts
    /// in the text behind it.
    pub(super) fn look_ahead(&mut self, orders: &mut Orders) {
        let tags = {
            let services = self.services.borrow();
            let Some(feed) = &services.feed else { return };
            let (from, text) = feed.ahead(self.scanned);
            if from != self.scanned {
                // The parser has passed the place where the scan stood.
                self.scan = Scan::new(self.scripting);
            }
            self.scanned = from + text.len();
            self.scan.feed(text.as_bytes())
        };
        if tags.is_empty() {
            return;
        }
        let doc = lean_dom::parse_html(&[&self.scan.metas[..], &tags].concat(), Some("utf-8"));
        let page = self.security();
        let page = page.with_meta(&doc).map(Arc::new).unwrap_or(page);
        let mut base = self.base.clone();
        if !self.has_base {
            base = page.base(&doc);
        }
        for n in doc.descendants(doc.root()).filter(|&n| doc.is_html_element(n)) {
            match doc.tag(n) {
                Some(a::LINK) if preload::is_plain_module(&doc, n) => {
                    if let Some(url) = doc.attr(n, a::HREF).and_then(|h| script_url(&base, h)) {
                        let request = SubresourceRequest::of_element(url, Destination::Module, &doc, n);
                        orders.guess(true, request, &self.opts, &page);
                    }
                }
                Some(a::LINK) => {
                    for request in sheets_of(None, &doc, n, &base, &self.cx, self.quirks) {
                        self.want_sheet(request, false, 0, &page);
                    }
                }
                Some(a::SCRIPT) if doc.attr(n, a::SRC).is_some() => {
                    if let Role::Run(script, _) = role(&doc, n, &base, &page, false) {
                        if let Some(request) = script.request {
                            orders.guess(script.module, request, &self.opts, &page);
                        }
                    }
                }
                _ => {}
            }
        }
        // Hosts only: the parser stands at a script, see the rule above.
        self.warm.stop();
        let nodes = doc.descendants(doc.root());
        warm::look(&mut self.warm, &self.client, &page, &doc, nodes, (&self.page_url, &base), &self.cx, &self.opts);
    }

    /// Sends for a style sheet, unless that was done already.
    fn want_sheet(&mut self, mut request: SubresourceRequest, real: bool, depth: usize, page: &Arc<PageSecurity>) {
        request.accept = ACCEPT_CSS;
        let url = request.url.to_string();
        if let Some(known) = self.sheets.known.get(&url) {
            if known.real {
                // The result is shared by all links to the URL, so it has to
                // satisfy each.
                let new: Vec<String> = request.integrity.iter().filter(|i| !known.request.integrity.contains(i)).cloned().collect();
                if new.is_empty() {
                    return;
                }
                request.integrity = [&known.request.integrity[..], &new].concat();
            } else if !real {
                return;
            } else if request.is_like(&known.request)
                && page.asks_no_more_than(&known.page)
                && (!known.here || self.services.borrow().css.contains_key(&url))
            {
                // Unless an element of a script has made its own request.
                return self.claim_sheet(&url);
            }
            let services = &mut *self.services.borrow_mut();
            services.drop_sheet(&url);
            services.guessed.remove(&url);
            page.guessed(&url, false);
        }
        if !real {
            page.guess(&url);
        }
        let job = Job {
            request: request.clone(),
            max_bytes: self.opts.max_stylesheet_bytes,
            timeout: self.opts.request_timeout,
        };
        let id = self.sheets.sent.len();
        self.sheets.sent.push(url.clone());
        let (client, budget, wake) = (&self.client, &self.budget, &self.wake);
        // Nothing is seen before the last of them is here.
        let workers = self.opts.workers.max(SHEET_WORKERS);
        let fetcher = self.sheets.fetcher.get_or_insert_with(|| Fetcher::new(client, page, budget, workers, wake));
        fetcher.set_page(page);
        fetcher.submit(id, job);
        self.sheets.in_flight += 1;
        let links = self.sheets.known.get_mut(&url).map(|s| std::mem::take(&mut s.links)).unwrap_or_default();
        let sheet =
            Sheet { request, page: page.clone(), id, here: false, real, depth, imports: Vec::new(), error: None, answered: false, usable: false, links };
        self.sheets.known.insert(url, sheet);
    }

    /// The parser has found the element of a sheet that was sent for ahead.
    fn claim_sheet(&mut self, url: &str) {
        let mut left = vec![url.to_owned()];
        while let Some(url) = left.pop() {
            let Some(sheet) = self.sheets.known.get_mut(&url).filter(|s| !s.real) else { continue };
            sheet.real = true;
            left.extend(sheet.imports.iter().cloned());
            let services = &mut *self.services.borrow_mut();
            services.arrivals += u64::from(sheet.here);
            services.guessed.remove(&url);
            services.page.security.guessed(&url, true);
            if let Some(message) = sheet.error.take() {
                services.errors.push(ResourceError { url, kind: ResourceKind::Stylesheet, message });
            }
        }
    }

    fn sheet_arrived(&mut self, id: usize, result: Result<SubresourceResponse, String>) {
        self.sheets.in_flight -= 1;
        let url = self.sheets.sent[id].clone();
        let Some(sheet) = self.sheets.known.get_mut(&url).filter(|s| s.id == id) else { return };
        sheet.here = true;
        sheet.answered = result.is_ok();
        let (real, depth, page) = (sheet.real, sheet.depth, sheet.page.clone());
        let open = is_open(&result);
        let css = decode_css(&url, sheet_response(result, self.quirks));
        sheet.usable = css.is_ok();
        let (answered, usable) = (sheet.answered, sheet.usable);
        self.landed.extend(sheet.links.drain(..).map(|(link, number, is_sheet)| (link, number, if is_sheet { usable } else { answered })));
        let mut imports = Vec::new();
        match &css {
            Ok(css) if depth < MAX_IMPORTS => {
                let base = Url::parse(css.final_url.as_deref().unwrap_or(&url)).ok();
                imports = imports_of(&css.text, base.as_ref(), self.quirks, &self.cx);
            }
            Ok(_) => {}
            Err(message) if !real => sheet.error = Some(message.clone()),
            Err(_) => {}
        }
        sheet.imports.clone_from(&imports);
        {
            let services = &mut *self.services.borrow_mut();
            services.arrivals += u64::from(real);
            if let (Err(message), true) = (&css, real) {
                let message = message.clone();
                services.errors.push(ResourceError { url: url.clone(), kind: ResourceKind::Stylesheet, message });
            }
            if real {
                services.put_sheet(url, css.ok(), open);
            } else if !services.css.contains_key(&url) {
                services.put_sheet(url.clone(), css.ok(), open);
                services.guessed.insert(url);
            }
        }
        for request in imports.iter().filter_map(|u| import_request(u)) {
            self.want_sheet(request, real, depth + 1, &page);
        }
    }
}

/// The URL of a script, if the page may have it.
fn script_url(base: &Url, href: &str) -> Option<Url> {
    let href = crate::urls::bare(href);
    let url = (!href.is_empty()).then(|| base.join(href).ok())?;
    url.filter(|u| allowed(base, u))
}

/// Finds out what to do with a `<script>` of the document, and its nonce.
/// `touched` says that script has given it text that was no trusted type; what
/// that means for other scripts than import maps is up to the engine.
fn role(doc: &Document, node: NodeId, base: &Url, security: &PageSecurity, touched: bool) -> Role {
    if !doc.is_html_element(node) || doc.tag(node) != Some(a::SCRIPT) {
        return Role::None;
    }
    let has = |name| doc.attr(node, name).is_some();
    let nonce = SubresourceRequest::new(base.clone(), Destination::Script).with_nonce(security, doc, node).nonce;
    let module = match script_kind(doc, node) {
        ScriptKind::Data => return Role::None,
        ScriptKind::ImportMap => {
            let text = doc.text_content(node);
            if touched && security.trusted_types() != TrustedTypes::Free {
                security.trusted_types_violated("HTMLScriptElement text", &text);
                if security.trusted_types() == TrustedTypes::Required {
                    return Role::None;
                }
            }
            let allowed = security.allows_inline(CspUse::Script, &nonce, &text, "an import map");
            return if allowed { Role::ImportMap(text) } else { Role::None };
        }
        ScriptKind::Classic if has(a::NOMODULE) => return Role::None,
        ScriptKind::Classic => false,
        ScriptKind::Module => true,
    };
    let src = doc.attr(node, a::SRC);
    let destination = if module { Destination::Module } else { Destination::Script };
    let request = src
        .and_then(|src| script_url(base, src))
        .map(|u| SubresourceRequest::of_element(u, destination, doc, node).with_nonce(security, doc, node));
    let source = match (src, &request) {
        (Some(src), None) => Source::Ready(Err(format!("cannot be loaded from '{src}'"))),
        (Some(_), Some(_)) => Source::Waiting,
        (None, _) => {
            let text = doc.text_content(node);
            if text.trim().is_empty() || !security.allows_inline(CspUse::Script, &nonce, &text, "an inline script") {
                return Role::None;
            }
            Source::Ready(Ok((text, String::new())))
        }
    };
    let external = src.is_some();
    let when = if has(a::ASYNC) && (external || module) {
        When::Async
    } else if module || (has(a::DEFER) && external) {
        When::Deferred
    } else {
        When::InOrder
    };
    Role::Run(Box::new(Script { node, when, request, module, source }), nonce)
}

/// How far the scripts of a document have come.
pub(super) struct Course {
    started: Instant,
    pub phase: Phase,
    /// The script that the parser waits for.
    blocker: Option<usize>,
    /// The next of the deferred scripts.
    at: usize,
    /// How long the parser may work at a time.
    pub slice: Option<Duration>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Phase {
    Parsing,
    Deferred,
}

impl Driver {
    /// Links fetched outside the parser (including those for another viewport)
    /// need their imports too. A resize reuses the cached parent sheet.
    pub(super) fn driver_sheet(&mut self, url: String, depth: usize, result: Result<SubresourceResponse, String>) -> bool {
        let quirks = self.js.with_document(|doc| doc.quirks_mode() == lean_dom::QuirksMode::Quirks);
        let open = is_open(&result);
        let css = decode_css(&url, sheet_response(result, quirks));
        let imports = match &css {
            Ok(css) if depth < MAX_IMPORTS => {
                let base = Url::parse(css.final_url.as_deref().unwrap_or(&url)).ok();
                imports_of(&css.text, base.as_ref(), quirks, &self.cx)
            }
            Ok(_) => Vec::new(),
            Err(message) => {
                self.resource_error(url.clone(), ResourceKind::Stylesheet, message.clone());
                Vec::new()
            }
        };
        let loaded = css.is_ok();
        {
            let mut services = self.services.borrow_mut();
            services.put_sheet(url, css.ok(), open);
            services.arrivals += 1;
        }
        for mut request in imports.iter().filter_map(|u| import_request(u)) {
            if self.importing.len() >= self.opts.max_resources {
                break;
            }
            let url = request.url.to_string();
            if self.services.borrow().css.contains_key(&url) || !self.importing.insert(url.clone()) {
                continue;
            }
            request.accept = ACCEPT_CSS;
            let job = Job { request, max_bytes: self.opts.max_stylesheet_bytes, timeout: self.opts.request_timeout };
            self.blocking += 1;
            self.submit(Tag::Import(url, depth + 1), job);
        }
        loaded
    }

    /// Prepares going through the document with
    /// [`step_document`](Self::step_document).
    pub(super) fn begin_document(&mut self, slice: Option<Duration>) -> Course {
        let parsed = self.loading.as_ref().is_none_or(|l| l.is_parsed());
        if parsed {
            self.be_interactive();
        }
        let phase = if parsed { Phase::Deferred } else { Phase::Parsing };
        let mut course = Course { started: Instant::now(), phase, blocker: None, at: 0, slice };
        // Those that the parser found before there was an engine.
        for i in 0..self.scripts.len() {
            self.admit(&mut course, i);
        }
        self.collect();
        self.deliver();
        course
    }

    /// The parser has completed a script of the document.
    fn admit(&mut self, course: &mut Course, i: usize) {
        let script = &mut self.scripts[i];
        self.js.mark_script_started(script.node);
        if script.module {
            let inline = match &script.source {
                Source::Ready(Ok((text, _))) => Some(text.as_str()),
                Source::Ready(Err(_)) => return,
                _ => None,
            };
            let url = script.request.as_ref().map_or(&*self.page_url, |r| &r.url).to_string();
            let Some(module) = self.js.add_module_script(script.node, &url, inline) else { return };
            script.source = Source::Module(module);
            self.collect();
            self.deliver();
        }
        if self.scripts[i].when == When::InOrder {
            course.blocker = Some(i);
        } else if self.scripts[i].when == When::Async && self.is_ready(i) {
            self.run(i);
        }
    }

    /// Deals with a `<script>` that the parser has completed.
    fn found(&mut self, course: &mut Course, loading: &mut Loading, node: NodeId) {
        let page = self.services.borrow().page.security.clone();
        let touched = self.js.is_script_touched(node);
        match self.js.with_document(|doc| role(doc, node, &loading.base, &page, touched)) {
            Role::None => {}
            Role::ImportMap(map) => self.enter(|js| js.set_import_map(&map)),
            Role::Run(script, nonce) => {
                let i = self.scripts.len();
                loading.order_from(&mut self.orders, &page, i, &script, &nonce);
                self.scripts.push(*script);
                self.adopt(loading);
                self.admit(course, i);
            }
        }
    }

    /// Takes over what the document has sent for.
    fn adopt(&mut self, loading: &mut Loading) {
        for url in loading.preloads.drain(..) {
            self.links.module_sent(&url);
            self.early.entry(url).or_insert(None);
        }
        if self.nonce.is_empty() {
            self.nonce.clone_from(&loading.nonce);
        }
    }

    /// Lets the parser go on inside the engine. Elements of the page can react
    /// to that, so it is watched like a script.
    fn parse(&mut self, until: Option<Instant>) -> Stop {
        let services = self.services.clone();
        let stop = self.watched(|js| {
            js.run_parser(|doc| {
                let services = &mut *services.borrow_mut();
                match &mut services.feed {
                    Some(feed) => feed.run(doc, &mut services.page.security, until),
                    None => Stop::End,
                }
            })
        });
        // What the parser has made is for `look`, which has to follow.
        self.parses = true;
        self.collect();
        stop
    }

    /// The document is parsed: `readyState` is `interactive` before any of the
    /// deferred scripts runs.
    fn be_interactive(&mut self) {
        self.enter(|js| {
            js.fire_interactive();
            Ok(())
        });
    }

    /// Sends for what new elements need.
    fn look(&mut self, loading: &mut Loading) {
        self.parses = false;
        loading.orders = Some(self.orders.take());
        loading.links = std::mem::take(&mut self.links);
        let at_end = loading.is_parsed();
        self.js.with_document(|doc| if at_end { loading.look_at_end(doc) } else { let _ = loading.look(doc); });
        if let Some(orders) = loading.orders.take() {
            self.orders = orders;
        }
        self.links = std::mem::take(&mut loading.links);
        self.answers.extend(self.links.told.drain(..).map(|(link, loaded)| Answer::Resource(link, loaded)));
        self.adopt(loading);
        self.mind_links();
    }

    /// Goes on with the document: runs its next script, parses on, or waits for
    /// what is missing for `wait`.
    pub(super) fn step_document(&mut self, course: &mut Course, wait: Duration) -> Step {
        let mut loading = self.loading.take();
        let step = match (&mut loading, course.phase) {
            (Some(l), Phase::Parsing) => self.step_parser(course, l, wait),
            _ => self.step_deferred(course, loading.as_mut(), wait),
        };
        self.loading = loading;
        self.hear_sheets();
        step
    }

    /// Waits for the network. Not charged to the budget, as this is waiting for
    /// the page itself, only to the load as a whole.
    fn await_document(&mut self, wait: Duration) -> Step {
        let before = (Instant::now(), self.report.script_time);
        let step = if self.receive(Duration::ZERO) {
            Step::Ran
        } else {
            self.orders.wake.wait(wait);
            Step::Waiting
        };
        self.report.fetch_wait += self.waited_since(before);
        step
    }

    /// For `document.characterSet`.
    pub(crate) fn tell_encoding(&self) {
        let encoding = self.services.borrow().encoding;
        self.js.set_encoding(encoding.name());
    }

    fn step_parser(&mut self, course: &mut Course, loading: &mut Loading, wait: Duration) -> Step {
        if loading.receive() {
            self.tell_encoding();
        }
        if let Some(i) = course.blocker {
            let hopeful = !self.left.is_zero() && !self.overall_deadline_passed(course.started);
            let missing = loading.lacks_sheets() || (!self.is_ready(i) && self.orders.in_flight > 0);
            if missing && hopeful {
                loading.look_ahead(&mut self.orders);
                return self.await_document(wait);
            }
            course.blocker = None;
            self.run(i);
            return Step::Ran;
        }
        while self.receive(Duration::ZERO) {}
        // What was written by the last script comes before the text.
        let written = self.services.borrow_mut().feed.as_mut().map(|f| std::mem::take(&mut f.scripts)).unwrap_or_default();
        if !written.is_empty() {
            self.look(loading);
            for node in written {
                self.found(course, loading, node);
            }
            return Step::Ran;
        }
        let stop = self.parse(course.slice.map(|s| Instant::now() + s));
        if stop == Stop::End {
            let feed = self.services.borrow_mut().feed.take();
            let services = self.services.clone();
            if let Some(feed) = feed {
                self.watched(|js| js.run_parser(|doc| loading.finish(feed, doc, &mut services.borrow_mut().page.security)));
            }
            self.js.end_parsing();
            self.be_interactive();
            course.phase = Phase::Deferred;
        }
        self.look(loading);
        match stop {
            Stop::Script(node) => self.found(course, loading, node),
            Stop::Hungry => return self.await_document(wait),
            Stop::Time | Stop::End => {}
        }
        Step::Ran
    }

    fn step_deferred(&mut self, course: &mut Course, mut loading: Option<&mut Loading>, wait: Duration) -> Step {
        if let Some(l) = &mut loading {
            l.receive();
        }
        while self.scripts.get(course.at).is_some_and(|s| s.when != When::Deferred) {
            course.at += 1;
        }
        let i = course.at;
        let last = i >= self.scripts.len();
        let sheets = !last && loading.is_some_and(|l| l.lacks_sheets());
        let script = !last && !self.is_ready(i) && self.orders.in_flight > 0;
        if (sheets || script) && !self.left.is_zero() && !self.overall_deadline_passed(course.started) {
            return self.await_document(wait);
        }
        while self.receive(Duration::ZERO) {}
        self.run_ready_modules();
        if !last {
            course.at += 1;
            self.run(i);
            return Step::Ran;
        }
        self.enter(|js| {
            js.fire_dom_content_loaded();
            Ok(())
        });
        if !self.services.borrow().pictures.live {
            self.mind_pictures();
        }
        Step::Done
    }
}

impl Orders {
    /// Hands everything over and leaves an idle copy.
    fn take(&mut self) -> Orders {
        let empty = Orders::new(&self.client, &self.budget, self.workers, &self.wake);
        std::mem::replace(self, empty)
    }
}

#[test]
fn resting_releases_load_tables_and_keeps_streams() {
    let client = Arc::new(Client::new(Default::default()));
    let budget = Arc::new(Budget::new(&LoadOptions::default(), Instant::now()));
    let mut orders = Orders::new(&client, &budget, 4, &Wake::default());
    orders.ahead.reserve(128);
    orders.ready.reserve(128);
    orders.flights.reserve(128);
    let id = orders.note(
        Url::parse("https://example.test/").unwrap(),
        Patience::Endless,
    );
    orders.rest(1);
    assert_eq!(orders.ahead.capacity() + orders.ready.capacity(), 0);
    assert!(orders.flights.capacity() < 128);
    assert_eq!(orders.awaited(), 1);
    orders.landed(id);
    assert_eq!(orders.awaited(), 0);
}
