//! Finding text in the page.
//!
//! Matches go across elements as long as these are parts of one line of text.
//! They are looked for anew when the text of the page has changed, but only while
//! the search is open. So long its text is kept, and a thread.
//!
//! The page learns nothing of what is typed: neither events nor scrolling nor
//! any change of the document. As script can measure how long its thread was
//! busy, nothing there may take a time that depends on the word:
//!
//! - The page thread reads the whole text ([`Folded`]) and where each character
//!   around what is in sight is ([`Area`]). Neither knows of the word.
//! - Another thread looks for matches and makes the marks out of these two.
//! - The page thread looks for the answer at times that only the question and the
//!   length of the text decide ([`Coming`]), not when it is ready.
//!
//! What a page can still see with that is that something is searched, and when: a
//! key has the thread look at the page, longest if its text has changed. So it can
//! count the keys and learn their rhythm, but not which they are.
//!
//! Not measured yet, so perhaps it sees more: an answer that is more than a second
//! late is looked for until it is there; a step to the next match that waits for an
//! answer is taken with it; and count and marks are painted once it is taken.
//!
//! Memory, for the largest pages: [`TEXT`] bytes are read, which are up to half as
//! many more in lower case; 12 bytes for each of [`RUNS`] pieces, and 8 for each
//! text node, of which there are not more than pieces; a byte per node of the
//! document; about 1 MB for an area. That is 45 MB and the byte per node, and up to
//! twice that for a moment while it is read. Looking for places in a long node takes
//! layout another 16 bytes for each of up to [`LONG_TEXT`], for as long. The last
//! text may be there until the other thread has looked at [`STEP`] bytes more.
//!
//! Only when the user goes to a match that is not in sight, what it is in is
//! opened, with a `beforematch`, and the page scrolls there, as after a click on a
//! link to that place. The same holds for the passages of `#:~:text=`, which are
//! looked for on the page thread: they are known to who made the link.

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{channel, Receiver, Sender};
use std::sync::{Arc, Mutex, PoisonError};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use lean_dom::{atoms as a, Document, NodeId};
use lean_js::{ScrollAlign, ScrollBehavior};
use lean_layout::{Change, TextPosition};
use lean_paint::{FontContext, Point, Rect};
use lean_style::{ContentVisibility, Damage, Display, StyleMap, Visibility};
use lean_sys::{PageString, PageVec};

use super::view::View;
use super::{is_until_found, PageSession, Update};
use crate::places::{shift, Places, Scrolls};
use crate::shadow::around;

/// More matches are not counted.
const MOST: usize = 10_000;
/// So many are marked.
pub(super) const MARKS: usize = 300;
/// More of a page is not searched: bytes of its text, and pieces of it that are
/// not simply the text of a node.
const TEXT: usize = 16 << 20;
const RUNS: usize = 1_000_000;
/// The answer is taken after this time, and a millisecond more for so many bytes.
const WAIT: Duration = Duration::from_millis(10);
const BYTES_PER_MS: usize = 64 << 10;
/// If it is late, it is taken after two more of these times, then after four more,
/// and so on, but at the latest after this time. The page thread does the same if
/// it is not late, for so long at least, or so many of these times.
const LONGEST_WAIT: Duration = Duration::from_secs(1);
const SURE: (Duration, u32) = (Duration::from_secs(1), 4);
/// The other thread looks after so many bytes whether it is still wanted.
const STEP: usize = 1 << 20;
/// For an [`Area`], so many text nodes are looked at, for so long, and the places
/// of so many bytes of text are kept.
const NODES: usize = 20_000;
const AREA_TIME: Duration = Duration::from_millis(8);
const AREA_TEXT: usize = 40_000;
/// Text nodes longer than this are looked at in such pieces first, and so many
/// bytes of them at most: layout goes through the whole node.
const LONG: usize = 1024;
const LONG_TEXT: usize = 2 << 20;
/// Where things are is looked up again after this time at the earliest, and after
/// so many times what it took. If the page was only scrolled, at once.
const AREA_GAP: Duration = Duration::from_millis(50);
const AREA_REST: u32 = 4;
/// More changes of the page are not looked at one by one.
const CHANGES: usize = 4000;
/// More steps from match to match do not wait for an answer.
const STEPS: usize = 16;
/// A page whose text has changed is searched again when it was quiet for this long, or
/// when it was not for so long.
const QUIET: Duration = Duration::from_millis(400);
const RESTLESS: Duration = Duration::from_secs(20);
/// It may be searched so many times in a row, and one more time after each while.
const SPARE: u32 = 3;
const REFILL: Duration = Duration::from_secs(15);

/// What was found, for [`Update::Found`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Found {
    /// How many.
    pub count: usize,
    /// There are more than that.
    pub more: bool,
    /// Which one the user has gone to last, from 0.
    pub at: Option<usize>,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct Match {
    pub from: TextPosition,
    /// Where the last character begins.
    pub last: TextPosition,
}

/// From where to where a match is in [`Folded::text`].
type Span = (u32, u32);

/// An open search.
pub(super) struct Search {
    what: Arc<str>,
    /// The text that is searched.
    page: Option<Arc<Folded>>,
    /// It may be another one by now.
    stale: bool,
    /// Counts how often it became that.
    texts: u64,
    area: Option<Arc<Area>>,
    /// When the next one may be made, if things have moved.
    area_at: Instant,
    /// The text was given back while nobody saw the page, and is wanted again.
    asleep: bool,
    /// Whether the matches are those of `what` in `page`.
    current: bool,
    all: Arc<Vec<Span>>,
    more: bool,
    at: Option<usize>,
    /// Where that one begins.
    here: Option<TextPosition>,
    coming: Option<Coming>,
    /// There is something else to ask since the last question.
    unasked: bool,
    /// Steps of the user, back or not, that wait for matches.
    steps: Vec<bool>,
    pace: Pace,
    marks: Vec<Rect>,
    /// The mark of the one the user has gone to, and for which places of things.
    now: (Vec<Rect>, u64),
    /// Counts questions.
    asked: u64,
    /// Answers to earlier ones are about other matches, or from before a step.
    first: u64,
    /// The last one that has its answer, or does not need one any more.
    had: u64,
    /// Matches are not taken before.
    ripe: Instant,
    finder: Finder,
}

/// When the page thread looks for an answer. This follows from when it has asked
/// and from the length of the text alone: whatever the other thread has done
/// until then changes nothing.
struct Coming {
    /// The next time.
    due: Instant,
    wait: Duration,
    /// From there to the one after that.
    step: Duration,
    /// It goes on at least until then.
    until: Instant,
}

impl Coming {
    fn new(due: Instant, wait: Duration) -> Coming {
        Coming { due, wait, step: wait * 2, until: due + SURE.0.max(wait * SURE.1) }
    }

    /// `now` is not before `due`.
    fn go_on(&mut self, now: Instant) {
        while self.due <= now {
            self.due += self.step.min(LONGEST_WAIT);
            self.step = (self.step * 2).min(LONGEST_WAIT);
        }
    }
}

/// What the other thread is to do.
struct Job {
    id: u64,
    what: Arc<str>,
    page: Arc<Folded>,
    area: Arc<Area>,
    /// The user is at the match that begins here, or else at this one.
    here: Option<TextPosition>,
    or: Option<usize>,
}

struct Answer {
    id: u64,
    all: Arc<Vec<Span>>,
    more: bool,
    at: Option<usize>,
    marks: Vec<Rect>,
    now: Vec<Rect>,
    /// That of the area.
    geometry: u64,
}

/// The thread that looks for matches. It ends when this is dropped.
struct Finder {
    /// Only the last one counts. `None`: let go of the text. With each comes what
    /// tells that its matches are not wanted any more.
    jobs: Sender<(Option<Job>, Arc<AtomicBool>)>,
    answer: Arc<Mutex<Option<Answer>>>,
    /// That of the matches that are wanted now.
    stop: Arc<AtomicBool>,
    thread: JoinHandle<()>,
}

impl Drop for Finder {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
    }
}

impl Finder {
    /// `None` if the system has no thread to spare.
    fn start() -> Option<Finder> {
        let (jobs, inbox) = channel();
        let answer = Arc::new(Mutex::new(None));
        let theirs = answer.clone();
        let work = lean_sys::same_job(move || answer_all(&inbox, &theirs));
        let thread = std::thread::Builder::new().name("find".into()).spawn(work).ok()?;
        Some(Finder { jobs, answer, stop: Arc::default(), thread })
    }

    /// If the thread is gone, that is noticed when there is no answer.
    fn send(&self, job: Option<Job>) {
        let _ = self.jobs.send((job, self.stop.clone()));
    }

    /// Other matches are wanted from now on.
    fn renew(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        self.stop = Arc::default();
    }
}

fn answer_all(inbox: &Receiver<(Option<Job>, Arc<AtomicBool>)>, slot: &Mutex<Option<Answer>>) {
    // The matches that were found last, and in what.
    let mut known: Option<(Arc<Folded>, Arc<str>, Arc<Vec<Span>>, bool)> = None;
    while let Ok((mut job, mut stop)) = inbox.recv() {
        while let Ok(later) = inbox.try_recv() {
            (job, stop) = later;
        }
        let Some(job) = job else {
            known = None;
            continue;
        };
        let same = known.take().filter(|(page, what, ..)| Arc::ptr_eq(page, &job.page) && *what == job.what);
        let (all, more) = match same {
            Some((_, _, all, more)) => (all, more),
            None => {
                let (all, more, _) = job.page.matches(&job.what, &stop);
                (Arc::new(all), more)
            }
        };
        // These may not be all, and nobody wants them.
        if stop.load(Ordering::Relaxed) {
            continue;
        }
        let answer = job.answer(all.clone(), more);
        *slot.lock().unwrap_or_else(PoisonError::into_inner) = Some(answer);
        known = Some((job.page, job.what, all, more));
    }
}

impl Job {
    fn answer(&self, all: Arc<Vec<Span>>, more: bool) -> Answer {
        let here = self.here.and_then(|h| all.iter().position(|m| self.page.place(m.0 as usize) == Some(h)));
        let at = here.or(self.or.filter(|i| *i < all.len()));
        let now = at.and_then(|i| all.get(i)).map(|m| self.area.rects(*m)).unwrap_or_default();
        Answer { id: self.id, marks: self.area.marks(&all, at), all, more, at, now, geometry: self.area.geometry }
    }
}

/// How long to wait for what is found in so much text. It must not depend on
/// anything else.
fn wait_for(bytes: usize) -> Duration {
    WAIT + Duration::from_millis((bytes / BYTES_PER_MS) as u64)
}

/// Where each character of the text in and around what is in sight is, in page
/// coordinates.
#[derive(Default)]
struct Area {
    /// See [`View::geometry`].
    geometry: u64,
    scroll: (f32, f32),
    height: f32,
    /// By the place in [`Folded::text`]; a character may have none or several.
    /// Only what the boxes around it show of it.
    places: Vec<(u32, Rect)>,
    /// The characters that these boxes hide, or most of them.
    hidden: Vec<u32>,
}

impl Area {
    /// Whether this will do for what is in sight. What comes into sight is there
    /// before.
    fn covers(&self, geometry: u64, scroll: (f32, f32), height: f32) -> bool {
        self.geometry == geometry && self.scroll.0 == scroll.0 && self.height == height && (self.scroll.1 == scroll.1 || (self.scroll.1 - scroll.1).abs() < height / 2.0)
    }

    /// What a match covers, one or more per line, as far as it is in here.
    fn rects(&self, (from, to): Span) -> Vec<Rect> {
        let first = self.places.partition_point(|p| p.0 < from);
        let mut out: Vec<Rect> = Vec::new();
        for (_, r) in self.places.iter().skip(first).take_while(|p| p.0 < to) {
            match out.last_mut().filter(|l| joins(l, r)) {
                Some(l) => {
                    let (x, y) = (l.x.min(r.x), l.y.min(r.y));
                    *l = Rect::new(x, y, l.right().max(r.right()) - x, l.bottom().max(r.bottom()) - y);
                }
                None => out.push(*r),
            }
        }
        out
    }

    /// The marks for all matches but one, from what is in sight downwards, then
    /// upwards.
    fn marks(&self, all: &[Span], but: Option<usize>) -> Vec<Rect> {
        let (Some(first), Some(last)) = (self.places.first(), self.places.last()) else { return Vec::new() };
        let begin = all.partition_point(|m| m.1 <= first.0);
        let near = all.iter().enumerate().skip(begin).take_while(|(_, m)| m.0 <= last.0);
        let rects = near.filter(|(i, _)| Some(*i) != but).map(|(_, m)| self.rects(*m)).filter(|r| !r.is_empty());
        let (mut out, mut above) = (Vec::new(), Vec::new());
        for r in rects {
            if r.iter().all(|r| r.bottom() <= self.scroll.1) {
                above.push(r);
            } else {
                out.push(r);
            }
        }
        out.extend(above.into_iter().rev());
        out.into_iter().flatten().take(MARKS).collect()
    }
}

/// Whether the places of two characters are one next to the other.
fn joins(a: &Rect, b: &Rect) -> bool {
    let along = a.y == b.y && a.height == b.height && b.x <= a.right() + 0.5 && b.right() >= a.x - 0.5;
    // Vertical lines.
    let down = a.x == b.x && a.width == b.width && b.y <= a.bottom() + 0.5 && b.bottom() >= a.y - 0.5;
    along || down
}

/// How often a page whose text changes is searched again. It goes on when the user types
/// something else.
#[derive(Clone, Copy)]
struct Pace {
    /// The last text that was seen, by number, and since when it is there.
    seen: u64,
    since: Instant,
    /// Since when it is another one than what was searched.
    outdated: Option<Instant>,
    spare: u32,
    refilled: Instant,
}

impl Pace {
    fn new(now: Instant) -> Pace {
        Pace { seen: 0, since: now, outdated: None, spare: SPARE, refilled: now }
    }

    fn see(&mut self, text: u64, now: Instant) {
        if self.seen != text {
            (self.seen, self.since) = (text, now);
            self.outdated.get_or_insert(now);
        }
        while self.spare < SPARE && now.saturating_duration_since(self.refilled) >= REFILL {
            self.spare += 1;
            self.refilled += REFILL;
        }
        if self.spare == SPARE {
            self.refilled = now;
        }
    }

    fn due(&self) -> Option<Instant> {
        let at = (self.since + QUIET).min(self.outdated? + RESTLESS);
        Some(if self.spare == 0 { at.max(self.refilled + REFILL) } else { at })
    }
}

/// The text of a document as it is compared: in lower case, with one space for
/// any white space, and a line break where no match goes across.
#[derive(Default)]
pub(super) struct Folded {
    text: PageString,
    runs: PageVec<Run>,
    /// The text nodes, and from where on `text` is theirs.
    nodes: PageVec<(u32, NodeId)>,
    /// Bytes of the document that were read.
    read: usize,
    /// There was more than [`TEXT`] or [`RUNS`].
    cut: bool,
    /// What each element was to the text, see [`role`]. By node; 0 for those
    /// that were not looked at.
    roles: Vec<u8>,
}

/// What has happened to the page since a search has asked: for finding out if
/// that has touched its text. Everything that changes the layout goes through
/// here.
#[derive(Debug, Default)]
pub(super) enum Heard {
    /// Nobody wants to know.
    #[default]
    Off,
    Some(Vec<Change>),
    /// Anything may be different.
    All,
}

impl Heard {
    /// `None` if it is not known what has changed.
    pub fn add(&mut self, new: Option<&[Change]>) {
        if let (Heard::Some(all), Some(new)) = (&mut *self, new) {
            if all.len() + new.len() <= CHANGES {
                return all.extend_from_slice(new);
            }
        }
        if !matches!(self, Heard::Off) {
            *self = Heard::All;
        }
    }

    fn is_empty(&self) -> bool {
        match self {
            Heard::Off => true,
            Heard::Some(all) => all.is_empty(),
            Heard::All => false,
        }
    }

    /// Hands it over, and goes on from here.
    fn take(&mut self) -> Heard {
        match self {
            Heard::Off => Heard::Off,
            _ => std::mem::replace(self, Heard::Some(Vec::new())),
        }
    }
}

/// From where on `text` is that of a node: byte by byte, or all of it for one
/// character.
#[derive(Clone, Copy)]
struct Run {
    at: u32,
    node: NodeId,
    /// In the node. The highest bit: byte by byte.
    offset: u32,
}

const EXACT: u32 = 1 << 31;

impl Folded {
    fn end_line(&mut self) {
        if !self.text.is_empty() && !self.text.ends_with('\n') {
            self.text.push_str("\n");
        }
    }

    fn add(&mut self, node: NodeId, text: &str) {
        let mut most = TEXT.saturating_sub(self.read).min(text.len());
        self.cut |= most < text.len();
        while !text.is_char_boundary(most) {
            most -= 1;
        }
        self.read += most;
        let mut goes_on = false;
        let begin = self.text.len();
        // What is folded depends on what is before it.
        let mut part = String::from(self.end());
        let mut done = begin - part.len();
        for (offset, c) in text[..most].char_indices() {
            let before = part.len();
            fold(&mut part, c);
            let exact = part.len() - before == c.len_utf8();
            if !(goes_on && exact) && part.len() > before {
                if self.runs.len() >= RUNS {
                    part.truncate(before);
                    self.cut = true;
                    break;
                }
                let offset = offset as u32 | if exact { EXACT } else { 0 };
                self.runs.push(Run { at: (done + before) as u32, node, offset });
            }
            goes_on = exact;
            if part.len() > 1 << 16 {
                self.text.push_str(&part[self.text.len() - done..]);
                part.clear();
                part.push_str(self.end());
                done = self.text.len() - part.len();
            }
        }
        self.text.push_str(&part[self.text.len() - done..]);
        if self.text.len() > begin {
            self.nodes.push((begin as u32, node));
        }
    }

    /// Whether a change of the page may have changed its text. Colours do not, nor
    /// do sizes and pictures.
    fn is_touched(&self, doc: &Document, styles: &StyleMap, change: &Change) -> bool {
        let old = |n: NodeId| self.roles.get(n.index()).copied().unwrap_or(0);
        let other = |n: NodeId| {
            let was = old(n);
            if was == 0 {
                return self.is_to_be_read(doc, styles, n);
            }
            was != role(doc, styles, n, was & IN_CLOSED != 0, was & IN_SHOWN != 0)
        };
        // In something that is not read.
        let unread = |n: NodeId| {
            let was = old(n);
            doc.is_element(n) && if was == 0 { !self.is_to_be_read(doc, styles, n) } else { was & (GONE | BREAKS) != 0 }
        };
        let alive = |n: NodeId| doc.is_alive(n);
        match *change {
            Change::Style(_, Damage::Invisible) => false,
            Change::Style(n, _) if alive(n) => other(n),
            Change::Content(n) if alive(n) && doc.is_element(n) => {
                // These show other things in them.
                let whole = matches!(doc.tag(n), Some(a::DETAILS | a::SVG)) && !unread(n);
                whole || other(n)
            }
            Change::Content(n) | Change::Inserted(n) if alive(n) => {
                (doc.is_text(n) || doc.is_element(n)) && !doc.flat_parent_element(n).is_some_and(unread)
            }
            Change::Removed { parent, .. } if alive(parent) => !unread(parent),
            _ => true,
        }
    }

    /// Whether an element without a role would be read now. Nobody hears of those
    /// that come with `display: none`, as menus do, before they are shown.
    fn is_to_be_read(&self, doc: &Document, styles: &StyleMap, node: NodeId) -> bool {
        let (mut way, mut known) = (vec![node], None);
        for n in around(doc, node).filter(|n| doc.is_element(*n)) {
            match self.roles.get(n.index()).copied().unwrap_or(0) {
                0 => way.push(n),
                was => {
                    known = Some(was);
                    break;
                }
            }
        }
        let mut at = match known {
            Some(was) => was,
            None if doc.is_connected(node) => SHOWN,
            None => return false,
        };
        while at & (GONE | BREAKS) == 0 {
            let Some(n) = way.pop() else { return true };
            at = role(doc, styles, n, at & CLOSED != 0, at & SHOWN != 0);
        }
        false
    }

    /// Something that ends as the text does, as far as [`fold`] cares.
    fn end(&self) -> &'static str {
        match self.text.as_bytes().last() {
            None => "",
            Some(b' ') => " ",
            Some(b'\n') => "\n",
            Some(_) => "x",
        }
    }

    /// Where the character at `at` is in the document.
    fn place(&self, at: usize) -> Option<TextPosition> {
        let i = self.runs.partition_point(|r| r.at as usize <= at).checked_sub(1)?;
        let run = self.runs.get(i)?;
        let further = if run.offset & EXACT != 0 { at - run.at as usize } else { 0 };
        Some(TextPosition { node: run.node, offset: (run.offset & !EXACT) as usize + further })
    }

    /// The part of the document that a part of the text stands for.
    pub fn part(&self, from: usize, to: usize) -> Option<Match> {
        let last = self.text.get(from..to)?.char_indices().next_back()?.0;
        Some(Match { from: self.place(from)?, last: self.place(from + last)? })
    }

    /// The matches, whether there are more, and how many bytes were looked at:
    /// always all of them, unless told to stop.
    fn matches(&self, what: &str, stop: &AtomicBool) -> (Vec<Span>, bool, usize) {
        let text: &str = &self.text;
        let (mut all, mut more) = (Vec::new(), self.cut);
        let step = STEP.max(what.len() * 2);
        let mut at = 0;
        while !what.is_empty() && at < text.len() && !stop.load(Ordering::Relaxed) {
            let end = boundary(text, at + step);
            let mut next = at;
            for (i, found) in text[at..end].match_indices(what) {
                next = at + i + found.len();
                if all.len() < MOST {
                    all.push(((at + i) as u32, next as u32));
                } else {
                    more = true;
                }
            }
            if end == text.len() {
                at = end;
                break;
            }
            // One may begin before the end and go on after it.
            at = next.max(boundary(text, end + 1 - what.len()));
        }
        (all, more, at)
    }
}

/// The first place from `at` on where a character begins, or the end.
fn boundary(text: &str, at: usize) -> usize {
    let mut at = at.min(text.len());
    while !text.is_char_boundary(at) {
        at += 1;
    }
    at
}

pub(crate) fn fold(out: &mut String, c: char) {
    match c {
        // Soft hyphens and the like cannot be seen.
        '\u{ad}' | '\u{200b}'..='\u{200d}' | '\u{2060}' | '\u{feff}' => {}
        c if c.is_whitespace() => {
            if !out.is_empty() && !out.ends_with([' ', '\n']) {
                out.push(' ');
            }
        }
        // Quotation marks are typed in one way.
        '\u{2018}' | '\u{2019}' => out.push('\''),
        '\u{201c}' | '\u{201d}' => out.push('"'),
        c => out.extend(c.to_lowercase()),
    }
}

pub(super) fn folded(text: &str) -> String {
    // White space at the start counts too.
    let mut out = String::from("x");
    text.chars().for_each(|c| fold(&mut out, c));
    out.split_off(1)
}

/// A passage that a link leads to: `#:~:text=[prefix-,]start[,end][,-suffix]`.
#[derive(Debug, Default, PartialEq)]
pub(super) struct Passage {
    prefix: String,
    start: String,
    end: String,
    suffix: String,
}

/// More passages in one link are not looked for.
const PASSAGES: usize = 8;

/// Splits a fragment into what script may see, and what is for the browser.
pub(super) fn split_directive(fragment: &str) -> (&str, Option<&str>) {
    fragment.split_once(":~:").map_or((fragment, None), |(f, d)| (f, Some(d)))
}

pub(super) fn passages(directive: &str) -> Vec<Passage> {
    let texts = directive.split('&').filter_map(|d| d.strip_prefix("text="));
    texts.take(PASSAGES).filter_map(Passage::parse).collect()
}

impl Passage {
    fn parse(text: &str) -> Option<Passage> {
        let mut parts: Vec<&str> = text.split(',').collect();
        let read = |t: &str| folded(&super::decode(t, false)).trim().to_owned();
        let mut new = Passage::default();
        if let Some(p) = parts.first().and_then(|p| p.strip_suffix('-')) {
            new.prefix = read(p);
            parts.remove(0);
        }
        if let Some(p) = parts.last().and_then(|p| p.strip_prefix('-')) {
            new.suffix = read(p);
            parts.pop();
        }
        let (start, end) = match parts[..] {
            [start] => (start, ""),
            [start, end] => (start, end),
            _ => return None,
        };
        (new.start, new.end) = (read(start), read(end));
        (!new.start.is_empty()).then_some(new)
    }

    /// Where it is in the text, if whole words match.
    fn find(&self, text: &str) -> Option<(usize, usize)> {
        let whole = |from: usize, to: usize| ends_word(text, from) && ends_word(text, to);
        let all = |what: &str| -> Vec<(usize, usize)> {
            text.match_indices(what).map(|(i, t)| (i, i + t.len())).filter(|m| whole(m.0, m.1)).collect()
        };
        // Both in order, so that a long page with many of them is no trouble.
        let ends = if self.end.is_empty() { Vec::new() } else { all(&self.end) };
        for (from, to) in all(&self.start) {
            let before = text[..from].trim_end();
            if !self.prefix.is_empty() && !(before.ends_with(&self.prefix) && ends_word(text, before.len() - self.prefix.len())) {
                continue;
            }
            let follows = |to: usize| {
                let after = text[to..].trim_start();
                self.suffix.is_empty() || after.starts_with(&self.suffix) && ends_word(after, self.suffix.len())
            };
            if self.end.is_empty() {
                if follows(to) {
                    return Some((from, to));
                }
                continue;
            }
            let next = ends.get(ends.partition_point(|e| e.0 < to))?;
            if follows(next.1) {
                return Some((from, next.1));
            }
        }
        None
    }
}

/// Whether no word goes on at a place. In writing without spaces nobody can tell.
fn ends_word(text: &str, at: usize) -> bool {
    let part = |c: Option<char>| c.is_some_and(|c| c.is_alphanumeric() && c < '\u{2e80}');
    !(part(text[..at].chars().next_back()) && part(text[at..].chars().next()))
}

/// Whether an element without styles is a part of a line.
fn is_inline(doc: &Document, node: NodeId) -> bool {
    const INLINE: &[&str] = &[
        "a", "abbr", "b", "bdi", "bdo", "cite", "code", "data", "del", "dfn", "em", "font", "i", "ins", "kbd", "label", "mark", "q", "s", "samp",
        "small", "span", "strong", "sub", "sup", "time", "tt", "u", "var", "wbr",
    ];
    doc.is_html_element(node) && doc.tag_name(node).is_some_and(|t| INLINE.contains(&t))
}

// What an element is to the text around it, and in it.
const SEEN: u8 = 1;
/// It is in something closed, and in something that can be seen.
const IN_CLOSED: u8 = 2;
const IN_SHOWN: u8 = 4;
/// The same for what is in it.
const CLOSED: u8 = 8;
const SHOWN: u8 = 16;
/// A line goes on through it.
const INLINE: u8 = 32;
/// Nothing in it is read: as if it was not there, or a line ends there.
const GONE: u8 = 64;
const BREAKS: u8 = 128;

/// All that decides what an element is to the text but its place in the document.
/// Something closed has no styles.
fn role(doc: &Document, styles: &StyleMap, node: NodeId, mut closed: bool, mut shown: bool) -> u8 {
    let is = |yes: bool, bit: u8| if yes { bit } else { 0 };
    let base = SEEN | is(closed, IN_CLOSED) | is(shown, IN_SHOWN);
    if matches!(
        doc.tag(node),
        Some(a::SCRIPT | a::STYLE | a::TEMPLATE | a::TITLE | a::NOSCRIPT | a::TEXTAREA | a::SELECT | a::IFRAME | a::VIDEO | a::AUDIO | a::CANVAS)
    ) {
        return base | BREAKS;
    }
    let own = styles.get(node).filter(|_| !closed);
    let mut inline = true;
    let parent = doc.parent(node).filter(|&p| doc.tag(p) == Some(a::DETAILS) && doc.attr_by_name(p, "open").is_none());
    if own.is_none_or(|s| s.layout.display == Display::None) {
        // What is skipped as it is far away has no styles yet.
        let skipped = own.is_none() && doc.flat_parent_element(node).and_then(|p| styles.get(p)).is_some_and(|s| s.rare.content_visibility != ContentVisibility::Visible);
        if !closed && parent.is_none() && !skipped {
            return base | GONE;
        }
        closed = true;
        inline = is_inline(doc, node);
    } else if let Some(s) = own {
        if s.rare.content_visibility == ContentVisibility::Hidden && !is_until_found(doc, node) {
            return base | BREAKS;
        }
        shown = s.text.visibility == Visibility::Visible;
        inline = matches!(s.layout.display, Display::Inline | Display::Contents);
    }
    inline &= !matches!(doc.tag(node), Some(a::BR | a::IMG));
    base | is(closed, CLOSED) | is(shown, SHOWN) | is(inline, INLINE)
}

/// The text that can be seen, or could be after a match has opened what it is
/// in: closed `<details>` and `hidden=until-found`.
pub(super) fn fold_document(doc: &Document, styles: &StyleMap) -> Folded {
    enum Next {
        /// A node, and whether it is in something closed, which has no styles.
        Node(NodeId, bool, bool),
        EndLine,
    }
    let flat = doc.has_shadow_roots();
    let mut out = Folded::default();
    let mut open = vec![Next::Node(doc.root(), false, true)];
    while let Some(next) = open.pop().filter(|_| !out.cut) {
        let (node, closed, shown) = match next {
            Next::Node(n, closed, shown) => (n, closed, shown),
            Next::EndLine => {
                out.end_line();
                continue;
            }
        };
        if let Some(text) = doc.text(node).filter(|_| doc.is_text(node)) {
            if shown {
                out.add(node, text);
            }
            continue;
        }
        let (mut closed, mut shown, mut inline) = (closed, shown, true);
        if doc.is_element(node) {
            let role = role(doc, styles, node, closed, shown);
            if out.roles.len() <= node.index() {
                out.roles.resize(node.index() + 1, 0);
            }
            out.roles[node.index()] = role;
            if role & BREAKS != 0 {
                out.end_line();
            }
            if role & (BREAKS | GONE) != 0 {
                continue;
            }
            (closed, shown, inline) = (role & CLOSED != 0, role & SHOWN != 0, role & INLINE != 0);
        }
        if !inline {
            out.end_line();
            open.push(Next::EndLine);
        }
        let first = open.len();
        let next = |n| Next::Node(n, closed, shown);
        if flat {
            open.extend(doc.flat_children(node).into_iter().map(next));
        } else {
            open.extend(doc.children(node).map(next));
        }
        open[first..].reverse();
    }
    // It may be kept for long.
    out.text.shrink_to_fit();
    out.runs.shrink_to_fit();
    out.nodes.shrink_to_fit();
    out.roles.shrink_to_fit();
    out
}

impl PageSession<'_> {
    /// The user has typed something to look for; nothing ends the search.
    /// [`Update::Found`] says later what there is.
    pub(super) fn find(&mut self, what: &str) {
        let what = folded(what);
        if self.find_on_paper(&what) {
            return;
        }
        if what.is_empty() {
            if let Some(s) = &self.search {
                self.last_match = s.at.map(|at| (s.what.clone(), at));
            }
            self.end_search();
            self.updates.push(Update::Found(Found::default()));
            return;
        }
        if self.search.is_none() {
            self.search = Finder::start().map(|f| Search::new(f, Instant::now()));
            self.view.borrow_mut().heard = if self.search.is_some() { Heard::Some(Vec::new()) } else { Heard::Off };
        }
        if let Some(s) = &mut self.search {
            // Typing on stays at a match that still is one.
            (s.what, s.at) = (what.into(), None);
            s.renew();
            s.steps.clear();
        }
        if !self.read_page() {
            self.updates.push(Update::Found(Found::default()));
        }
        self.ask();
    }

    fn end_search(&mut self) {
        self.search = None;
        self.view.borrow_mut().heard = Heard::Off;
    }

    /// Sees to it that the search has the text of the document as it is, and the
    /// area in sight. Returns whether there is something to search.
    fn read_page(&mut self) -> bool {
        let Some(s) = &mut self.search else { return false };
        s.asleep = false;
        self.thaw();
        self.refresh_now();
        self.hear(Instant::now());
        if let Some(s) = self.search.as_mut().filter(|s| s.stale || s.page.is_none()) {
            // The old text goes before there is a new one.
            s.forget();
            let page = {
                let v = self.view.borrow();
                let Some(styles) = &v.styles else {
                    // Until something else happens to the page.
                    s.pace.outdated = None;
                    return false;
                };
                self.engine.doc(|doc| fold_document(doc, styles))
            };
            (s.page, s.stale, s.pace.outdated) = (Some(Arc::new(page)), false, None);
        }
        self.look_around();
        true
    }

    /// Finds out whether what has happened to the page may have changed its text.
    fn hear(&mut self, now: Instant) {
        let Some(s) = &mut self.search else { return };
        let heard = self.view.borrow_mut().heard.take();
        let touched = match (&heard, &s.page) {
            (Heard::Off, _) => false,
            (Heard::Some(all), _) if all.is_empty() => false,
            (Heard::Some(all), Some(page)) => {
                let v = self.view.borrow();
                v.styles.as_ref().is_none_or(|styles| self.engine.doc(|doc| all.iter().any(|c| page.is_touched(doc, styles, c))))
            }
            _ => true,
        };
        if touched {
            s.stale = true;
            s.texts += 1;
        }
        s.pace.see(s.texts, now);
    }

    /// Whether it is known where the text in sight is.
    fn is_mapped(&self) -> bool {
        let area = self.search.as_ref().and_then(|s| s.area.as_ref());
        area.is_some_and(|a| a.covers(self.place().0, self.scroll(), self.height()))
    }

    /// Looks where the text in sight is, unless that is known.
    fn look_around(&mut self) {
        if self.is_mapped() {
            return;
        }
        let Some(page) = self.search.as_ref().and_then(|s| s.page.clone()) else { return };
        let start = Instant::now();
        let area = Arc::new(self.map_area(&page));
        if let Some(s) = &mut self.search {
            (s.area, s.unasked) = (Some(area), true);
            s.area_at = Instant::now() + (start.elapsed() * AREA_REST).max(AREA_GAP);
        }
    }

    /// When that is to be done next.
    fn look_at(&self, now: Instant) -> Option<Instant> {
        let s = self.search.as_ref().filter(|s| s.page.is_some())?;
        if self.is_mapped() || self.is_outdated() {
            return None;
        }
        // A page that keeps moving things is looked at once in a while. Where the
        // user has scrolled to is looked at at once.
        let waits = s.area.as_ref().is_some_and(|a| a.geometry != self.place().0 && a.covers(a.geometry, self.scroll(), self.height()));
        Some(if waits { s.area_at.max(now) } else { now })
    }

    /// Asks the other thread for matches, if there are to be others, and marks.
    fn ask(&mut self) {
        let Some(s) = self.search.as_mut().filter(|s| s.unasked) else { return };
        let (Some(page), Some(area)) = (&s.page, &s.area) else { return };
        s.asked += 1;
        s.unasked = false;
        // `at` is where the user is if his match is gone.
        let job = Job { id: s.asked, what: s.what.clone(), page: page.clone(), area: area.clone(), here: s.here, or: s.at };
        s.finder.send(Some(job));
        // This must not depend on whether earlier answers are there: only the first
        // question about a word or a text waits for matches.
        let news = s.asked == s.first && !s.current;
        let (now, wait) = (Instant::now(), wait_for(if news { page.text.len() } else { 0 }));
        if news {
            s.ripe = now + wait;
        }
        // Not sooner for marks if there are no matches yet.
        s.coming = Some(Coming::new(s.ripe.max(now + WAIT), wait));
    }

    fn tell_found(&mut self) {
        let Some(s) = &self.search else { return };
        let found = Found { count: s.all.len(), more: s.more, at: s.at };
        self.updates.push(Update::Found(found));
    }

    /// When an answer is to be taken, or the page is to be looked at again.
    pub(super) fn search_at(&self, now: Instant) -> Option<Instant> {
        let s = self.search.as_ref()?;
        if s.asleep || s.current && !s.steps.is_empty() || !self.view.borrow().heard.is_empty() {
            return Some(now);
        }
        [s.coming.as_ref().map(|c| c.due), s.pace.due(), self.look_at(now)].into_iter().flatten().min()
    }

    /// The page has changed or was scrolled meanwhile, or an answer is due. If its
    /// text is another one, that is searched after a while; if things have moved,
    /// only the marks are made anew. If it just looks different, nothing happens.
    /// None of that waits for an answer, or comes sooner with one.
    pub(super) fn follow_search(&mut self, now: Instant) {
        if !self.visible {
            return;
        }
        self.hear(now);
        self.take_answer(now);
        let Some(s) = &mut self.search else { return };
        if s.asleep || s.pace.due().is_some_and(|at| at <= now) {
            if !s.asleep {
                s.pace.spare = s.pace.spare.saturating_sub(1);
            }
            self.read_page();
        } else if self.look_at(now).is_some_and(|at| at <= now) {
            self.look_around();
        }
        self.ask();
    }

    /// Takes an answer if it is time for that and there is one.
    fn take_answer(&mut self, now: Instant) {
        let Some(s) = &mut self.search else { return };
        let Some(c) = s.coming.as_mut().filter(|c| c.due <= now) else { return };
        c.go_on(now);
        let over = c.due > c.until;
        let answer = s.finder.answer.lock().unwrap_or_else(PoisonError::into_inner).take();
        let mut news = false;
        if let Some(answer) = answer.filter(|a| a.id >= s.first) {
            news = !s.current;
            s.take(answer);
        }
        if over && !s.is_owed() {
            s.coming = None;
        }
        if s.is_owed() && s.finder.thread.is_finished() {
            // There will be no answer. The next key tries another thread.
            self.end_search();
            return self.updates.push(Update::Found(Found::default()));
        }
        // Else that is told after the steps.
        if news && s.steps.is_empty() {
            self.tell_found();
        }
    }

    /// The user goes to the next match, or the one before. The first time it is
    /// the first one in sight or below.
    pub(super) fn find_next(&mut self, back: bool) {
        if self.step_on_paper(back) {
            return;
        }
        let Some(s) = &mut self.search else { return };
        if s.steps.len() < STEPS {
            s.steps.push(back);
        }
        // Also if there are no matches yet: that is nobody's business.
        if !self.read_page() {
            if let Some(s) = &mut self.search {
                s.steps.clear();
            }
            return self.tell_found();
        }
        if self.search.as_ref().is_some_and(|s| s.current) {
            self.take_steps();
        } else {
            self.ask();
        }
    }

    /// Goes where the user wanted to, once there are matches. The page may hear
    /// of it, so not while it is painted.
    pub(super) fn take_steps(&mut self) {
        let Some(s) = &mut self.search else { return };
        if s.steps.is_empty() || !s.current {
            return;
        }
        let steps = std::mem::take(&mut s.steps);
        self.refresh_now();
        self.look_around();
        let Some(s) = &self.search else { return };
        let (count, mut at) = (s.all.len(), s.at);
        if count == 0 {
            return self.tell_found();
        }
        // Escape discarded the marks and the index. Resume only on this
        // document and for the same query, once fresh matches are known.
        if let Some((_, old)) = self
            .last_match
            .take()
            .filter(|(what, i)| at.is_none() && *what == s.what && *i < count)
        {
            at = Some(old);
        }
        for back in steps {
            let i = at.unwrap_or_else(|| {
                let first = self.first_ahead();
                if back { first } else { first + count - 1 }
            });
            let to = if back { i + count - 1 } else { i + 1 };
            at = Some(to % count);
        }
        let Some(s) = &mut self.search else { return };
        let Some((to, span)) = at.and_then(|i| Some((i, *s.all.get(i)?))) else { return };
        let Some(goal) = s.page.as_ref().and_then(|p| p.part(span.0 as usize, span.1 as usize)) else { return self.tell_found() };
        (s.at, s.here) = (Some(to), Some(goal.from));
        // The page has nothing to do with one in sight, and nothing is measured
        // for it that could tell where it is.
        let now = self.in_sight(span).unwrap_or_else(|| {
            self.show_match(goal);
            self.marks_of(&goal)
        });
        let geometry = self.place().0;
        self.hear(Instant::now());
        let Some(s) = &mut self.search else { return };
        // Answers that are on their way do not know of the step.
        (s.now, s.unasked, s.first) = ((now, geometry), true, s.asked + 1);
        // The page may have changed everything when it heard of that.
        if s.stale && self.read_page() {
            return self.ask();
        }
        self.ask();
        self.tell_found();
    }

    /// The first match in sight or below, or else the first.
    fn first_ahead(&self) -> usize {
        let (top, height) = (self.scroll().1, self.height());
        let Some(s) = &self.search else { return 0 };
        let Some(page) = s.page.as_ref().filter(|_| top > 0.0) else { return 0 };
        let seen = |p: &&(u32, Rect)| p.1.bottom() > top && p.1.y < top + height;
        let area = s.area.as_ref().filter(|a| a.geometry == self.place().0);
        let from = area.and_then(|a| Some(a.places.iter().find(seen)?.0)).or_else(|| {
            let i = page.nodes.partition_point(|n| self.text_rect(n.1).is_some_and(|(_, r)| r.bottom() <= top));
            Some(page.nodes.get(i)?.0)
        });
        let first = from.map_or(0, |from| s.all.partition_point(|m| m.0 < from));
        if first < s.all.len() { first } else { 0 }
    }

    /// Where a match is if all of it is in sight already.
    fn in_sight(&self, span: Span) -> Option<Vec<Rect>> {
        let area = self.search.as_ref()?.area.as_ref()?;
        if !self.is_mapped() || self.is_outdated() {
            return None;
        }
        let (at, size) = (self.scroll(), (self.view.borrow().viewport().width, self.height()));
        let within = |r: &Rect| r.x >= at.0 && r.right() <= at.0 + size.0 && r.y >= at.1 && r.bottom() <= at.1 + size.1;
        let has = |at: usize| area.places.binary_search_by_key(&(at as u32), |p| p.0).is_ok();
        let page = self.search.as_ref()?.page.as_ref()?;
        // White space at the end of a line has no place.
        let mut seen = page.text.get(span.0 as usize..span.1 as usize)?.char_indices().filter(|c| c.1 != ' ').map(|c| span.0 as usize + c.0);
        let first = seen.next()?;
        let last = seen.next_back().unwrap_or(first);
        let hidden = area.hidden.partition_point(|h| *h < span.0);
        if area.hidden.get(hidden).is_some_and(|h| *h < span.1) {
            return None;
        }
        let rects = area.rects(span);
        (has(first) && has(last) && rects.iter().all(within)).then_some(rects)
    }

    /// Looks where the text in and around what is in sight is. What it costs
    /// depends on the page and on where that is scrolled only.
    fn map_area(&self, page: &Folded) -> Area {
        let (scroll, height) = (self.scroll(), self.height());
        let (top, bottom) = (scroll.1 - height, scroll.1 + 2.0 * height);
        let away = |r: &Rect| r.bottom() <= scroll.1 || r.y >= scroll.1 + height;
        let start = Instant::now();
        self.view.borrow_mut().fonts.get_or_insert_with(FontContext::new);
        // Most pages go from top to bottom.
        let begin = page.nodes.partition_point(|n| self.text_rect(n.1).is_some_and(|(_, r)| r.bottom() <= top));
        let count = page.nodes.len();
        // Pieces of the text, and whether they are out of sight.
        let mut near: Vec<(bool, Span)> = Vec::new();
        let mut long: Vec<Span> = Vec::new();
        // What the boxes around each text show, from where on it is that.
        let mut clips: Vec<(u32, Rect)> = Vec::new();
        let mut known = HashMap::new();
        let mut most = LONG_TEXT;
        for k in 0..count.min(NODES) {
            if k % 64 == 63 && start.elapsed() > AREA_TIME {
                break;
            }
            let i = (begin + k) % count;
            let (from, node) = page.nodes[i];
            let Some((parent, r)) = self.text_rect(node) else { continue };
            if r.bottom() <= top || r.y >= bottom {
                continue;
            }
            let clip = self.clip_of(parent, &mut known);
            // Text may be larger than the box of its element.
            if clip.width <= 0.0 || clip.height <= 0.0 || r.bottom() + height <= clip.y || r.y - height >= clip.bottom() {
                continue;
            }
            clips.push((from, clip));
            let from = from as usize;
            let end = page.nodes.get(i + 1).map_or(page.text.len(), |n| n.0 as usize);
            let Some(text) = page.text.get(from..end) else { continue };
            // The line may end with it.
            let end = from + text.trim_end_matches('\n').len();
            if end - from <= LONG {
                near.push((away(&r), (from as u32, end as u32)));
            } else if end - from <= most {
                most -= end - from;
                let mut at = from;
                while at < end {
                    let next = boundary(&page.text, at + LONG).min(end);
                    long.push((at as u32, next as u32));
                    at = next;
                }
            }
        }
        let within = Rect::new(-1e7, top, 2e7, bottom - top);
        let seen = self.places_of(page, &long, within).into_iter().filter(|(_, r)| !r.is_empty());
        near.extend(seen.map(|(span, r)| (r.iter().all(away), span)));
        // What is in sight goes first.
        near.sort_by_key(|n| n.0);
        let mut each: Vec<Span> = Vec::new();
        let mut left = AREA_TEXT;
        for (_, (from, to)) in near {
            let Some(text) = page.text.get(from as usize..to as usize) else { continue };
            let chars = text.char_indices().take_while(|(i, _)| *i < left);
            each.extend(chars.map(|(i, c)| (from + i as u32, from + (i + c.len_utf8()) as u32)));
            left = left.saturating_sub(text.len());
            if left == 0 {
                break;
            }
        }
        let all = self.places_of(page, &each, within);
        clips.sort_by_key(|c| c.0);
        let (mut places, mut hidden) = (Vec::new(), Vec::new());
        for ((at, _), rects) in all {
            // The part of the text that it belongs to begins before it.
            let clip = clips.partition_point(|c| c.0 <= at).checked_sub(1).map_or(EVERYTHING, |i| clips[i].1);
            for r in rects {
                if !shows(&clip, &r) {
                    hidden.push(at);
                }
                places.extend(cut(&clip, &r).map(|r| (at, r)));
            }
        }
        places.sort_by_key(|p| p.0);
        hidden.sort_unstable();
        Area { geometry: self.place().0, scroll, height, places, hidden }
    }

    /// Where pieces of the text are, as far as they are within an area.
    fn places_of(&self, page: &Folded, spans: &[Span], within: Rect) -> Vec<(Span, Vec<Rect>)> {
        if spans.is_empty() {
            return Vec::new();
        }
        let v = &mut *self.view.borrow_mut();
        let fonts = v.fonts.get_or_insert_with(FontContext::new);
        let Some(layout) = &v.layout else { return Vec::new() };
        self.engine.doc(|doc| {
            let piece = |span: &Span| {
                let m = page.part(span.0 as usize, span.1 as usize)?;
                // The page may have changed since its text was read.
                if !doc.is_alive(m.from.node) || !doc.is_alive(m.last.node) {
                    return None;
                }
                let last = doc.text(m.last.node)?.get(m.last.offset..)?.chars().next()?;
                Some((*span, (m.from, TextPosition { offset: m.last.offset + last.len_utf8(), ..m.last })))
            };
            let (spans, pieces): (Vec<Span>, Vec<_>) = spans.iter().filter_map(piece).unzip();
            spans.into_iter().zip(layout.text_rects(doc, fonts, &pieces, Some(within))).collect()
        })
    }

    /// Whether it is time for [`Self::meet_passage`].
    pub(super) fn seeks_passage(&self) -> bool {
        !self.passages.is_empty() && self.is_loaded() && !self.frozen && !self.frost.bare && self.frost.packed.is_none()
    }

    /// Goes to the first passage that the link to this page is about, once the
    /// page is there. The page hears of nothing but of that. If the user has
    /// scrolled meanwhile, he stays there.
    pub(super) fn meet_passage(&mut self) {
        if !self.seeks_passage() {
            return;
        }
        let wanted = std::mem::take(&mut self.passages);
        if self.scroll().1 > 0.0 && self.url.fragment().is_none_or(str::is_empty) {
            return;
        }
        self.go_to_passage(&wanted);
    }

    pub(super) fn go_to_passage(&mut self, wanted: &[Passage]) {
        self.refresh_now();
        let found = {
            let v = self.view.borrow();
            let Some(styles) = &v.styles else { return };
            self.engine.doc(|doc| {
                let page = fold_document(doc, styles);
                let (from, to) = wanted.iter().find_map(|p| p.find(&page.text))?;
                page.part(from, to)
            })
        };
        self.passage = found;
        if let Some(found) = found {
            self.show_match(found);
        }
    }

    /// Opens what a match is in, and scrolls there.
    pub(super) fn show_match(&mut self, goal: Match) {
        for node in [goal.from.node, goal.last.node] {
            if self.engine.doc(|d| d.is_alive(node) && d.is_connected(node)) {
                self.uncover(node);
            }
        }
        self.refresh_now();
        let parent = self.engine.doc(|d| Some(goal.from.node).filter(|n| d.is_alive(*n) && d.is_connected(*n)).and_then(|n| d.flat_parent_element(n)));
        let Some(parent) = parent else { return };
        self.reveal(parent);
        let seen = |s: &mut Self| {
            let r = s.rects_of(&goal).first().copied()?;
            let (at, size) = (s.scroll(), (s.view.borrow().viewport().width, s.height()));
            let within = r.x >= at.0 && r.right() <= at.0 + size.0 && r.y >= at.1 && r.bottom() <= at.1 + size.1;
            Some((r, within, at, size))
        };
        let hidden = |s: &mut Self| {
            let first = s.rects_of(&goal).first().copied();
            first.is_some_and(|r| !shows(&s.clip_of(parent, &mut HashMap::new()), &r))
        };
        // First the boxes around it, which the page knows by element.
        if !seen(self).is_some_and(|s| s.1) || hidden(self) {
            self.scroll_into_view(parent, ScrollAlign::Center);
        }
        // The middle of a long paragraph may be all that they show.
        if hidden(self) {
            self.engine.doc(|doc| {
                let v = &mut *self.view.borrow_mut();
                v.scroll_how(doc, ScrollBehavior::Auto, |v| show_in_boxes(v, doc, parent, &goal));
            });
            self.page_moved();
        }
        // A long paragraph has its middle elsewhere.
        if let Some((r, false, at, size)) = seen(self) {
            let most = self.limits();
            let x = if r.x < at.0 || r.right() > at.0 + size.0 { (r.x - size.0 / 2.0).clamp(0.0, most.0) } else { at.0 };
            let y = (r.y + r.height / 2.0 - size.1 / 2.0).clamp(0.0, most.1);
            self.updates.push(Update::ScrollTo(x, y));
        }
    }

    fn rects_of(&self, m: &Match) -> Vec<Rect> {
        let v = &mut *self.view.borrow_mut();
        let fonts = v.fonts.get_or_insert_with(FontContext::new);
        let Some(layout) = &v.layout else { return Vec::new() };
        self.engine.doc(|doc| end_of(doc, m).map(|to| layout.selection_rects(doc, fonts, m.from, to)).unwrap_or_default())
    }

    /// The same, as far as the boxes around it show it.
    fn marks_of(&self, m: &Match) -> Vec<Rect> {
        let rects = self.rects_of(m);
        let parent = self.engine.doc(|d| d.is_alive(m.from.node).then(|| d.flat_parent_element(m.from.node)).flatten());
        let Some(parent) = parent.filter(|_| !rects.is_empty()) else { return rects };
        let clip = self.clip_of(parent, &mut HashMap::new());
        rects.iter().filter_map(|r| cut(&clip, r)).collect()
    }

    /// What an element and the boxes around it let see of the text in it. `known`
    /// has the answers so far.
    fn clip_of(&self, node: NodeId, known: &mut HashMap<NodeId, Rect>) -> Rect {
        let v = self.view.borrow();
        self.engine.doc(|doc| v.look(doc, |p| clip_of(p, node, known))).unwrap_or(EVERYTHING)
    }

    /// The box that a text node is in, as everything around it is scrolled, with
    /// the element it is of.
    fn text_rect(&self, node: NodeId) -> Option<(NodeId, Rect)> {
        let v = self.view.borrow();
        let layout = v.layout.as_ref()?;
        let index = &mut v.index.borrow_mut();
        self.engine.doc(|doc| {
            let mut at = Some(node).filter(|n| doc.is_alive(*n));
            while let Some(n) = at {
                at = doc.flat_parent_element(n);
                let Some((p, r)) = at.and_then(|p| Some((p, layout.node_rect_with(p, index)?))) else { continue };
                let by = match &v.styles {
                    Some(styles) if !v.scrolls.is_empty() => shift(doc, styles, &v.scrolls, p).0,
                    _ => (0.0, 0.0),
                };
                return Some((p, Rect::new(r.x - by.0, r.y - by.1, r.width, r.height)));
            }
            None
        })
    }

    /// The marks for the matches around what is in sight, and for the one the
    /// user has gone to, in page coordinates.
    pub(super) fn found_marks(&mut self) -> (Vec<Rect>, Vec<Rect>) {
        if let Some(marks) = self.found_on_paper() {
            return marks;
        }
        match &self.search {
            Some(s) => (s.marks.clone(), s.now.0.clone()),
            None => (Vec::new(), self.passage.map(|m| self.marks_of(&m)).unwrap_or_default()),
        }
    }
}

impl Search {
    fn new(finder: Finder, now: Instant) -> Search {
        Search {
            what: "".into(),
            page: None,
            stale: false,
            texts: 0,
            area: None,
            area_at: now,
            asleep: false,
            current: false,
            all: Arc::default(),
            more: false,
            at: None,
            here: None,
            coming: None,
            unasked: false,
            steps: Vec::new(),
            pace: Pace::new(now),
            marks: Vec::new(),
            now: (Vec::new(), 0),
            asked: 0,
            first: 1,
            had: 0,
            ripe: now,
            finder,
        }
    }

    /// There are to be other matches.
    fn renew(&mut self) {
        (self.current, self.unasked, self.first, self.had) = (false, true, self.asked + 1, self.asked);
        self.finder.renew();
    }

    fn is_owed(&self) -> bool {
        self.had < self.asked
    }

    /// Lets go of the text until the page is seen again.
    pub(super) fn rest(&mut self) {
        self.forget();
        self.asleep = true;
    }

    fn forget(&mut self) {
        (self.page, self.area, self.coming) = (None, None, None);
        self.renew();
        self.finder.send(None);
    }

    /// These are the matches and marks now.
    fn take(&mut self, answer: Answer) {
        self.had = answer.id;
        (self.all, self.more, self.at, self.marks) = (answer.all, answer.more, answer.at, answer.marks);
        let begin = self.at.and_then(|i| self.all.get(i)).map(|m| m.0 as usize);
        let here = begin.zip(self.page.as_ref()).and_then(|(at, p)| p.place(at));
        // The one the user has gone to may be far from what was looked at.
        // The places may be from before the last step.
        let newer = answer.geometry >= self.now.1;
        if here != self.here || newer && (!answer.now.is_empty() || self.now.1 != answer.geometry) {
            self.now = (answer.now, answer.geometry);
        }
        (self.here, self.current) = (here, true);
    }
}

/// What a text can be seen in without boxes that cut something off.
const EVERYTHING: Rect = Rect { x: -1e9, y: -1e9, width: 2e9, height: 2e9 };

/// What both have in common, if anything.
fn cut(a: &Rect, b: &Rect) -> Option<Rect> {
    let (x, y) = (a.x.max(b.x), a.y.max(b.y));
    let (right, bottom) = (a.right().min(b.right()), a.bottom().min(b.bottom()));
    // Something without a size stays as it is.
    let there = (right > x || b.width <= 0.0 && right >= x) && (bottom > y || b.height <= 0.0 && bottom >= y);
    there.then(|| if (x, y, right, bottom) == (b.x, b.y, b.right(), b.bottom()) { *b } else { Rect::new(x, y, right - x, bottom - y) })
}

/// Whether most of `r` can be seen. Lines are often a bit higher than the box
/// that is made for them.
fn shows(clip: &Rect, r: &Rect) -> bool {
    cut(clip, r).is_some_and(|c| c.width * c.height >= 0.75 * r.width * r.height)
}

/// What an element cuts off is outside of this: in page coordinates, as
/// everything around it is scrolled, but without transforms, as those of text.
fn own_clip(p: &Places, node: NodeId) -> Option<Rect> {
    p.styles.get(node).filter(|s| p.clips(node, s))?;
    let index = &mut *p.index.borrow_mut();
    let r = p.layout.node_rect_with(node, index)?;
    let border = p.layout.element_box(p.fonts, node, index)?.border;
    let ((x, y), _) = shift(p.doc, p.styles, p.scrolls, node);
    let (width, height) = (r.width - border[1] - border[3], r.height - border[0] - border[2]);
    Some(Rect::new(r.x + border[3] - x, r.y + border[0] - y, width.max(0.0), height.max(0.0)))
}

fn clip_of(p: &Places, node: NodeId, known: &mut HashMap<NodeId, Rect>) -> Rect {
    let (mut way, mut next, mut out) = (Vec::new(), Some(node), EVERYTHING);
    while let Some(n) = next {
        if let Some(r) = known.get(&n) {
            out = *r;
            break;
        }
        way.push(n);
        next = p.clipping_ancestor(n);
    }
    for n in way.into_iter().rev() {
        if let Some(own) = own_clip(p, n) {
            out = cut(&own, &out).unwrap_or(Rect::new(own.x, own.y, 0.0, 0.0));
        }
        known.insert(n, out);
    }
    out
}

/// Scrolls the boxes around a match, from the innermost on, so that each shows
/// where it begins.
fn show_in_boxes(v: &mut View, doc: &Document, inner: NodeId, goal: &Match) {
    let mut next = Some(inner);
    while let Some(n) = next {
        let found = v.look(doc, |p| {
            let clip = own_clip(p, n);
            let rect = || Some(p.layout.selection_rects(doc, p.fonts, goal.from, end_of(doc, goal)?).first().copied()?);
            (p.clipping_ancestor(n), clip.zip(clip.and_then(|_| rect())))
        });
        let Some((outer, both)) = found else { return };
        next = outer;
        let Some((clip, r)) = both.filter(|(clip, r)| !shows(clip, r)) else { continue };
        let by = |from: f32, to: f32, a: f32, b: f32| if from >= a && to <= b { 0.0 } else { (from + to - a - b) / 2.0 };
        let at = v.scrolls.get(&n).copied().unwrap_or_default();
        let to = Point::new(at.x + by(r.x, r.right(), clip.x, clip.right()), at.y + by(r.y, r.bottom(), clip.y, clip.bottom()));
        v.scroll_element(n, to);
    }
}

/// Where a match ends, if it is still where it was.
fn end_of(doc: &Document, m: &Match) -> Option<TextPosition> {
    let rest = |p: TextPosition| if doc.is_alive(p.node) && doc.is_connected(p.node) { doc.text(p.node)?.get(p.offset..) } else { None };
    rest(m.from)?;
    let last = rest(m.last)?.chars().next()?;
    Some(TextPosition { offset: m.last.offset + last.len_utf8(), ..m.last })
}

#[cfg(test)]
mod tests {
    use lean_net::Client;

    use super::*;
    use crate::session::{Arrived, Cancel, Command, Navigation, SessionOptions};

    fn with(html: &str, f: impl FnOnce(&mut PageSession)) {
        let client = Arc::new(Client::new(Default::default()));
        let coded: String = html.bytes().map(|b| format!("%{b:02x}")).collect();
        let to = Navigation::to(format!("data:text/html;charset=utf-8,<!doctype html><style>*{{margin:0;font:16px/20px monospace}}</style>{coded}"));
        let mut arrived = Arrived::fetch(&client, &to, SessionOptions::default()).unwrap();
        let mut s = PageSession::open(&mut arrived, None, None, true, &Cancel::default()).unwrap();
        let start = Instant::now();
        while (s.is_fetching() || s.is_dirty()) && start.elapsed() < Duration::from_secs(5) {
            s.run(Instant::now());
            s.refresh();
        }
        f(&mut s);
    }

    /// Waits for what the other thread has found.
    fn answer(s: &mut PageSession) -> Found {
        let start = Instant::now();
        while s.search.as_ref().is_some_and(|s| s.is_owed() || !s.steps.is_empty()) {
            assert!(start.elapsed() < Duration::from_secs(20), "no answer");
            std::thread::sleep(Duration::from_millis(1));
            s.run(Instant::now());
        }
        let last = s.take_updates().into_iter().rev().find_map(|u| if let Update::Found(f) = u { Some(f) } else { None });
        last.expect("told")
    }

    fn find(s: &mut PageSession, what: &str) -> Found {
        s.command(Command::Find(what.into()), Instant::now());
        answer(s)
    }

    #[test]
    fn stepping_after_escape_resumes_the_same_search() {
        with("<p>one one one</p>", |s| {
            find(s, "one");
            s.command(Command::FindNext { back: false }, Instant::now());
            assert_eq!(answer(s).at, Some(0));
            find(s, "");
            find(s, "one");
            s.command(Command::FindNext { back: true }, Instant::now());
            assert_eq!(answer(s).at, Some(2));
        });
    }

    fn page_of(nodes: &[(usize, &str)]) -> Folded {
        let mut page = Folded::default();
        for (i, text) in nodes {
            page.add(NodeId::from_index(*i).unwrap(), text);
            page.end_line();
        }
        page
    }

    static GO: AtomicBool = AtomicBool::new(false);

    /// Wherever a word is and however often, all of the text is looked at.
    #[test]
    fn looking_goes_through_all_of_the_text() {
        let gap = "1".repeat(STEP / 2 + 7);
        let text: String = ["apple", "bread", "cloud"].iter().map(|w| format!("{gap}{}", format!(" {w}").repeat(MOST + 1))).collect();
        let page = page_of(&[(1, &text)]);
        for what in ["apple", "bread", "cloud"] {
            let (all, more, looked) = page.matches(what, &GO);
            assert_eq!((all.len(), more, looked), (MOST, true, page.text.len()), "{what}");
        }
        for what in ["zzz", "1", "e b", "11111111111111"] {
            assert_eq!(page.matches(what, &GO).2, page.text.len(), "{what}");
        }
        assert_eq!(page.matches("apple", &AtomicBool::new(true)).2, 0);
    }

    /// The same as in one go, also where one step ends and the next begins.
    #[test]
    fn steps_miss_nothing() {
        for shift in 0..9 {
            let text = format!("{}{}", "\u{e9}".repeat(shift), "ab\u{e9}ab ".repeat(STEP / 4));
            let page = page_of(&[(1, &text)]);
            for what in ["ab\u{e9}ab ab\u{e9}ab", "\u{e9}a", "b a"] {
                let (all, more, _) = page.matches(what, &GO);
                let want = page.text.match_indices(what);
                assert!(all.iter().map(|m| m.0 as usize).eq(want.take(MOST).map(|m| m.0)), "{shift} {what}");
                assert_eq!(more, page.text.match_indices(what).count() > MOST);
            }
        }
        // Few, right across the end of a step.
        for back in 0..8 {
            let page = page_of(&[(1, &format!("{}needle{}", "1".repeat(STEP - back), "1".repeat(STEP)))]);
            assert_eq!(page.matches("needle", &GO).0, [((STEP - back) as u32, (STEP - back + 6) as u32)]);
        }
    }

    #[test]
    fn places_in_the_document() {
        let long = "ab ".repeat(40_000);
        let page = page_of(&[(1, "  One\u{ad}  \u{201c}\u{130}x\u{201d}"), (2, "\n\n"), (3, &long)]);
        assert!(page.text.starts_with("one \"i\u{307}x\"\nab ab "), "{:?}", page.text.get(..20));
        let node = |i| NodeId::from_index(i).unwrap();
        let at = |i, offset| Some(TextPosition { node: node(i), offset });
        let quote = page.text.find('"').unwrap();
        assert_eq!((page.place(0), page.place(quote)), (at(1, 2), at(1, 9)));
        assert_eq!(page.place(page.text.find('x').unwrap()), at(1, 14));
        // Behind where the parts were put together.
        let begin = page.text.find("ab").unwrap();
        assert_eq!(page.place(begin + 90_000), at(3, 90_000));
        assert_eq!(page.nodes.iter().map(|n| n.1).collect::<Vec<_>>(), [node(1), node(3)]);
        assert!(!page.cut);
    }

    /// What is kept of a page has a limit, and it is said that there is more.
    #[test]
    fn huge_pages_are_cut() {
        let page = page_of(&[(1, &"\u{e9}".repeat(TEXT)), (2, "no")]);
        assert!(page.cut && page.text.len() <= TEXT + 2);
        assert!(page.matches("zzz", &GO).1);
        let page = page_of(&[(1, &"\u{2019}".repeat(RUNS + 10))]);
        assert!(page.cut && page.runs.len() == RUNS);
        assert_eq!(std::mem::size_of::<Run>(), 12);
    }

    /// All that the page can measure is the same for any word: how much of it is
    /// looked at on its thread, and when the answer is taken.
    #[test]
    fn the_page_waits_equally_long_for_any_word() {
        let html = format!("<p id=a>needle beetle</p><p>{}</p><p>{}</p>", "needle ".repeat(MOST + 1), "1".repeat(300_000));
        with(&html, |s| {
            let mut all = Vec::new();
            for what in ["n", "needle", "beetle", "1", "zzz"] {
                s.command(Command::Find(what.into()), Instant::now());
                let search = s.search.as_ref().unwrap();
                let c = search.coming.as_ref().expect("nothing is found on the thread of the page");
                assert!(!search.current && search.is_owed());
                all.push((c.wait, search.area.as_ref().unwrap().places.len()));
                assert_eq!(c.wait, wait_for(search.page.as_ref().unwrap().text.len()));
                // The answer may be there, but nobody looks.
                let early = c.due - Duration::from_millis(1);
                s.follow_search(early);
                assert!(s.search.as_ref().unwrap().is_owed());
                answer(s);
            }
            assert!(all[0].1 > 0 && all.iter().all(|a| *a == all[0]), "{all:?}");
        });
    }

    /// What the page thread does next does not tell whether the answer was there in
    /// time, nor does it wait for it.
    #[test]
    fn a_late_answer_changes_no_plan() {
        let run = |late: bool| {
            let mut plan = Vec::new();
            with("<p id=a>needle</p><script>1</script>", |s| {
                s.command(Command::Find("needle".into()), Instant::now());
                let slot = s.search.as_ref().unwrap().finder.answer.clone();
                let start = Instant::now();
                while slot.lock().unwrap().is_none() {
                    assert!(start.elapsed() < Duration::from_secs(20), "no answer");
                    std::thread::sleep(Duration::from_millis(1));
                }
                let taken = if late { slot.lock().unwrap().take() } else { None };
                let first = s.search.as_ref().unwrap().coming.as_ref().unwrap().due;
                while let Some(c) = &s.search.as_ref().unwrap().coming {
                    let due = c.due;
                    if due > first + Duration::from_millis(500) {
                        break;
                    }
                    plan.push((due - first, c.wait));
                    s.follow_search(due);
                    assert_eq!(s.search.as_ref().unwrap().is_owed(), late);
                }
                if !late {
                    return;
                }
                // It is read again when that is planned, and other places have other marks.
                let page = s.search.as_ref().unwrap().page.clone().unwrap();
                s.command(Command::Eval("a.textContent = 'a needle'; 1".into()), Instant::now());
                s.refresh();
                let now = Instant::now();
                s.follow_search(now);
                s.follow_search(now + QUIET);
                assert!(!Arc::ptr_eq(s.search.as_ref().unwrap().page.as_ref().unwrap(), &page));
                // The old one comes after all: nobody wants it any more.
                let (asked, id) = (s.search.as_ref().unwrap().first, taken.as_ref().unwrap().id);
                assert!(id < asked);
                assert_eq!(answer(s).count, 1);
            });
            plan
        };
        let plan = run(false);
        assert!(plan.len() > 3);
        assert_eq!(plan, run(true));
    }

    #[test]
    fn answers_are_looked_for_less_and_less_often() {
        let start = Instant::now();
        let ms = Duration::from_millis;
        let mut c = Coming::new(start + ms(10), ms(10));
        let mut all = Vec::new();
        for _ in 0..9 {
            all.push((c.due - start).as_millis());
            c.go_on(c.due);
        }
        assert_eq!(all, [10, 30, 70, 150, 310, 630, 1270, 2270, 3270]);
        // Nobody was there for a while.
        c.go_on(start + ms(9_000));
        assert_eq!(c.due - start, ms(9_270));
        assert_eq!(c.until - start, ms(1_010));
    }

    /// Another word ends what is looked for so far, and that has no answer.
    #[test]
    fn a_new_word_ends_the_search_for_the_last() {
        let mut finder = Finder::start().unwrap();
        let page = Arc::new(page_of(&[(1, "one two")]));
        let job = |id, what: &str| Some(Job { id, what: what.into(), page: page.clone(), area: Arc::default(), here: None, or: None });
        let old = finder.stop.clone();
        finder.renew();
        assert!(old.load(Ordering::Relaxed) && !finder.stop.load(Ordering::Relaxed));
        let wait = |finder: &Finder| {
            let start = Instant::now();
            loop {
                if let Some(answer) = finder.answer.lock().unwrap().take() {
                    return answer;
                }
                assert!(start.elapsed() < Duration::from_secs(20), "no answer");
                std::thread::sleep(Duration::from_millis(1));
            }
        };
        finder.jobs.send((job(1, "one"), old)).unwrap();
        finder.send(job(2, "two"));
        let answer = wait(&finder);
        assert_eq!((answer.id, &answer.all[..]), (2, &[(4, 7)][..]));
        // The next word is not taken for one that was given up.
        finder.renew();
        finder.send(job(3, "o"));
        assert_eq!(wait(&finder).all.len(), 2);
    }

    /// If the other thread is gone, that is said once, and nobody waits for it.
    #[test]
    fn a_thread_that_is_gone_is_not_asked_again() {
        with("<p>needle</p>", |s| {
            assert_eq!(find(s, "n").count, 1);
            let finder = &mut s.search.as_mut().unwrap().finder;
            // Without the other end of this it ends.
            finder.jobs = channel().0;
            let start = Instant::now();
            while !finder.thread.is_finished() {
                assert!(start.elapsed() < Duration::from_secs(20), "it does not end");
                std::thread::sleep(Duration::from_millis(1));
            }
            s.command(Command::Find("ne".into()), Instant::now());
            assert_eq!(answer(s), Found::default());
            assert!(s.search.is_none() && s.search_at(Instant::now()).is_none() && s.view.borrow().heard.is_empty());
            for _ in 0..5 {
                s.run(Instant::now());
                s.overlay();
            }
            assert!(!s.take_updates().iter().any(|u| matches!(u, Update::Found(_))));
            // Another key, another thread.
            assert_eq!(find(s, "nee").count, 1);
        });
    }

    /// The text is read once for all keys, and given back.
    #[test]
    fn the_text_is_kept_as_long_as_the_search() {
        with("<p>needle</p><script>1</script>", |s| {
            assert!(s.search.is_none());
            assert_eq!(find(s, "n").count, 1);
            let kept = Arc::downgrade(s.search.as_ref().unwrap().page.as_ref().unwrap());
            assert_eq!(find(s, "ne").count, 1);
            let page = s.search.as_ref().unwrap().page.as_ref().unwrap();
            assert!(kept.upgrade().is_some_and(|k| Arc::ptr_eq(&k, page)));
            // The page has changed: there is no waiting for a pause when a key is typed.
            s.command(Command::Eval("document.body.append(' needle'); 1".into()), Instant::now());
            assert_eq!(find(s, "nee").count, 2);
            let gone = |w: &std::sync::Weak<Folded>| {
                let start = Instant::now();
                while w.strong_count() > 0 {
                    assert!(start.elapsed() < Duration::from_secs(20), "it is still there");
                    std::thread::sleep(Duration::from_millis(1));
                }
            };
            gone(&kept);
            let kept = Arc::downgrade(s.search.as_ref().unwrap().page.as_ref().unwrap());
            // Not while nobody sees it either, and it comes back.
            s.command(Command::Visible(false), Instant::now());
            gone(&kept);
            s.command(Command::Visible(true), Instant::now());
            let start = Instant::now();
            while s.search.as_ref().unwrap().coming.is_none() {
                assert!(start.elapsed() < Duration::from_secs(20), "it is not read again");
                s.run(Instant::now());
            }
            assert_eq!(answer(s).count, 2);
            let kept = Arc::downgrade(s.search.as_ref().unwrap().page.as_ref().unwrap());
            s.command(Command::Find(String::new()), Instant::now());
            gone(&kept);
        });
    }

    /// The page is hidden while a step waits for the answer: it goes on later, and
    /// nothing turns in circles meanwhile.
    #[test]
    fn steps_survive_a_hidden_page() {
        with("<p>needle</p>", |s| {
            s.command(Command::Find("needle".into()), Instant::now());
            s.command(Command::FindNext { back: false }, Instant::now());
            s.command(Command::Visible(false), Instant::now());
            assert!(s.search.as_ref().unwrap().coming.is_none());
            s.command(Command::Visible(true), Instant::now());
            s.run(Instant::now());
            assert!(s.search.as_ref().unwrap().coming.is_some());
            assert_eq!(answer(s).at, Some(0));
        });
    }

    /// One very long text: it is marked where the user is.
    #[test]
    fn marks_in_a_very_long_text() {
        with(&format!("<div style='width:400px;word-break:break-all'>{}</div>", "needle ".repeat(30_000)), |s| {
            s.command(Command::Scroll(0.0, 50_000.0), Instant::now());
            s.refresh();
            let found = find(s, "needle");
            assert_eq!((found.count, found.more), (MOST, true));
            find(s, "zzz");
            assert!(s.overlay().found.is_empty());
            find(s, "e n");
            s.command(Command::Scroll(0.0, 5_000.0), Instant::now());
            s.overlay();
            assert!(s.search.as_ref().unwrap().current && s.search.as_ref().unwrap().is_owed());
            let start = Instant::now();
            while s.search.as_ref().unwrap().is_owed() {
                assert!(start.elapsed() < Duration::from_secs(20), "no answer");
                std::thread::sleep(Duration::from_millis(1));
                s.run(Instant::now());
            }
            let marks = s.overlay().found;
            assert!(marks.len() <= MARKS && marks.first().is_some_and(|r| r.bottom() >= 5_000.0 && r.y < 5_100.0), "{:?}", marks.first());
        });
    }

    /// Going to a match in sight does nothing to the page. Steps that come before
    /// the answer wait for it.
    #[test]
    fn steps_wait_and_those_in_sight_do_nothing() {
        with("<p>needle one</p><p>needle two</p><p style='margin-top:9000px'>needle three</p>", |s| {
            s.command(Command::Find("needle".into()), Instant::now());
            s.command(Command::FindNext { back: false }, Instant::now());
            s.command(Command::FindNext { back: false }, Instant::now());
            let start = Instant::now();
            while s.search.as_ref().unwrap().at != Some(1) {
                assert!(start.elapsed() < Duration::from_secs(20));
                std::thread::sleep(Duration::from_millis(1));
                s.run(Instant::now());
            }
            let scrolls = |s: &mut PageSession| s.take_updates().iter().any(|u| matches!(u, Update::ScrollTo(..)));
            assert!(!scrolls(s));
            let now = s.overlay().found_now;
            assert!(now.len() == 1 && now[0].y == 20.0 && now[0].width > 40.0, "{now:?}");
            s.command(Command::FindNext { back: false }, Instant::now());
            assert!(scrolls(s));
        });
    }

    /// Lets frames pass until `done`.
    fn until(s: &mut PageSession, what: &str, done: impl Fn(&mut PageSession) -> bool) {
        let start = Instant::now();
        while !done(s) {
            assert!(start.elapsed() < Duration::from_secs(20), "{what}");
            std::thread::sleep(Duration::from_millis(1));
            s.run(Instant::now());
            s.refresh();
            s.overlay();
        }
    }

    fn js(s: &mut PageSession, code: &str) {
        s.command(Command::Eval(format!("{code}; 1")), Instant::now());
        s.refresh();
        s.overlay();
    }

    /// Another colour is nothing to a search; things that move have other marks;
    /// only another text is read again.
    #[test]
    fn only_what_has_changed_is_looked_at_again() {
        let html = "<div id=a>gap</div><p id=b>needle</p><p id=c style='visibility:hidden'>needle</p><script>1</script>";
        with(html, |s| {
            assert_eq!(find(s, "needle").count, 1);
            let state = |s: &PageSession| {
                let s = s.search.as_ref().unwrap();
                (s.texts, s.asked, Arc::as_ptr(s.page.as_ref().unwrap()), Arc::as_ptr(s.area.as_ref().unwrap()))
            };
            let before = state(s);
            for i in 0..10 {
                js(s, &format!("a.style.color = b.style.background = 'rgb({i}, 0, 0)'; a.className = a.title = 'x{i}'"));
            }
            assert_eq!(state(s), before, "it only looks different");
            // More often than a text would be searched in a row.
            for i in 1..=6 {
                js(s, &format!("a.style.height = '{}px'", 100 * i));
                until(s, "the marks do not follow", |s| s.overlay().found.iter().any(|r| r.y == 100.0 * i as f32));
            }
            let now = state(s);
            assert!((now.0, now.2) == (before.0, before.2) && now.1 > before.1, "the text was read again");
            // This is painted only, but it can be found now.
            for (i, code) in ["c.style.visibility = 'visible'", "b.append(' needle')", "a.textContent = 'needle'"].into_iter().enumerate() {
                let texts = state(s).0;
                js(s, code);
                assert_eq!(state(s).0, texts + 1, "{code}");
                assert_eq!(find(s, "needle").count, i + 2, "{code}");
            }
            // Nobody can see it.
            js(s, "c.style.display = 'none'");
            assert_eq!(find(s, "needle").count, 3);
            let texts = state(s).0;
            js(s, "c.textContent = 'needle needle'");
            assert_eq!(state(s).0, texts);
        });
    }

    /// Menus and dialogs often come hidden and are shown later.
    #[test]
    fn what_came_hidden_is_found_when_it_is_shown() {
        with("<div id=a>gap</div><script>1</script>", |s| {
            assert_eq!(find(s, "needle").count, 0);
            let texts = |s: &PageSession| s.search.as_ref().unwrap().texts;
            js(s, "a.insertAdjacentHTML('afterend', '<div id=m style=\"display:none\"><p id=i>needle</p><p id=h style=\"display:none\">needle</p></div>')");
            // Not while something around it is hidden.
            let before = texts(s);
            js(s, "i.style.color = 'red'; i.append(' needle'); h.style.display = 'block'; h.style.display = 'none'");
            assert_eq!(texts(s), before);
            js(s, "m.style.display = 'block'");
            assert_eq!(texts(s), before + 1);
            assert_eq!(find(s, "needle").count, 2);
            js(s, "h.style.display = 'block'");
            assert_eq!(find(s, "needle").count, 3);
        });
        // By a class, and without a key: it is searched again by itself.
        with("<style>.m { display: none } .m.on { display: block }</style><p>gap</p><script>1</script>", |s| {
            find(s, "needle");
            js(s, "document.body.insertAdjacentHTML('beforeend', '<div id=m class=m><b>nee</b>dle</div>')");
            js(s, "m.className = 'm on'");
            until(s, "it is not found", |s| s.search.as_ref().unwrap().all.len() == 1);
        });
    }

    /// The user scrolls after a few changes of the page.
    #[test]
    fn marks_are_there_as_soon_as_the_page_is_scrolled() {
        with(&format!("<p id=a>x</p>{}<script>1</script>", "<p>needle</p>".repeat(2000)), |s| {
            find(s, "needle");
            for i in 0..5 {
                js(s, &format!("a.textContent = {i}"));
            }
            s.command(Command::Scroll(0.0, 10_000.0), Instant::now());
            s.refresh();
            s.overlay();
            let search = s.search.as_ref().unwrap();
            assert_eq!(search.area.as_ref().unwrap().scroll.1, 10_000.0);
            until(s, "no marks", |s| s.overlay().found.iter().any(|r| (10_000.0..10_100.0).contains(&r.y)));
        });
    }

    /// A window without a height, as while it is made, is looked at once.
    #[test]
    fn nothing_turns_in_circles_without_a_height() {
        let area = Area { scroll: (0.0, 10.0), ..Area::default() };
        assert!(area.covers(0, (0.0, 10.0), 0.0) && !area.covers(0, (0.0, 11.0), 0.0) && !area.covers(1, (0.0, 10.0), 0.0));
        with("<p>needle</p>", |s| {
            find(s, "needle");
            s.view.borrow_mut().styles = None;
            s.search.as_mut().unwrap().forget();
            assert!(!s.read_page());
            assert!(s.search_at(Instant::now()).is_none());
        });
    }

    #[test]
    fn what_is_heard_has_a_limit() {
        let one = [Change::Content(NodeId::from_index(1).unwrap())];
        let mut heard = Heard::Off;
        heard.add(Some(&one));
        heard.add(None);
        assert!(matches!(heard, Heard::Off));
        heard = Heard::Some(Vec::new());
        assert!(heard.is_empty());
        for _ in 0..CHANGES {
            heard.add(Some(&one));
        }
        assert!(matches!(&heard, Heard::Some(all) if all.len() == CHANGES));
        heard.add(Some(&one));
        assert!(matches!(heard, Heard::All) && matches!(heard.take(), Heard::All) && heard.is_empty());
    }

    /// What a box that scrolls does not show is not in sight and has no mark, and
    /// going there scrolls the box.
    #[test]
    fn boxes_cut_off_what_they_do_not_show() {
        let gap = "<div style='height:300px'></div>";
        let long = "x<br>".repeat(100);
        for html in [
            format!("<div id=b style='height:100px;overflow:auto'>{gap}<p>needle</p>{gap}</div>"),
            // The middle of the paragraph is elsewhere.
            format!("<div id=b style='height:100px;overflow:hidden;border:5px solid'><p>{long}needle<br>{long}{long}{long}</p></div>"),
            format!("<div style='height:200px;overflow:auto'><div id=b style='height:100px;overflow:auto'>{gap}<p>needle</p>{gap}</div>{gap}</div>"),
        ] {
            with(&format!("{html}<script>1</script>"), |s| {
                assert_eq!(find(s, "needle").count, 1);
                let o = s.overlay();
                assert!(o.found.is_empty(), "{html}: {:?}", o.found);
                let span = s.search.as_ref().unwrap().all[0];
                assert!(s.in_sight(span).is_none());
                s.command(Command::FindNext { back: false }, Instant::now());
                s.refresh();
                assert!(!s.view.borrow().scrolls.is_empty(), "{html}");
                let now = s.overlay().found_now;
                assert!(now.len() == 1 && now[0].y >= 0.0 && now[0].bottom() <= 105.0, "{html}: {now:?}");
            });
        }
        // A line that is a bit higher than its box is seen, and half a word is not.
        with("<div style='height:18px;overflow:hidden'>needle</div><div style='width:20px;overflow:hidden'>beetle</div>", |s| {
            for (what, seen) in [("needle", true), ("beetle", false)] {
                find(s, what);
                let span = s.search.as_ref().unwrap().all[0];
                assert_eq!(s.in_sight(span).is_some(), seen, "{what}");
                let marks = s.overlay().found;
                assert!(marks.len() == 1 && marks[0].right() <= if seen { 100.0 } else { 20.0 }, "{what} {marks:?}");
            }
        });
    }

    #[test]
    fn places_are_cut_to_what_can_be_seen() {
        let clip = Rect::new(0.0, 0.0, 100.0, 18.0);
        let r = Rect::new(10.0, 0.0, 10.0, 20.0);
        assert!(shows(&EVERYTHING, &r) && shows(&clip, &r));
        assert_eq!(cut(&EVERYTHING, &r), Some(r));
        assert_eq!(cut(&clip, &r), Some(Rect::new(10.0, 0.0, 10.0, 18.0)));
        assert_eq!(cut(&clip, &Rect::new(10.0, 18.0, 10.0, 20.0)), None);
        assert!(!shows(&clip, &Rect::new(95.0, 0.0, 10.0, 18.0)));
    }

    /// How often a page is searched that changes every `step` for `time`.
    fn searches(step: Duration, time: Duration) -> Vec<Duration> {
        let start = Instant::now();
        let mut pace = Pace::new(start);
        let mut all = Vec::new();
        let tick = Duration::from_millis(50);
        for i in 0..time.as_millis() / tick.as_millis() {
            let at = tick * i as u32;
            pace.see((at.as_millis() / step.as_millis()) as u64 + 1, start + at);
            if pace.due().is_some_and(|d| d <= start + at) {
                pace.spare = pace.spare.checked_sub(1).unwrap();
                pace.outdated = None;
                all.push(at);
            }
        }
        all
    }

    #[test]
    fn pages_that_change_are_searched_a_few_times_a_minute() {
        let minutes = Duration::from_secs(600);
        // Once.
        let once = searches(minutes * 2, minutes);
        assert!(once.len() == 1 && (QUIET..QUIET * 2).contains(&once[0]), "{once:?}");
        // With pauses that are long enough, and with none.
        assert!((30..=44).contains(&searches(Duration::from_secs(1), minutes).len()));
        let never = searches(Duration::from_millis(100), minutes);
        assert!((25..=31).contains(&never.len()) && never[0] >= RESTLESS, "{never:?}");
    }

    #[test]
    fn passages_of_links() {
        let page = format!("{}\n{}", folded("The quick brown fox. A quick red fox jumps"), folded("over the lazy dog, the end. \u{6771}\u{4eac}\u{90fd}"));
        for (link, want) in [
            ("text=quick", Some("quick")),
            ("text=QUICK%20brown", Some("quick brown")),
            // Whole words only.
            ("text=quic", None),
            ("text=uick", None),
            ("text=A-,quick", Some("quick")),
            ("text=a-,quick,-red", Some("quick")),
            ("text=quick,-red", Some("quick")),
            ("text=quick,-blue", None),
            ("text=red-,quick", None),
            ("text=red,dog", Some("red fox jumps\nover the lazy dog")),
            ("text=quick,fox,-jumps", Some("quick red fox")),
            ("text=jumps,-over", Some("jumps")),
            ("text=\u{4eac}", Some("\u{4eac}")),
            ("text=no&text=lazy", Some("lazy")),
            ("x=1&text=lazy", Some("lazy")),
            ("text=", None),
            ("text=a-,-b", None),
            ("text=a,b,c", None),
            ("text=%2C", Some(",")),
            ("quick", None),
        ] {
            let found = passages(link).iter().find_map(|p| p.find(&page));
            assert_eq!(found.map(|(from, to)| &page[from..to]), want, "{link}");
        }
        assert_eq!(passages("text=a-,quick")[0].find(&page).unwrap().0, page.find("quick red").unwrap());
        assert_eq!(split_directive("top:~:text=x"), ("top", Some("text=x")));
        assert_eq!(split_directive("top"), ("top", None));
    }

    /// A link cannot keep the browser busy.
    #[test]
    fn many_beginnings_and_no_end() {
        let page = "a b ".repeat(100_000);
        let start = std::time::Instant::now();
        for link in ["text=a,b,-c", "text=a,zzz", "text=c-,a,b", "text=a,-c"] {
            assert_eq!(passages(link)[0].find(&page), None);
        }
        assert!(start.elapsed().as_secs() < 5, "{:?}", start.elapsed());
    }
}
