//! The text of a PDF file in a tab: what the user has selected and what is searched, and
//! the links. The tab shows pictures of the pages; which characters are where on them is
//! asked of the process that has the file ([`Paper::words`]), and only for a page that
//! the pointer is on, that is searched, or on which something is marked.
//!
//! That may take a while, so a thread asks ([`run`]), which is there as long as there is
//! something to do. It rings the bell of the page when it has something, and the page
//! takes that ([`Texts::take`]).
//!
//! Memory: up to [`KEPT`] pages, 8 bytes and the text for each character. While something
//! is searched the text of all pages, up to [`TEXT`] bytes, and 12 bytes for each match.
//!
//! What comes from there is bounded and has been looked at by `lean_ipc`; a link gets here
//! only with `http`, `https` or a scheme of other programs, or as the number of a page and a place on it, and
//! is looked at once more.

use std::collections::VecDeque;
use std::ops::{Range, RangeInclusive};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use lean_decode::papers::Paper;
use lean_dom::NodeId;
use lean_ipc::media::{Area, To, Words};
use lean_style::Url;

use crate::script_host::Bell;
use crate::session::fold;

/// Pages whose words are kept. More than are looked at for one frame, or they would be
/// asked for again and again.
const KEPT: usize = 32;
/// Most pages on which something is marked at once.
pub(crate) const SIGHT: usize = 24;
/// Most bytes of text that are kept for the next word that is searched. Other pages are
/// read again for that.
const TEXT: usize = 16 << 20;
/// More matches are not counted.
const MOST: usize = 10_000;
/// More text is not copied.
const COPY: usize = 16 << 20;
/// How often the count is told while pages are searched.
const TELL: Duration = Duration::from_millis(150);
/// More steps from match to match do not wait for one.
const STEPS: usize = 16;
/// So many characters more than a word has are looked at on both sides of the end of a page.
const AROUND: usize = 64;
/// So much more it counts to be above or below a line than beside it.
const STEEP: f32 = 3.0;

/// A place on a page, from 0 to 1 each way.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct Spot {
    pub page: u32,
    pub at: (f32, f32),
}

/// What a selection is made of.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Unit {
    Letter,
    Word,
    Line,
    /// All pages from the first to the last, whatever the places on them.
    All,
}

/// What the user has selected. Which characters these are is known when the words of
/// the pages are there.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct Chosen {
    /// Where the pointer went down.
    pub from: Spot,
    /// Where it is now.
    pub to: Spot,
    pub unit: Unit,
}

impl Chosen {
    pub fn pages(&self) -> RangeInclusive<u32> {
        self.from.page.min(self.to.page)..=self.from.page.max(self.to.page)
    }

    /// Whether there can be nothing in it.
    pub fn is_empty(&self) -> bool {
        self.unit == Unit::Letter && self.from == self.to
    }

    /// The characters of one of its pages, by number. `size`: that of the page.
    fn part(&self, page: u32, words: &Words, size: (f32, f32)) -> Range<usize> {
        let (a, b) = if self.from.page <= self.to.page { (self.from, self.to) } else { (self.to, self.from) };
        let all = words.boxes.len();
        if self.unit == Unit::All {
            return 0..all;
        }
        let start = if page == a.page { caret(words, a.at, size) } else { 0 };
        let end = if page == b.page { caret(words, b.at, size) } else { all };
        let (mut start, mut end) = (start.min(end), start.max(end));
        if self.unit != Unit::Letter {
            let chars: Vec<char> = words.text.chars().collect();
            let goes_on = |c: Option<&char>| match self.unit {
                Unit::Word => c.is_some_and(|c| c.is_alphanumeric() || *c == '_'),
                _ => c.is_some_and(|c| *c != '\n'),
            };
            while start > 0 && goes_on(chars.get(start - 1)) {
                start -= 1;
            }
            while goes_on(chars.get(end)) {
                end += 1;
            }
        }
        start..end
    }
}

fn unit_of(area: &Area) -> [f32; 4] {
    area.map(|v| f32::from(v) / f32::from(u16::MAX))
}

/// The number of the character before which a caret is that is put there: at the
/// closest one, before or behind it.
fn caret(words: &Words, at: (f32, f32), size: (f32, f32)) -> usize {
    let mut best = (f32::MAX, 0);
    for (i, area) in words.boxes.iter().enumerate() {
        let [left, top, right, bottom] = unit_of(area);
        let away = |v: f32, from: f32, to: f32| (from - v).max(v - to).max(0.0);
        let far = away(at.0, left, right) * size.0 + STEEP * away(at.1, top, bottom) * size.1;
        if far < best.0 {
            best = (far, if at.0 > (left + right) / 2.0 { i + 1 } else { i });
        }
        if far == 0.0 {
            break;
        }
    }
    best.1
}

/// What these characters cover, one or more per line.
fn places(words: &Words, part: Range<usize>) -> Vec<[f32; 4]> {
    let mut out: Vec<Area> = Vec::new();
    for area in words.boxes.get(part).unwrap_or_default().iter().filter(|a| a[0] < a[2] && a[1] < a[3]) {
        // A bit of room between two characters belongs to them.
        let room = (area[3] - area[1]) / 2;
        let next = |last: &Area| last[1] == area[1] && last[3] == area[3] && area[0] >= last[0] && area[0] <= last[2].saturating_add(room);
        match out.last_mut().filter(|last| next(last)) {
            Some(last) => last[2] = last[2].max(area[2]),
            None => out.push(*area),
        }
    }
    out.iter().map(unit_of).collect()
}

/// These characters of a text.
fn slice(text: &str, part: Range<usize>) -> &str {
    let mut ends = text.char_indices().map(|c| c.0).chain([text.len()]);
    let Some(from) = ends.nth(part.start) else { return "" };
    let to = match part.end.checked_sub(part.start + 1) {
        Some(more) => ends.nth(more).unwrap_or(text.len()),
        None => from,
    };
    text.get(from..to).unwrap_or("")
}

/// The matches of a folded word in the text of a page, by the numbers of characters. A line
/// can end in one: a space stands for that, or nothing where a word is divided.
fn matches(text: &str, what: &str) -> Vec<(u32, u32)> {
    let mut all = matches_with(text, what, None);
    if ['-', '\u{ad}', '\u{2010}'].iter().any(|h| text.contains(&[*h, '\n'][..].iter().collect::<String>())) {
        // The hyphen may be one of the word, or only there for the end of the line.
        for keep in [true, false] {
            all.extend(matches_with(text, what, Some(keep)));
        }
        all.sort_unstable();
        let mut end = 0;
        all.retain(|m| {
            let free = m.0 >= end;
            end = if free { m.1 } else { end };
            free
        });
    }
    all
}

/// With `keep`, the parts of a divided word are put together, with the hyphen or without.
fn matches_with(text: &str, what: &str, keep: Option<bool>) -> Vec<(u32, u32)> {
    let (mut folded, mut from) = (String::with_capacity(text.len()), Vec::with_capacity(text.len()));
    let mut chars = text.chars().enumerate().peekable();
    let mut last = ' ';
    while let Some((i, c)) = chars.next() {
        let divides = matches!(c, '-' | '\u{ad}' | '\u{2010}') && last.is_alphabetic();
        last = c;
        match keep.filter(|_| divides && chars.peek().is_some_and(|n| n.1 == '\n')) {
            Some(keep) => {
                chars.next();
                if keep {
                    folded.push('-');
                }
            }
            None => fold(&mut folded, c),
        }
        from.resize(folded.len(), i as u32);
    }
    let found = folded.match_indices(what).filter(|m| !m.1.is_empty());
    found.filter_map(|(at, m)| Some((*from.get(at)?, *from.get(at + m.len() - 1)? + 1))).collect()
}

/// The first match that begins on one page, behind its first `start` characters, and ends on
/// the next one: where it begins, how many characters that page has, and how many of the
/// next one belong to it.
fn across(before: &str, start: u32, text: &str, what: &str) -> Option<(u32, u32, u32)> {
    let most = 2 * what.chars().count() + AROUND;
    let count = before.chars().count();
    let skipped = count.saturating_sub(most).max(start as usize);
    let mut both: String = before.chars().skip(skipped).collect();
    let end = count.checked_sub(skipped).filter(|n| *n > 0)? as u32;
    let mut next = end;
    if !both.ends_with('\n') {
        both.push('\n');
        next += 1;
    }
    both.extend(text.chars().take(most));
    let (from, to) = matches(&both, what).into_iter().find(|m| m.0 < end && m.1 > next)?;
    Some((skipped as u32 + from, count as u32, to - next))
}

/// A match: characters of a page.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Hit {
    pub page: u32,
    from: u32,
    to: u32,
    /// So many at the start of the next page belong to it.
    over: u32,
}

/// Something that is searched on all pages, one after the other.
struct Search {
    id: u64,
    what: Arc<str>,
    /// The next page.
    next: u32,
    hits: Vec<Hit>,
    more: bool,
    /// The text of the page in front of the next one.
    before: Option<Arc<str>>,
    /// By page.
    texts: Vec<Option<Arc<str>>>,
    kept: usize,
    told: Option<Instant>,
}

struct Copy {
    what: Chosen,
    next: u32,
    out: String,
}

/// What the thread has to do and what it has done.
#[derive(Default)]
struct Work {
    wanted: VecDeque<u32>,
    got: Vec<(u32, Option<Arc<Words>>)>,
    copy: Option<Copy>,
    copied: Option<String>,
    search: Option<Search>,
    /// There is something for the page.
    news: bool,
    running: bool,
    over: bool,
}

enum Step {
    Words(u32),
    Copy(Chosen, u32),
    Find(Find),
}

/// A page to be searched.
struct Find {
    id: u64,
    page: u32,
    what: Arc<str>,
    text: Option<Arc<str>>,
    /// The page in front of it, and up to where matches are known there.
    before: Option<(Arc<str>, u32)>,
}

impl Work {
    fn next(&self, count: u32) -> Option<Step> {
        if self.over {
            return None;
        }
        let page = self.wanted.front().map(|p| Step::Words(*p));
        let copy = || self.copy.as_ref().map(|c| Step::Copy(c.what, c.next));
        let find = || {
            let s = self.search.as_ref().filter(|s| !s.is_done(count))?;
            let text = s.texts.get(s.next as usize).cloned().flatten();
            let known = s.hits.last().filter(|h| h.page + 1 == s.next).map_or(0, |h| h.to);
            // What begins on the page before and goes on here may have begun there again.
            let known = known.max(s.hits.last().filter(|h| h.page + 2 == s.next).map_or(0, |h| h.over));
            let before = s.before.clone().map(|text| (text, known));
            Some(Step::Find(Find { id: s.id, page: s.next, what: s.what.clone(), text, before }))
        };
        page.or_else(copy).or_else(find)
    }
}

impl Search {
    fn is_done(&self, count: u32) -> bool {
        self.more || self.next >= count
    }

    /// The matches on a page have been looked for, and the one that goes on there.
    fn add(&mut self, page: u32, mut found: Vec<(u32, u32)>, across: Option<(u32, u32, u32)>) {
        if let (Some((from, to, over)), Some(page)) = (across, page.checked_sub(1)) {
            self.more |= self.hits.len() >= MOST;
            if !self.more {
                self.hits.push(Hit { page, from, to, over });
            }
            found.retain(|m| m.0 >= over);
        }
        let room = MOST - self.hits.len().min(MOST);
        self.more |= found.len() > room;
        self.hits.extend(found.into_iter().take(room).map(|(from, to)| Hit { page, from, to, over: 0 }));
        self.next = page + 1;
    }

    fn keep(&mut self, page: u32, text: &Arc<str>) {
        let i = page as usize;
        if self.kept + text.len() > TEXT {
            return;
        }
        if self.texts.len() <= i {
            self.texts.resize(i + 1, None);
        }
        if let Some(place) = self.texts.get_mut(i).filter(|t| t.is_none()) {
            *place = Some(text.clone());
            self.kept += text.len();
        }
    }
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

/// The thread: works until there is nothing more to do.
fn run(paper: &Paper, count: u32, work: &Mutex<Work>, bell: &Bell) {
    loop {
        let step = {
            let mut w = lock(work);
            let step = w.next(count);
            // Said under the lock: who wants something afterwards starts another one.
            w.running = step.is_some();
            step
        };
        let Some(step) = step else { return };
        let news = match step {
            Step::Words(page) => {
                let words = paper.words(page).map(Arc::new);
                let mut w = lock(work);
                w.wanted.pop_front();
                w.got.push((page, words));
                true
            }
            Step::Copy(what, page) => {
                let words = paper.words(page);
                let size = paper.sizes().get(page as usize).copied().unwrap_or((1.0, 1.0));
                let part = words.as_ref().map_or("", |words| slice(&words.text, what.part(page, words, size)));
                let mut w = lock(work);
                // It may be another one by now.
                match w.copy.as_mut().filter(|c| c.what == what && c.next == page) {
                    Some(copy) => {
                        join(&mut copy.out, part);
                        copy.next += 1;
                        let done = page >= *what.pages().end() || copy.out.len() > COPY;
                        if done {
                            w.copied = w.copy.take().map(|c| c.out);
                        }
                        done
                    }
                    None => false,
                }
            }
            Step::Find(Find { id, page, what, text, before }) => {
                let text = text.or_else(|| paper.words(page).map(|words| words.text.into()));
                let found = text.as_ref().map(|text| matches(text, &what)).unwrap_or_default();
                let both = text.as_ref().zip(before.as_ref());
                let over = both.and_then(|(text, (before, start))| across(before, *start, text, &what));
                let mut w = lock(work);
                match &mut w.search {
                    Some(s) => {
                        if let Some(text) = &text {
                            s.keep(page, text);
                        }
                        if s.id == id {
                            s.add(page, found, over);
                            s.before = text;
                        }
                        let tell = s.is_done(count) || s.told.is_none_or(|t| t.elapsed() >= TELL);
                        if tell {
                            s.told = Some(Instant::now());
                        }
                        tell
                    }
                    None => false,
                }
            }
        };
        if news {
            lock(work).news = true;
            bell.ring();
        }
    }
}

/// Puts the text of another page behind that of the ones before it.
fn join(out: &mut String, part: &str) {
    if !out.is_empty() && !out.ends_with('\n') && !part.is_empty() {
        out.push('\n');
    }
    out.push_str(part);
}

/// How the search goes.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct Progress {
    pub count: usize,
    /// There are more, or there may be.
    pub more: bool,
    pub at: Option<usize>,
}

/// What is under the pointer.
#[derive(Debug, Default, PartialEq)]
pub(crate) struct Under {
    pub text: bool,
    /// The address for an `href`.
    pub link: Option<String>,
}

/// What a tab knows of the text of its file.
pub(crate) struct Texts {
    paper: Arc<Paper>,
    bell: Bell,
    /// Pages that are shown. The file may have more.
    count: u32,
    work: Arc<Mutex<Work>>,
    /// Those that were used last are at the end. `None`: there is nothing to be had.
    kept: Vec<(u32, Option<Arc<Words>>)>,
    asked: Vec<u32>,
    /// The elements of the pages, and the one that stands for links.
    pub sheets: Vec<NodeId>,
    pub link: Option<NodeId>,
    pub chosen: Option<Chosen>,
    /// The pointer went down on a page and is still down.
    pub dragging: bool,
    /// The match that the user has gone to.
    here: Option<Hit>,
    /// It is not in sight yet.
    pub goal: Option<Hit>,
    /// Steps of the user, back or not, that wait for matches.
    steps: VecDeque<bool>,
    told: Option<Progress>,
}

impl Drop for Texts {
    fn drop(&mut self) {
        lock(&self.work).over = true;
    }
}

impl Texts {
    pub fn new(paper: Arc<Paper>, count: usize, bell: Bell) -> Texts {
        Texts {
            count: count.min(paper.sizes().len()) as u32,
            paper,
            bell,
            work: Arc::default(),
            kept: Vec::new(),
            asked: Vec::new(),
            sheets: Vec::new(),
            link: None,
            chosen: None,
            dragging: false,
            here: None,
            goal: None,
            steps: VecDeque::new(),
            told: None,
        }
    }

    /// Whether the thread has something for the page.
    pub fn has_news(&self) -> bool {
        lock(&self.work).news
    }

    /// Sees to it that there is a thread.
    fn start(&mut self) {
        if std::mem::replace(&mut lock(&self.work).running, true) {
            return;
        }
        let (paper, count, work, bell) = (self.paper.clone(), self.count, self.work.clone(), self.bell.clone());
        // With the job of the page, for which the process is counted.
        let job = lean_sys::same_job(move || run(&paper, count, &work, &bell));
        if std::thread::Builder::new().name("paper-text".into()).stack_size(512 << 10).spawn(job).is_err() {
            let mut w = lock(&self.work);
            (w.running, w.copy) = (false, None);
            w.wanted.clear();
            self.asked.clear();
        }
    }

    /// The words of a page. If they are not here, they are asked for.
    pub fn words(&mut self, page: u32) -> Option<Arc<Words>> {
        if let Some(i) = self.kept.iter().position(|k| k.0 == page) {
            // The one that was used last goes last.
            self.kept[i..].rotate_left(1);
            return self.kept.last()?.1.clone();
        }
        if page < self.count && !self.asked.contains(&page) {
            self.asked.push(page);
            lock(&self.work).wanted.push_back(page);
            self.start();
        }
        None
    }

    /// Whether it is known that there are none.
    fn is_wordless(&self, page: u32) -> bool {
        page >= self.count || self.kept.iter().any(|k| k.0 == page && k.1.is_none())
    }

    fn size(&self, page: u32) -> (f32, f32) {
        self.paper.sizes().get(page as usize).copied().unwrap_or((1.0, 1.0))
    }

    /// Takes what the thread has. Returns a text for the clipboard.
    pub fn take(&mut self) -> Option<String> {
        let (got, copied) = {
            let mut w = lock(&self.work);
            w.news = false;
            (std::mem::take(&mut w.got), w.copied.take())
        };
        for (page, words) in got {
            self.asked.retain(|p| *p != page);
            self.kept.push((page, words));
        }
        let old = self.kept.len().saturating_sub(KEPT);
        self.kept.drain(..old);
        copied.filter(|text| !text.is_empty())
    }

    /// Lets go of what can be had again.
    pub fn rest(&mut self) {
        self.kept = Vec::new();
    }

    // ----- under the pointer -----

    pub fn under(&mut self, spot: Spot) -> Under {
        let Some(words) = self.words(spot.page) else { return Under::default() };
        let on = |area: &Area| {
            let [left, top, right, bottom] = unit_of(area);
            spot.at.0 >= left && spot.at.0 < right && spot.at.1 >= top && spot.at.1 < bottom
        };
        // The last one is on top.
        let link = words.links.iter().rev().filter(|link| on(&link.area)).find_map(|link| self.address(&link.to));
        Under { text: words.boxes.iter().any(on), link }
    }

    fn address(&self, to: &To) -> Option<String> {
        match to {
            To::Web(address) => {
                let url = Url::parse(address).ok()?;
                let web = matches!(url.scheme(), "http" | "https") && url.has_host();
                (web || lean_sys::outside_scheme(url.as_str()).is_some()).then(|| url.into())
            }
            To::Sheet(page, _) if *page >= self.count => None,
            To::Sheet(page, None) => Some(format!("#page={}", page + 1)),
            To::Sheet(page, Some(down)) => Some(format!("#page={}&down={}", page + 1, down)),
        }
    }

    // ----- what is selected -----

    /// Selects all pages. Returns whether there are any.
    pub fn choose_all(&mut self) -> bool {
        let Some(last) = self.count.checked_sub(1) else { return false };
        let (from, to) = (Spot { page: 0, at: (0.0, 0.0) }, Spot { page: last, at: (1.0, 1.0) });
        self.chosen = Some(Chosen { from, to, unit: Unit::All });
        self.dragging = false;
        true
    }

    /// What the selection covers of a page.
    pub fn marks(&mut self, page: u32) -> Vec<[f32; 4]> {
        let Some(chosen) = self.chosen.filter(|c| !c.is_empty() && c.pages().contains(&page)) else { return Vec::new() };
        let size = self.size(page);
        self.words(page).map(|words| places(&words, chosen.part(page, &words, size))).unwrap_or_default()
    }

    /// The selected text if all of it is here.
    pub fn text(&self) -> Option<String> {
        let chosen = self.chosen.filter(|c| !c.is_empty() && c.pages().count() <= KEPT)?;
        let mut out = String::new();
        for page in chosen.pages() {
            let words = &self.kept.iter().find(|k| k.0 == page)?.1;
            if let Some(words) = words {
                join(&mut out, slice(&words.text, chosen.part(page, words, self.size(page))));
            }
        }
        Some(out).filter(|text| !text.is_empty())
    }

    /// Has the selected text read, for [`take`](Self::take). Returns whether there can
    /// be any.
    pub fn copy(&mut self) -> bool {
        let Some(what) = self.chosen.filter(|c| !c.is_empty()) else { return false };
        lock(&self.work).copy = Some(Copy { what, next: *what.pages().start(), out: String::new() });
        self.start();
        true
    }

    // ----- what is searched -----

    /// Searches for a folded word; for an empty one no more.
    pub fn search(&mut self, what: &str) {
        self.steps.clear();
        (self.goal, self.told) = (None, None);
        {
            let mut w = lock(&self.work);
            let old = w.search.take();
            if what.is_empty() {
                self.here = None;
                return;
            }
            let id = old.as_ref().map_or(0, |s| s.id + 1);
            let (texts, kept) = old.map_or((Vec::new(), 0), |s| (s.texts, s.kept));
            w.search = Some(Search { id, what: what.into(), next: 0, hits: Vec::new(), more: false, before: None, texts, kept, told: None });
        }
        self.start();
    }

    pub fn is_searching(&self) -> bool {
        lock(&self.work).search.is_some()
    }

    pub fn step(&mut self, back: bool) {
        if self.steps.len() < STEPS {
            self.steps.push_back(back);
        }
    }

    /// Goes where the user wanted to, as far as there are matches. `top`: the first
    /// page in sight. Returns how it goes if that is not what was told last.
    pub fn go_on(&mut self, top: u32) -> Option<Progress> {
        let w = lock(&self.work);
        let s = w.search.as_ref()?;
        let done = s.is_done(self.count);
        let begins = |hit: Hit| s.hits.iter().position(|h| (h.page, h.from) == (hit.page, hit.from));
        let mut at = self.here.and_then(begins);
        while let Some(&back) = self.steps.front() {
            let Some(to) = next(&s.hits, at, back, top, done) else {
                if done {
                    self.steps.clear();
                }
                break;
            };
            self.steps.pop_front();
            at = Some(to);
            self.here = s.hits.get(to).copied();
            self.goal = self.here;
        }
        // Typing on stays at a match that still is one.
        if done && at.is_none() {
            self.here = None;
        }
        let now = Progress { count: s.hits.len(), more: s.more || !done, at };
        (self.told != Some(now)).then(|| {
            self.told = Some(now);
            now
        })
    }

    /// Where the match is that the user goes to, once that is known: on this page, and
    /// where on it.
    pub fn reach(&mut self) -> Option<(u32, Option<[f32; 4]>)> {
        let hit = self.goal?;
        let words = self.words(hit.page);
        if words.is_none() && !self.is_wordless(hit.page) {
            return None;
        }
        self.goal = None;
        let first = words.and_then(|words| places(&words, hit.from as usize..hit.to as usize).first().copied());
        Some((hit.page, first))
    }

    /// The matches on a page, and of these the one the user is at.
    pub fn found(&mut self, page: u32) -> (Vec<[f32; 4]>, Vec<[f32; 4]>) {
        let hits: Vec<Hit> = {
            let w = lock(&self.work);
            let Some(s) = &w.search else { return Default::default() };
            let from = s.hits.partition_point(|h| h.page < page);
            // The last one of the page before may go on here.
            let over = from.checked_sub(1).and_then(|i| s.hits.get(i)).filter(|h| h.over > 0 && h.page + 1 == page);
            over.into_iter().chain(s.hits.iter().skip(from).take_while(|h| h.page == page)).copied().collect()
        };
        if hits.is_empty() {
            return Default::default();
        }
        let Some(words) = self.words(page) else { return Default::default() };
        let (now, others): (Vec<Hit>, Vec<Hit>) = hits.into_iter().partition(|h| self.here == Some(*h));
        let all = |hits: Vec<Hit>| {
            let part = |h: &Hit| if h.page == page { h.from as usize..h.to as usize } else { 0..h.over as usize };
            hits.iter().flat_map(|h| places(&words, part(h))).collect()
        };
        (all(others), all(now))
    }
}

/// The match after or before the one at `at`; the first time the first one from the page
/// `top` on. `None` if there is none, or none yet.
fn next(hits: &[Hit], at: Option<usize>, back: bool, top: u32, done: bool) -> Option<usize> {
    let last = hits.len().checked_sub(1)?;
    // Behind which it goes on, or before which.
    let edge = match at {
        Some(at) if back => at,
        Some(at) => at + 1,
        None => hits.partition_point(|h| h.page < top),
    };
    if back {
        return if edge > 0 { Some(edge - 1) } else { done.then_some(last) };
    }
    if edge <= last { Some(edge) } else { done.then_some(0) }
}

#[cfg(test)]
mod tests {
    use lean_ipc::media::Link;

    use super::*;

    /// Lines of characters that are 1000 wide and 2000 high, with as much below them.
    fn words(text: &str) -> Words {
        let (mut x, mut y) = (0u16, 0u16);
        let mut boxes = Vec::new();
        for c in text.chars() {
            if c == '\n' {
                boxes.push([x, y, x, y + 2000]);
                (x, y) = (0, y + 4000);
            } else {
                boxes.push([x, y, x + 1000, y + 2000]);
                x += 1000;
            }
        }
        Words { text: text.into(), boxes, links: vec![Link { area: [0, 0, 1000, 2000], to: To::Sheet(0, None) }] }
    }

    fn spot(page: u32, x: f32, y: f32) -> Spot {
        Spot { page, at: (x * 1000.0 / 65535.0, y * 4000.0 / 65535.0) }
    }

    const SIZE: (f32, f32) = (600.0, 600.0);

    #[test]
    fn what_is_selected() {
        let w = words("one two\nthree");
        let part = |from, to, unit, page| {
            let c = Chosen { from, to, unit };
            slice(&w.text, c.part(page, &w, SIZE)).to_owned()
        };
        assert_eq!(part(spot(0, 1.2, 0.2), spot(0, 5.7, 0.2), Unit::Letter, 0), "ne tw");
        // The other way round, and to the next line.
        assert_eq!(part(spot(0, 2.1, 1.2), spot(0, 4.1, 0.2), Unit::Letter, 0), "two\nth");
        // Beside and below the text.
        assert_eq!(part(spot(0, 30.0, 0.2), spot(0, 40.0, 9.0), Unit::Letter, 0), "\nthree");
        assert_eq!(part(spot(0, 5.0, 0.2), spot(0, 5.0, 0.2), Unit::Word, 0), "two");
        assert_eq!(part(spot(0, 5.0, 0.2), spot(0, 5.0, 0.2), Unit::Line, 0), "one two");
        // Over more pages.
        let (from, to) = (spot(4, 1.1, 1.2), spot(2, 4.1, 0.2));
        assert_eq!([2, 3, 4].map(|p| part(from, to, Unit::Letter, p)), ["two\nthree", "one two\nthree", "one two\nt"]);
    }

    #[test]
    fn lines_are_marked_as_one() {
        let w = words("one two\nthree");
        let near = |a: [f32; 4], b: [u16; 4]| a.iter().zip(unit_of(&b)).all(|(a, b)| (a - b).abs() < 1e-4);
        let all = places(&w, 4..10);
        assert_eq!(all.len(), 2);
        assert!(near(all[0], [4000, 0, 7000, 2000]) && near(all[1], [0, 4000, 2000, 6000]), "{all:?}");
        assert!(places(&w, 7..8).is_empty() && places(&w, 5..99).is_empty());
        assert_eq!((slice("aäb", 1..2), slice("aäb", 1..1), slice("aäb", 2..9), slice("a", 5..6)), ("ä", "", "b", ""));
    }

    #[test]
    fn words_are_found_in_any_case_and_across_lines() {
        assert_eq!(matches("One\n TWO one", "one"), [(0, 3), (9, 12)]);
        assert_eq!(matches("One\n TWO", "e two"), [(2, 8)]);
        // This one gets longer in lower case.
        assert_eq!(matches("\u{130}b", "b"), [(1, 2)]);
        // Divided words, with a hyphen of their own or not.
        assert_eq!(matches("an exam-\nple", "example"), [(3, 12)]);
        assert_eq!(matches("well-\nknown", "well-known"), [(0, 11)]);
        assert_eq!(matches("well-\nknown", "well"), [(0, 4)]);
        assert_eq!(matches("1 -\n2", "1 - 2"), [(0, 5)]);
        assert!(matches("abc", "").is_empty() && matches("", "a").is_empty());
    }

    #[test]
    fn words_are_found_from_one_page_to_the_next() {
        assert_eq!(across("the first page", 0, "ends here", "page ends"), Some((10, 14, 4)));
        assert_eq!(across("the first page\n", 0, "ends here", "page ends"), Some((10, 15, 4)));
        assert_eq!(across("an exam-", 0, "ple", "example"), Some((3, 8, 3)));
        // Not what is on one of them, nor what a match has already.
        assert_eq!(across("a page", 0, "a page", "page"), None);
        assert_eq!((across("a a", 3, "a", "a a"), across("a a", 0, "", "a a"), across("", 0, "a", "a")), (None, None, None));
        let long = "x".repeat(500) + "one";
        assert_eq!(across(&long, 0, &("two".to_owned() + &long), "one two"), Some((500, 503, 3)));

        let mut s = Search { id: 0, what: "a a".into(), next: 1, hits: Vec::new(), more: false, before: None, texts: Vec::new(), kept: 0, told: None };
        s.add(1, vec![(0, 3), (4, 7)], Some((5, 6, 1)));
        assert_eq!(s.hits, [Hit { page: 0, from: 5, to: 6, over: 1 }, Hit { page: 1, from: 4, to: 7, over: 0 }]);
    }

    #[test]
    fn steps_go_round_once_all_is_searched() {
        let hits: Vec<Hit> = [0, 2, 2, 5].map(|page| Hit { page, from: 0, to: 1, over: 0 }).to_vec();
        assert_eq!(next(&hits, None, false, 1, false), Some(1));
        assert_eq!(next(&hits, None, true, 1, false), Some(0));
        assert_eq!(next(&hits, None, false, 6, false), None);
        assert_eq!(next(&hits, None, false, 6, true), Some(0));
        assert_eq!((next(&hits, Some(3), false, 0, false), next(&hits, Some(3), false, 0, true)), (None, Some(0)));
        assert_eq!((next(&hits, Some(0), true, 0, false), next(&hits, Some(0), true, 0, true)), (None, Some(3)));
        assert_eq!((next(&hits, Some(1), true, 0, false), next(&[], None, false, 0, true)), (Some(0), None));
    }

    #[test]
    fn matches_and_text_are_bounded() {
        let mut s = Search { id: 0, what: "a".into(), next: 0, hits: Vec::new(), more: false, before: None, texts: Vec::new(), kept: 0, told: None };
        s.add(0, vec![(0, 1); MOST - 1], None);
        assert!(!s.is_done(2));
        s.add(1, vec![(0, 1); 5], None);
        assert_eq!((s.hits.len(), s.more, s.next), (MOST, true, 2));
        let text: Arc<str> = "x".repeat(TEXT / 2).into();
        (0..4).for_each(|page| s.keep(page, &text));
        assert_eq!((s.kept, s.texts.len()), (TEXT, 2));
    }
}
