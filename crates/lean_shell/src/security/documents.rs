//! The documents that the browser has given to one page process: that of the
//! tab, and those of the frames in it. All of them are of one site.
//!
//! **A document of another site never gets into the process.** The browser
//! fetches it as any other, sees where the redirects have led, and hands it
//! over only if that is the site of the page. Such a frame has to live in a
//! process of its own: who has set [`Documents::give_away`] gets the document, and
//! the page a number for the frame, which is the same whatever became of it.
//! Without that, the frame stays empty.
//!
//! In the process of such a far frame the document around it is not among the
//! others. It is known here all the same ([`Documents::embed`]), so that the frame
//! can go elsewhere under the rules of the page that it is in.
//!
//! The page process names documents by numbers. That only chooses among those
//! it has anyway: each process has a list of its own. In which far frame of the process
//! a document is, the browser knows since it was asked for, and goes by that. What a document sets with
//! `<meta>` is added to its record ([`Documents::restrict`]); requests, sockets and
//! links that have begun keep the record as it was.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock, PoisonError};

use lean_ipc::frame_want::{Framed, Lent, Shown, EMBEDDER, FAR, FIRST, UNKNOWN};
use lean_ipc::still::MAX_DOCUMENT;
use lean_ipc::want::{Got, Meta, Want, MAX_FORM, MAX_HEAD, MAX_HEADER, MAX_HEADERS};
use lean_net::CancelHandle;
use lean_style::Url;

use super::csp::Policy;
use super::fetch::{StreamPart, Upload};
use super::frame::Embedding;
use super::fullscreen::Grants;
use super::judge::Judge;
use super::made::MadePage;
use super::navigate::{Confinement, Initiator};
use super::origin::{is_trustworthy, Origin};
use super::page::PageSecurity;
use crate::blocker::Kind;
use crate::session::{Arrived, FormBody, Navigation, PageBody, Reply, SessionOptions, Whole};

/// Documents that are kept. The page does not say which of them are gone, so
/// the oldest go, but for that of the tab.
const KEPT: usize = 512;
/// Longest origin: 253 for the name of the host, and what is around that.
const MAX_ORIGIN: usize = 280;

/// What the browser knows of the documents of one page process.
pub struct Documents {
    /// Where the page is from.
    home: Origin,
    all: Mutex<All>,
    /// It was said that a frame stays empty.
    said: AtomicBool,
    away: OnceLock<Box<dyn Fn(Away) -> Option<u32> + Send + Sync>>,
}

/// The document around a far frame, and what that takes away from it.
#[derive(Clone)]
pub struct Embedder {
    judge: Judge,
    sandbox: Vec<String>,
    lent: Lent,
}

impl Embedder {
    /// How many documents are around the frame.
    pub fn depth(&self) -> usize {
        1 + self.judge.security.framing.as_ref().map_or(0, |f| f.hosts().count())
    }

    /// Whether all documents around the frame came over a safe connection.
    pub fn is_safe(&self) -> bool {
        let security = &self.judge.security;
        is_trustworthy(&security.url) && security.framing.as_ref().is_none_or(|f| f.is_safe())
    }

    /// What the frame lets whom do: nothing that the document around it may not.
    pub fn lent(&self) -> Lent {
        self.judge.security.rights.hand_on(self.lent.clone())
    }

    /// Fetches a document again that was in the frame before, for its history. It may
    /// have moved to another site, and what is around the frame is asked as at first.
    /// Who has led there is not known any more, so it is a stranger.
    pub fn again(&self, url: &str) -> Result<Landed, String> {
        let security = &self.judge.security;
        let embedding = Embedding::new(&security.silent(), None).within(&Confinement::from_words(&self.sandbox)).with_grants(Grants::from(&self.lent));
        let nowhere = Url::parse("data:,").map_err(|e| e.to_string())?;
        let by = Initiator { sandbox: security.tab().clone(), may_save: false, ..Initiator::again(nowhere, security.space()) };
        let to = Navigation { url: url.to_owned(), initiator: Some(by), ..Navigation::default() };
        let reply = Arrived::fetch_for(&self.judge.client, &to, SessionOptions::default(), Some(&embedding), CancelHandle::new());
        match reply {
            Ok(Reply::Page(arrived)) => landed_of(*arrived, self.sandbox.clone(), false),
            Ok(_) => Err("it is no page".into()),
            Err(why) => Err(why.to_string()),
        }
    }
}

fn landed_of(arrived: Arrived, sandbox: Vec<String>, posted: bool) -> Result<Landed, String> {
    let judge = arrived.judge();
    let (whole, body, referrer) = arrived.into_framed_parts(MAX_DOCUMENT)?;
    check_headers(&whole.headers)?;
    Ok(Landed { judge, whole, body, sandbox, referrer, posted })
}

/// A document of another site than the process that has asked for it.
pub struct Away {
    /// The far frame that goes on to it, by the number in its process. `None` for a
    /// frame that was in the process of the page around it.
    pub from: Option<u32>,
    /// Replaces the current entry if the frame goes on.
    pub replace: bool,
    /// What is around the frame.
    pub around: Embedder,
    /// The far frame in which the document is that has asked, by the number in its
    /// process. `None` for one that is in none.
    pub room: Option<u32>,
    /// The document, or why there is none.
    pub landed: Result<Landed, String>,
    /// The origin that the page around it may know, empty for one like no other.
    pub origin: String,
}

/// A document of another site whose head has arrived.
pub struct Landed {
    /// How it is judged.
    pub judge: Judge,
    /// What the process gets that shows it, without the bytes.
    pub whole: Whole,
    /// They come after it. If nobody wants them, the request ends.
    pub body: PageBody,
    /// What sandboxes allow it.
    pub sandbox: Vec<String>,
    /// Its `document.referrer`.
    pub referrer: String,
    /// It is the answer to a form with a body, or what that has led to.
    pub posted: bool,
}

impl Landed {
    /// What the process with the page is sent of it if it is of that site after all.
    /// `document` is its number there. How long it is nobody knows yet.
    pub fn into_got(self, document: u32) -> (Got, PageBody) {
        (got_of(self.whole, self.referrer, self.judge.hides(), document, 0).0, self.body)
    }
}

fn got_of(whole: Whole, referrer: String, hides: bool, document: u32, length: u32) -> (Got, Vec<u8>) {
    let shown = Some(Shown { document, kind: whole.kind, referrer, hides });
    (Got { status: 200, headers: whole.headers, final_url: whole.url, charset: whole.charset, length, shown, ..Got::default() }, whole.bytes)
}

/// The document of a frame.
struct Kept {
    judge: Arc<Judge>,
    /// The far frame that it is in, or that shows it. It stays there.
    room: Option<u32>,
}

struct All {
    /// That of the tab.
    first: Arc<Judge>,
    /// Those of frames, and the last number that was given to one.
    framed: BTreeMap<u32, Kept>,
    last: u32,
    /// What is around the far frames in the process, by the numbers of these.
    around: BTreeMap<u32, Embedder>,
    /// Those far frames in which a document is that was the answer to a form with a body:
    /// it cannot be fetched again.
    posted: BTreeSet<u32>,
}

impl Documents {
    /// Of a process that shows this document in a tab.
    pub fn new(first: Judge) -> Documents {
        // By the address: a sandbox takes the origin away, not the site.
        let home = Origin::of(first.security.url());
        let all = All { first: Arc::new(first), framed: BTreeMap::new(), last: FIRST, around: BTreeMap::new(), posted: BTreeSet::new() };
        Documents { home, all: Mutex::new(all), said: AtomicBool::new(false), away: OnceLock::new() }
    }

    fn lock(&self) -> MutexGuard<'_, All> {
        self.all.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// The document of the tab.
    pub fn first(&self) -> Arc<Judge> {
        self.lock().first.clone()
    }

    /// All of them are gone, also if somebody still looks at what is known of them.
    pub(crate) fn leave_services(&self) {
        let all: Vec<Arc<Judge>> = {
            let all = self.lock();
            std::iter::once(&all.first).chain(all.framed.values().map(|kept| &kept.judge)).cloned().collect()
        };
        all.iter().for_each(|judge| judge.security.leave_services());
    }

    /// Whether that is the number of the document of the tab, or of the first far frame.
    pub fn is_first(&self, number: u32) -> bool {
        number == FIRST
    }

    /// The one with a number, unless it is long gone.
    pub fn get(&self, number: u32) -> Option<Arc<Judge>> {
        self.get_with_room(number).map(|(judge, _)| judge)
    }

    /// The same, and the far frame that it is in.
    fn get_with_room(&self, number: u32) -> Option<(Arc<Judge>, Option<u32>)> {
        let all = self.lock();
        if number == FIRST {
            return Some((all.first.clone(), None));
        }
        all.framed.get(&number).map(|kept| (kept.judge.clone(), kept.room))
    }

    /// The one with a number, if it is in the process of the page.
    pub fn get_near(&self, number: u32) -> Option<Arc<Judge>> {
        self.get_with_room(number).filter(|(_, room)| room.is_none()).map(|(judge, _)| judge)
    }

    /// The one with a number, if it was given out for this far frame, or for one in it
    /// that is of this process, too; and all that the frame takes away is taken from it.
    /// The process has other frames, and may say that a document of one of those speaks.
    pub fn get_in(&self, frame: u32, number: u32) -> Option<Arc<Judge>> {
        let (judge, _) = self.get_with_room(number).filter(|(_, room)| *room == Some(frame))?;
        let all = self.lock();
        let boxes = &all.around.get(&frame)?.sandbox;
        let is_in = boxes.iter().all(|words| judge.security.policies().contains(&Policy::of_sandbox(words)));
        is_in.then_some(judge)
    }

    /// Holds against a document what it has set itself, for what it asks for from
    /// now on. This only ever forbids more. One that is gone asks for nothing.
    pub fn restrict(&self, number: u32, meta: &Meta) {
        let all = &mut *self.lock();
        let judge = if number == FIRST { Some(&mut all.first) } else { all.framed.get_mut(&number).map(|kept| &mut kept.judge) };
        if let Some(judge) = judge {
            Arc::make_mut(judge).restrict(meta);
        }
    }

    /// Documents of other sites go to `away`, which may wait. It returns the number of
    /// the frame, or `None` if that has to stay empty.
    pub fn give_away(&self, away: impl Fn(Away) -> Option<u32> + Send + Sync + 'static) {
        // The first one stays.
        let _ = self.away.set(Box::new(away));
    }

    /// The far frame with this number is in the process, and this is around it. `posted`: see
    /// [`Landed::posted`].
    pub fn embed(&self, frame: u32, around: Embedder, posted: bool) {
        let mut all = self.lock();
        all.around.insert(frame, around);
        if posted {
            all.posted.insert(frame);
        }
    }

    /// Whether the document of a far frame, or one of this process in it, was the answer to
    /// a form with a body.
    pub fn has_posted(&self, frame: u32) -> bool {
        self.lock().posted.contains(&frame)
    }

    /// It is gone.
    pub fn unembed(&self, frame: u32) {
        let mut all = self.lock();
        all.around.remove(&frame);
        all.posted.remove(&frame);
    }

    /// The site of this process, for what is counted by site; "" if it has none.
    pub fn site_of_home(&self) -> String {
        if self.home.is_opaque() { String::new() } else { self.home.site() }
    }

    /// Whether an origin, as text, is one of the site of this process.
    pub fn is_origin_of_home(&self, origin: &str) -> bool {
        self.origin_of_home(origin).is_some()
    }

    /// The same, and how that origin is written: a process may say an address instead,
    /// with anything behind it. None is longer than a name on the network can be. If a
    /// sandbox takes the origin of the first one away, no other there has one.
    pub fn origin_of_home(&self, origin: &str) -> Option<String> {
        if self.first().security.origin().is_opaque() {
            return None;
        }
        let url = Url::parse(origin).ok().filter(|url| self.is_home(url))?;
        Some(Origin::of(&url).to_string()).filter(|own| own.len() <= MAX_ORIGIN)
    }

    /// Whether a letter for the origin `target` may go to a document of the page with
    /// this process, the tab's own or one in it. The process checks once more, against
    /// the document that is there by then; what is for another site must not get there
    /// at all, as it may have been taken over.
    pub fn may_read(&self, tab: bool, target: &str) -> bool {
        match target {
            "*" => true,
            // The origin of nobody, or of everybody without one.
            "null" => false,
            _ if tab => self.first().origin() == target,
            _ => self.is_origin_of_home(target),
        }
    }

    /// Whether the document is of the site of this process.
    pub fn is_of_home(&self, judge: &Judge) -> bool {
        self.is_home(judge.security.url())
    }

    /// Notes a document that the process gets, in the far frame `room` or in none.
    /// Returns its number, `None` if these are used up.
    pub fn add(&self, room: Option<u32>, judge: Judge) -> Option<u32> {
        let mut all = self.lock();
        let number = all.last.checked_add(1).filter(|n| *n < EMBEDDER)?;
        all.last = number;
        all.framed.insert(number, Kept { judge: Arc::new(judge), room });
        if all.framed.len() > KEPT {
            all.framed.pop_first();
        }
        Some(number)
    }

    /// Who leads somewhere. An unknown document is a stranger: it has no address
    /// that anybody hears of, and gets the cookies of a stranger.
    ///
    /// So is the document around a far frame, whatever the process of the frame says:
    /// it is of another site. When that one leads the frame, its own process asks.
    /// Its number only chooses under whose rules the frame is.
    fn initiator(&self, number: u32, form: bool) -> Option<Initiator> {
        if number >= EMBEDDER {
            let (nowhere, first) = (Url::parse("data:,").ok()?, self.first());
            let again = Initiator::again(nowhere, first.security.space());
            return Some(Initiator { sandbox: first.security.tab().clone(), may_save: false, ..again });
        }
        let by = self.get(number)?;
        Some(if form { by.security.as_form_initiator() } else { by.security.as_initiator() })
    }

    /// Where a document of the page wants the tab, or a new one, to go. `None` for
    /// an address that a page does not lead to.
    pub fn navigation(&self, by: u32, url: &str, post: Option<(String, Vec<u8>)>, form: bool, new_tab: bool) -> Option<Navigation> {
        let to = Url::parse(url).ok()?;
        if !matches!(to.scheme(), "http" | "https") && to.as_str() != "about:blank" {
            return None;
        }
        // Nothing but a form has a body.
        let mut initiator = self.initiator(by, form || post.is_some())?;
        if new_tab {
            // The sandbox of a document goes along into tabs that it opens. That
            // of an unknown one is not known.
            initiator.sandbox = self.get(by)?.security.sandbox_of_popups();
        }
        let post = match post {
            Some((kind, bytes)) => Some(form_body(kind, bytes)?),
            None => None,
        };
        Some(Navigation { url: to.into(), post, initiator: Some(initiator), ..Navigation::default() })
    }

    /// The same for what a document of the page has made under a `blob:` address, which
    /// comes with the bytes. Whose it is, and what holds for it, is what the browser
    /// knows of that document, and the address has to fit it. `None` if it does not, if
    /// the document is unknown, or if it may not open tabs. A worker with policies of its
    /// own is not known here; those of the page count.
    pub fn to_made(&self, by: u32, url: &str, mime: &str, bytes: Vec<u8>, new_tab: bool) -> Option<Navigation> {
        let judge = self.get(by)?;
        let to = Url::parse(url).ok()?;
        // A frame does not lead the page there, as nothing does that in a frame.
        if (new_tab && !judge.may_open_tabs()) || (!new_tab && by != FIRST) {
            return None;
        }
        let made = MadePage::new(&judge.security, &to, mime, bytes).ok()?;
        let mut initiator = Initiator { made: Some(made), ..judge.security.as_initiator() };
        if new_tab {
            initiator.sandbox = judge.security.sandbox_of_popups();
        }
        Some(Navigation { url: to.into(), initiator: Some(initiator), ..Navigation::default() })
    }

    /// Fetches what the page process wants, and returns what it may have.
    pub fn fetch(&self, want: Want) -> Result<(Got, Vec<u8>), String> {
        self.fetch_with(want, None)
    }

    /// The same with a body that comes in pieces.
    pub fn fetch_with(&self, mut want: Want, upload: Option<Upload>) -> Result<(Got, Vec<u8>), String> {
        // A far frame goes on. What is around it is not in its process, so what that
        // allows is not for the process to say.
        if let Some(number) = want.document.checked_sub(EMBEDDER).filter(|_| want.document != UNKNOWN) {
            let around = self.lock().around.get(&number).cloned().ok_or("a frame that is gone")?;
            let frame = want.frame.take().ok_or("not the document of a frame")?;
            let frame = Framed { sandbox: around.sandbox.clone(), lent: around.lent.clone(), ..frame };
            return self.frame(&around.judge, Some(number), (want, upload), frame, Some(number));
        }
        let (judge, room) = self.get_with_room(want.document).ok_or("a request of a document that is gone")?;
        match want.frame.take() {
            Some(frame) => self.frame(&judge, room, (want, upload), frame, None),
            None => judge.fetch_with(want, upload),
        }
    }

    /// The same for what script of a document reads while it arrives, see
    /// [`Judge::stream`].
    pub fn stream(&self, want: Want, upload: Option<Upload>, cancel: &CancelHandle, sink: &mut dyn FnMut(StreamPart) -> bool) -> Result<(), String> {
        if want.frame.is_some() {
            return Err("the document of a frame comes as a whole".into());
        }
        let judge = self.get(want.document).ok_or("a request of a document that is gone")?;
        judge.stream(want, upload, cancel, sink)
    }

    /// Whether a document from there may be in the process.
    fn is_home(&self, url: &Url) -> bool {
        self.home.same_site(&Origin::of(url))
    }

    /// What the page hears of a frame of another site. It is said here once, as a
    /// page can have any number of them.
    fn stays_empty(&self) -> String {
        if !self.said.swap(true, Ordering::Relaxed) {
            eprintln!("leanium: note: a frame of another site in {} stays empty: it needs a process of its own", self.first().url());
        }
        "a frame of another site needs a process of its own, which there is not yet".into()
    }

    /// Has another process show the document, and says what this one hears of it.
    fn send_away(&self, away: Away, asked: Url) -> Result<(Got, Vec<u8>), String> {
        let (from, origin) = (away.from, away.origin.clone());
        let Some(frame) = self.away.get().and_then(|give| give(away)) else { return Err(self.stays_empty()) };
        if from.is_some() {
            // It is told of its end in another way.
            return Ok((Got { status: 204, ..Got::default() }, Vec::new()));
        }
        let shown = Some(Shown { document: frame, kind: FAR, referrer: origin, hides: self.first().hides() });
        Ok((Got { status: 200, final_url: asked.into(), shown, ..Got::default() }, Vec::new()))
    }

    /// The document of a frame in the one of `judge`, which is in the far frame `room`.
    /// `from` is the number of the frame if it is a far one, which is the room then.
    fn frame(&self, judge: &Judge, room: Option<u32>, (want, upload): (Want, Option<Upload>), frame: Framed, from: Option<u32>) -> Result<(Got, Vec<u8>), String> {
        let url = Url::parse(&want.url).map_err(|e| e.to_string())?;
        if !matches!(url.scheme(), "http" | "https") {
            return Err("the URL is not allowed".into());
        }
        let at_home = self.is_home(&url);
        // The page hears of refusals in its own process, not here.
        let embedding = Embedding::new(&judge.security.silent(), None).within(&Confinement::from_words(&frame.sandbox)).with_grants(Grants::from(&frame.lent));
        let post = if want.method == "POST" {
            let kind = want.headers.into_iter().find(|(name, _)| name.eq_ignore_ascii_case("content-type"));
            let kind = kind.map(|(_, kind)| kind).unwrap_or_default();
            // Before it is read, as the page must not have it sent for nothing.
            form_body(kind.clone(), Vec::new()).ok_or("no form sends that")?;
            let body = match upload {
                Some(upload) if want.length as usize != upload.len() || upload.len() > MAX_FORM => return Err("a form that is too large, or not there".into()),
                Some(upload) => upload.whole()?,
                None if want.length > 0 => return Err("a form that is not there".into()),
                None => want.body,
            };
            Some(form_body(kind, body).ok_or("no form sends that")?)
        } else {
            None
        };
        // Here, so that no process is started for it.
        judge.security.check_blocker(judge.client.profile(), &url, Kind::Frame)?;
        let (asked, posted) = (url.clone(), post.is_some());
        let around = Embedder { judge: judge.clone(), sandbox: frame.sandbox, lent: frame.lent };
        let initiator = self.initiator(frame.led_by, frame.form || post.is_some()).ok_or("led by a document that is gone")?;
        let to = Navigation { url: url.into(), post, initiator: Some(initiator), ..Navigation::default() };
        let options = SessionOptions::default();
        let arrived = match Arrived::fetch_for(&judge.client, &to, options, Some(&embedding), CancelHandle::new()) {
            Ok(Reply::Page(arrived)) if self.is_home(arrived.security().url()) && (from.is_none() || self.first().may_share(&arrived.judge())) => *arrived,
            // What came of it is not for the page to know: whether the user is
            // signed in there, for instance.
            Ok(Reply::Page(arrived)) => {
                let own = arrived.judge();
                let origin = Some(own.security.origin()).filter(|o| !o.is_opaque()).map(Origin::to_string).unwrap_or_default();
                let landed = landed_of(*arrived, around.sandbox.clone(), posted);
                return self.send_away(Away { from, replace: frame.replace, around, room, landed, origin }, asked);
            }
            // Nothing changes, there as here.
            Ok(Reply::Nothing | Reply::File(_)) if from.is_some() => return Ok((Got { status: 204, ..Got::default() }, Vec::new())),
            other if !at_home => {
                let why = match other {
                    Err(why) => why.to_string(),
                    Ok(_) => "it is no page".into(),
                };
                let origin = Origin::of(&asked).to_string();
                return self.send_away(Away { from, replace: frame.replace, around, room, landed: Err(why), origin }, asked);
            }
            Ok(Reply::Nothing) => return Ok((Got { status: 204, ..Got::default() }, Vec::new())),
            // Dropped, which ends the request.
            Ok(Reply::File(_)) => return Err("what is no page is not shown or saved in a frame of a page process yet".into()),
            Err(why) => return Err(why.to_string()),
        };
        let own = arrived.judge();
        let (whole, referrer) = arrived.into_framed(MAX_DOCUMENT)?;
        check_headers(&whole.headers)?;
        let length = u32::try_from(whole.bytes.len()).map_err(|e| e.to_string())?;
        let document = self.add(room, own).ok_or("too many documents")?;
        if let Some(room) = room {
            let all = &mut *self.lock();
            if posted && all.around.contains_key(&room) {
                all.posted.insert(room);
            } else if from.is_some() {
                // All that was in the frame before is gone.
                all.posted.remove(&room);
            }
        }
        Ok(got_of(whole, referrer, judge.hides(), document, length))
    }
}

/// Whether the headers that restrict a document can all be sent: one that is left
/// out would not hold.
fn check_headers(headers: &[(String, String)]) -> Result<(), String> {
    let all: usize = headers.iter().map(|(name, value)| name.len() + value.len() + 8).sum();
    let long = headers.iter().any(|(name, value)| name.len().max(value.len()) > MAX_HEADER);
    if long || all > MAX_HEAD || headers.len() > MAX_HEADERS {
        return Err("the policy of the document is too long".into());
    }
    Ok(())
}

impl Embedding {
    /// In the process of a far frame: what is around that. Little is known of it here,
    /// and nothing is judged by that but where a document finds itself; the browser
    /// knows the rest by the number.
    pub(crate) fn far(origin: Option<&str>, frame: u32, sandbox: &[String], lent: &Lent) -> Embedding {
        let url = origin.and_then(|o| Url::parse(o).ok()).or_else(|| Url::parse("data:,").ok());
        let blank = || Url::parse("about:blank").unwrap_or_else(|_| unreachable!("a URL"));
        let page = PageSecurity::new(&url.unwrap_or_else(blank), &[], None).numbered(EMBEDDER.saturating_add(frame));
        Embedding::new(&page.silent(), None).within(&Confinement::from_words(sandbox)).with_grants(Grants::from(lent))
    }
}

/// What a form sends. `None` for a type that no form has: another site would
/// get, with cookies, what it is otherwise asked about before.
fn form_body(kind: String, bytes: Vec<u8>) -> Option<FormBody> {
    let bare = kind.split(';').next().unwrap_or("").trim().to_ascii_lowercase();
    let known = matches!(bare.as_str(), "application/x-www-form-urlencoded" | "multipart/form-data" | "text/plain");
    (known && kind.bytes().all(|b| (0x20..0x7f).contains(&b))).then(|| FormBody { kind, bytes, files: Vec::new() })
}

impl PageSecurity {
    /// See [`numbered`](Self::numbered).
    pub(crate) fn document_number(&self) -> Option<u32> {
        self.document
    }

    /// In a page process: the number by which the browser knows the document.
    pub(crate) fn numbered(mut self, number: u32) -> PageSecurity {
        self.document = Some(number);
        self
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn documents(page: &str, headers: &[(&str, &str)]) -> Documents {
        let headers: Vec<_> = headers.iter().map(|(k, v)| ((*k).to_owned(), (*v).to_owned())).collect();
        let client = Arc::new(lean_net::Client::new(lean_net::ClientConfig::default()));
        Documents::new(Judge { security: PageSecurity::new(&Url::parse(page).unwrap(), &headers, None), client })
    }

    #[test]
    fn a_sandbox_cannot_speak_for_an_extension() {
        let url = "https://abcdefghijklmnopabcdefghijklmnop.extension.invalid/page";
        assert_eq!(documents(url, &[]).first().world_url(), Some(url));
        let boxed = documents(url, &[("content-security-policy", "sandbox allow-scripts")]);
        assert!(boxed.first().world_url().is_none());
    }

    #[test]
    fn what_is_sandboxed_is_with_its_like() {
        let judge = |page: &str, policy: &str| (*documents(page, &[("content-security-policy", policy)]).first()).clone();
        let (one, other) = (judge("https://a.test/1", ""), judge("https://www.a.test/2", ""));
        let (boxed, third) = (judge("https://a.test/1", "sandbox allow-scripts"), judge("https://b.test/", ""));
        assert!(one.may_share(&other) && !one.may_share(&third));
        assert!(!one.may_share(&boxed) && !boxed.may_share(&one));
        // With others in a sandbox, by their address. They stay strangers to each other.
        let (near, far) = (judge("https://www.a.test/2", "sandbox"), judge("https://b.test/", "sandbox"));
        assert!(boxed.may_share(&near) && !boxed.may_share(&far) && boxed.security.origin() != near.security.origin());
        assert!(boxed.security.cache_site() != near.security.cache_site());
        let nowhere = judge("data:text/html,x", "");
        assert!(!nowhere.may_share(&nowhere) && !nowhere.may_share(&boxed) && !boxed.may_share(&nowhere));
        // The process of those has no origin that it could write or read letters as.
        let (all, apart) = (Documents::new(one), Documents::new(boxed));
        assert!(all.may_read(false, "https://a.test") && all.origin_of_home("https://a.test").is_some());
        assert!(!apart.may_read(false, "https://a.test") && apart.origin_of_home("https://a.test").is_none());
        assert!(apart.may_read(false, "*") && !apart.may_read(false, "null") && !apart.may_read(false, ""));
    }

    fn frame(url: &str) -> Want {
        Want { url: url.into(), frame: Some(Framed::default()), ..Want::default() }
    }

    #[test]
    fn the_browser_asks_the_policies_that_it_knows() {
        let all = documents("https://a.test/", &[("content-security-policy", "frame-src 'none'")]);
        // Refused before anything is sent.
        assert!(all.fetch(frame("https://a.test/in")).is_err_and(|why| why.contains("ecurity policy")));
        let all = documents("https://a.test/", &[]);
        // Refused as well, but the page does not hear why.
        assert!(all.fetch(frame("http://a.test/in")).is_err_and(|why| why.contains("another site")));
        assert!(all.fetch(frame("file:///etc/hosts")).is_err());
        assert!(all.fetch(Want { document: 3, ..frame("https://a.test/in") }).is_err_and(|why| why.contains("gone")));
    }

    #[test]
    fn who_leads_is_known_by_number() {
        let all = documents("https://a.test/", &[("content-security-policy", "sandbox allow-popups allow-same-origin")]);
        let first = all.navigation(FIRST, "https://b.test/", None, false, false).unwrap().initiator.unwrap();
        assert_eq!(first.url.as_str(), "https://a.test/");
        // Its sandbox goes along into a new tab.
        let popup = all.navigation(FIRST, "https://b.test/", None, false, true).unwrap().initiator.unwrap();
        assert!(popup.sandbox.sandboxes("allow-scripts"));
        let stranger = all.navigation(UNKNOWN, "https://b.test/", None, false, false).unwrap().initiator.unwrap();
        assert!(stranger.origin.is_opaque() && stranger.url.as_str() == "data:,");
        assert!(all.navigation(UNKNOWN, "https://b.test/", None, false, true).is_none());
        assert!(all.navigation(7, "https://b.test/", None, false, false).is_none());
    }

    #[test]
    fn a_process_shows_only_what_its_own_documents_made() {
        let page = documents("https://a.test/shop", &[("content-security-policy", "img-src 'none'")]);
        let lead = |url: &str, by| page.to_made(by, url, "text/html", b"x".to_vec(), true);
        let to = lead("blob:https://a.test/1#here", FIRST).unwrap();
        assert_eq!(to.url, "blob:https://a.test/1#here");
        assert_eq!(to.initiator.unwrap().origin.to_string(), "https://a.test");
        for forged in ["blob:https://bank.test/1", "blob:null/1", "https://a.test/1", "blob:http://a.test/1"] {
            assert!(lead(forged, FIRST).is_none(), "{forged}");
        }
        assert!(lead("blob:https://a.test/1", 77).is_none(), "of a document that nobody knows");
        assert!(page.navigation(FIRST, "blob:https://a.test/1", None, false, false).is_none(), "without what is there");
        // In a sandbox it opens nothing, and what it makes has no origin of others.
        let boxed = documents("https://a.test/", &[("content-security-policy", "sandbox allow-scripts")]);
        assert!(boxed.to_made(FIRST, "blob:null/1", "", Vec::new(), true).is_none());
        let to = boxed.to_made(FIRST, "blob:null/1", "", Vec::new(), false).unwrap();
        assert!(to.initiator.unwrap().origin.is_opaque());
    }

    /// The process of a far frame says that the page around it leads the frame to
    /// that site, or a frame in the frame: with the cookies and the origin of the page
    /// that would be a request in its name.
    #[test]
    fn a_far_frame_does_not_speak_for_the_page_around_it() {
        use std::io::{BufRead, BufReader, Read, Write};
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let bank = format!("http://{}", listener.local_addr().unwrap());
        let server = std::thread::spawn(move || {
            let request = |_| {
                let (mut stream, _) = listener.accept().unwrap();
                let mut from = BufReader::new(stream.try_clone().unwrap());
                let lines = from.by_ref().lines().map_while(Result::ok);
                let head: Vec<String> = lines.take_while(|l| !l.is_empty()).map(|l| l.to_ascii_lowercase()).collect();
                from.read_exact(&mut [0]).unwrap();
                stream.write_all(b"HTTP/1.1 204 X\r\nconnection: close\r\n\r\n").unwrap();
                head
            };
            [0, 1].map(request)
        });
        let client = Arc::new(lean_net::Client::new(lean_net::ClientConfig::default()));
        let judge = |url: &str| {
            let security = PageSecurity::new(&Url::parse(url).unwrap(), &[], Some(lean_net::AddressSpace::Loopback));
            Judge { security, client: client.clone() }
        };
        let frames = Documents::new(judge("http://evil.test/"));
        let around = Embedder { judge: judge(&format!("{bank}/page")), sandbox: Vec::new(), lent: Lent::default() };
        frames.embed(8, around.clone(), true);
        frames.embed(7, around, false);
        assert!(frames.has_posted(8) && !frames.has_posted(7));
        frames.unembed(8);
        assert!(!frames.has_posted(8));
        let page = EMBEDDER | 7;
        for form in [false, true] {
            let by = frames.initiator(page, form).unwrap();
            assert!(by.origin.is_opaque() && by.url.as_str() == "data:,");
        }
        for document in [page, FIRST] {
            let sent = Want {
                document,
                method: "POST".into(),
                url: format!("{bank}/transfer"),
                headers: vec![("content-type".into(), "text/plain".into())],
                body: b"a".to_vec(),
                frame: Some(Framed { led_by: page, form: true, ..Framed::default() }),
                ..Want::default()
            };
            // The frame stays as it is, and the one in it stays empty.
            assert_eq!(frames.fetch(sent).is_ok(), document == page);
        }
        for head in server.join().unwrap() {
            assert!(head[0].starts_with("post /transfer"), "{head:?}");
            assert!(head.contains(&"origin: null".to_owned()) && !head.iter().any(|l| l.starts_with("referer")), "{head:?}");
        }
    }

    /// One process has a frame in a sandbox and one without.
    #[test]
    fn a_frame_in_a_sandbox_has_no_document_from_outside() {
        let around = documents("https://a.test/", &[]).first();
        let all = documents("https://b.test/", &[]);
        let sandbox = |words: &[&str]| words.iter().map(|w| (*w).to_owned()).collect::<Vec<_>>();
        let mut numbers = Vec::new();
        for (frame, words) in [(1, sandbox(&["allow-scripts"])), (2, sandbox(&[]))] {
            let embedding = Embedding::new(&around.security, None).within(&Confinement::from_words(&words));
            let security = embedding.document(&Url::parse("https://b.test/in").unwrap(), &[], None);
            // One in it is in the same sandbox.
            let inner = Embedding::new(&security, None).document(&Url::parse("https://b.test/deep").unwrap(), &[], None);
            all.embed(frame, Embedder { judge: (*around).clone(), sandbox: words, lent: Lent::default() }, false);
            numbers.push([security, inner].map(|security| all.add(Some(frame), Judge { security, client: around.client.clone() }).unwrap()));
        }
        let (boxed, free) = (numbers[0], numbers[1]);
        assert!(boxed.iter().all(|n| all.get_in(1, *n).is_some_and(|judge| judge.origin() == "null")));
        assert!(free.iter().all(|n| all.get_in(1, *n).is_none() && all.get_in(2, *n).is_some()));
        // Nor is there anything in a frame that is gone.
        all.unembed(2);
        assert!(all.get_in(2, free[0]).is_none());
    }

    /// Two frames that allow the same differ all the same: a document of one of them
    /// does not speak in the other, and a frame in it is in that one for good.
    #[test]
    fn a_document_stays_in_the_frame_that_it_was_given_to() {
        let all = documents("https://b.test/", &[]);
        let judge = || (*all.first()).clone();
        let [one, two] = [1, 2].map(|room| {
            all.embed(room, Embedder { judge: judge(), sandbox: Vec::new(), lent: Lent::default() }, false);
            all.add(Some(room), judge()).unwrap()
        });
        let own = all.add(None, judge()).unwrap();
        assert!(all.get_in(1, one).is_some() && all.get_in(2, two).is_some());
        assert!(all.get_in(2, one).is_none() && all.get_in(1, two).is_none());
        assert!([own, FIRST].iter().all(|n| all.get(*n).is_some() && all.get_in(1, *n).is_none()));
        let asked = Arc::new(Mutex::new(Vec::new()));
        let heard = asked.clone();
        all.give_away(move |away| {
            heard.lock().unwrap().push((away.from, away.room));
            Some(9)
        });
        // Nobody is there, which is said to the one who gives them away.
        for document in [one, two, own, EMBEDDER | 2] {
            assert!(all.fetch(Want { document, ..frame("http://127.0.0.1:1/") }).is_ok());
        }
        assert_eq!(*asked.lock().unwrap(), [(None, Some(1)), (None, Some(2)), (None, None), (Some(2), Some(2))]);
    }

    #[test]
    fn origins_are_told_as_they_are_written() {
        let all = documents("https://a.test/", &[]);
        let told = |origin: &str| all.origin_of_home(origin);
        for own in ["https://a.test", "https://in.a.test", "https://a.test:8"] {
            assert_eq!(told(own).as_deref(), Some(own));
        }
        let long = format!("https://x.a.test/{}", "a".repeat(4000));
        assert_eq!(told(&long).as_deref(), Some("https://x.a.test"));
        assert_eq!(told("https://user:secret@A.test:443/?q#f").as_deref(), Some("https://a.test"));
        assert!(told(&format!("https://{}a.test", "a.".repeat(1500))).is_none());
        assert!(told("https://b.test").is_none() && told("null").is_none() && told("").is_none());
    }

    #[test]
    fn letters_for_other_sites_do_not_reach_the_process() {
        let all = documents("https://a.test:8/page", &[]);
        for tab in [true, false] {
            assert!(all.may_read(tab, "*") && all.may_read(tab, "https://a.test:8"));
            for other in ["https://client.test", "null", "", "http://a.test:8", "https://a.test.evil.test:8"] {
                assert!(!all.may_read(tab, other), "{other}");
            }
        }
        // Which of its own site a frame shows the page knows better.
        assert!(all.may_read(false, "https://in.a.test") && !all.may_read(true, "https://in.a.test"));
        let boxed = documents("https://a.test/", &[("content-security-policy", "sandbox allow-scripts")]);
        assert!(boxed.may_read(true, "*") && !boxed.may_read(true, "https://a.test") && !boxed.may_read(true, "null"));
    }

    #[test]
    fn only_what_forms_send_is_sent() {
        for good in ["application/x-www-form-urlencoded", "multipart/form-data; boundary=x", "text/plain"] {
            assert!(form_body(good.into(), Vec::new()).is_some(), "{good}");
        }
        for bad in ["", "application/json", "text/plain\r\nCookie: a", "text/plain, application/json"] {
            assert!(form_body(bad.into(), Vec::new()).is_none(), "{bad:?}");
        }
        let all = documents("https://a.test/", &[]);
        let post = Some(("application/json".to_owned(), Vec::new()));
        assert!(all.navigation(FIRST, "https://b.test/", post, true, false).is_none());
    }

    #[test]
    fn what_a_document_sets_holds_for_that_one() {
        let all = documents("https://a.test/", &[]);
        let headers = [("content-security-policy".to_owned(), "sandbox allow-scripts allow-same-origin".to_owned())];
        let security = PageSecurity::new(&Url::parse("https://a.test/in").unwrap(), &headers, None);
        let framed = all.add(None, Judge { security, client: all.first().client.clone() }).unwrap();
        let socket = |by: &Judge| by.socket("wss://b.test/", Vec::new(), Arc::default(), Arc::new(|| ())).err();
        let before = all.get(framed).unwrap();
        all.restrict(framed, &Meta::Policy("connect-src 'none'; frame-src 'none'".into()));
        // For its sockets and its frames, but not for those of the page around it.
        assert!(socket(&all.get(framed).unwrap()).is_some_and(|why| why.contains("ecurity policy")));
        assert!(all.fetch(Want { document: framed, ..frame("https://a.test/deep") }).is_err_and(|why| why.contains("ecurity policy")));
        assert!(all.first().security.policies().is_empty());
        // What has begun goes on by what it has begun with.
        assert_eq!(before.security.policies().len(), 1);
        // One that nobody has a record of changes nothing.
        all.restrict(framed + 1, &Meta::Policy("connect-src 'none'".into()));
        assert!(all.first().security.policies().is_empty() && all.get(framed + 1).is_none());
        // Dialogs and files go by the sandbox of the document that wants them.
        let framed = all.get(framed).unwrap();
        let top = all.first();
        assert!(!framed.may_ask(&top) && !framed.may_save() && framed.download("https://a.test/x", String::new()).is_none());
        assert!(top.may_ask(&top) && all.first().download("https://a.test/x", String::new()).is_some());
    }

    /// A frame of another origin does not speak for the page around it, whatever its
    /// process says, and whether or not it is of the same site.
    #[test]
    fn only_the_origin_of_the_page_has_dialogs() {
        let boxed = [("content-security-policy", "sandbox allow-scripts allow-modals")];
        let first = |url: &str, headers: &[(&str, &str)]| documents(url, headers).first();
        let top = first("https://a.test/", &[]);
        assert!(top.may_ask(&top) && first("https://a.test/in", &[]).may_ask(&top));
        for other in ["https://b.test/", "https://in.a.test/", "https://a.test:8/", "http://a.test/"] {
            assert!(!first(other, &[]).may_ask(&top), "{other}");
        }
        assert!(!first("https://a.test/", &boxed).may_ask(&top));
        // Origins like no other differ, though script knows both as `null`.
        let top = first("https://a.test/", &boxed);
        assert!(top.may_ask(&top.clone()) && !first("https://a.test/", &boxed).may_ask(&top));
        assert!(!first("https://b.test/", &boxed).may_ask(&top));
    }

    #[test]
    fn the_oldest_documents_go() {
        let all = documents("https://a.test/", &[]);
        let judge = || Judge { security: all.first().security.clone(), client: all.first().client.clone() };
        for _ in 0..KEPT + 2 {
            assert!(all.add(None, judge()).is_some());
        }
        assert!(all.get(FIRST).is_some() && all.get(1).is_none() && all.get(2).is_none() && all.get(3).is_some());
    }
}
