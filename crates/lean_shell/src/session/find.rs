//! Finding text in the page.
//!
//! Matches go across elements as long as these are parts of one line of text.
//! They are looked for anew when the page has a new layout, but only while the
//! search is open; nothing but their places is kept.
//!
//! The page learns nothing of what is typed: neither events nor scrolling nor
//! any change of the document. It cannot tell by its pauses either: when the page
//! has changed, matches are looked for on another thread, a few times a minute at
//! most, and marking them always takes the same time. Only when the user goes to a match, what it is in
//! is opened, with a `beforematch`, and the page scrolls there, as after a click
//! on a link to that place. The same holds for the passages of `#:~:text=`.

use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use lean_dom::{atoms as a, Document, NodeId};
use lean_js::ScrollAlign;
use lean_layout::TextPosition;
use lean_paint::{FontContext, Rect};
use lean_style::{ContentVisibility, Display, StyleMap, Visibility};

use super::{is_until_found, PageSession, Update};

/// More matches are not counted.
const MOST: usize = 10_000;
/// So many are marked, and it may take this long.
const MARKS: usize = 300;
const MARK_TIME: Duration = Duration::from_millis(8);
/// It takes exactly this long if the page may have caused it.
const MARK_SLICE: Duration = Duration::from_millis(4);
/// A page that has changed is searched again when it was quiet for this long, or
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

/// Matches, and whether there are more.
type Matches = (Vec<Match>, bool);

/// An open search.
pub(super) struct Search {
    what: String,
    all: Vec<Match>,
    more: bool,
    at: Option<usize>,
    /// The layout that these are of.
    generation: u64,
    /// Those of a later one come from another thread.
    coming: Option<(u64, Arc<Mutex<Option<Matches>>>)>,
    pace: Pace,
    told: Option<Found>,
    /// The user has asked for what is to be marked.
    asked: bool,
    /// The marks, and what they were made for.
    marks: Option<(((f32, f32), Option<usize>), Vec<Rect>, Vec<Rect>)>,
}

/// How often a page that changes is searched again. It goes on when the user types
/// something else.
#[derive(Clone, Copy)]
struct Pace {
    /// The last layout that was seen, and since when it is there.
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

    fn see(&mut self, generation: u64, now: Instant) {
        if self.seen != generation {
            (self.seen, self.since) = (generation, now);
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
    text: String,
    /// From where on `text` is that of a node: byte by byte, or all of it for one
    /// character.
    runs: Vec<(usize, TextPosition, bool)>,
}

impl Folded {
    fn end_line(&mut self) {
        if !self.text.is_empty() && !self.text.ends_with('\n') {
            self.text.push('\n');
        }
    }

    fn add(&mut self, node: NodeId, text: &str) {
        let mut goes_on = false;
        for (offset, c) in text.char_indices() {
            let before = self.text.len();
            fold(&mut self.text, c);
            let exact = self.text.len() - before == c.len_utf8();
            if !(goes_on && exact) && self.text.len() > before {
                self.runs.push((before, TextPosition { node, offset }, exact));
            }
            goes_on = exact;
        }
    }

    /// Where the character at `at` is in the document.
    fn place(&self, at: usize) -> Option<TextPosition> {
        let i = self.runs.partition_point(|r| r.0 <= at).checked_sub(1)?;
        let (start, from, exact) = self.runs[i];
        Some(TextPosition { offset: from.offset + if exact { at - start } else { 0 }, ..from })
    }

    /// The part of the document that a part of the text stands for.
    pub fn part(&self, from: usize, to: usize) -> Option<Match> {
        let last = self.text.get(from..to)?.char_indices().next_back()?.0;
        Some(Match { from: self.place(from)?, last: self.place(from + last)? })
    }

    fn matches(&self, what: &str) -> Matches {
        let mut found = self.text.match_indices(what);
        let all = found.by_ref().take(MOST).filter_map(|(i, t)| self.part(i, i + t.len())).collect();
        (all, found.next().is_some())
    }
}

fn fold(out: &mut String, c: char) {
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
    while let Some(next) = open.pop() {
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
        let (mut closed, mut shown) = (closed, shown);
        let mut inline = true;
        if doc.is_element(node) {
            if matches!(
                doc.tag(node),
                Some(a::SCRIPT | a::STYLE | a::TEMPLATE | a::TITLE | a::NOSCRIPT | a::TEXTAREA | a::SELECT | a::IFRAME | a::VIDEO | a::AUDIO | a::CANVAS)
            ) {
                out.end_line();
                continue;
            }
            let own = styles.get(node).filter(|_| !closed);
            let parent = doc.parent(node).filter(|&p| doc.tag(p) == Some(a::DETAILS) && doc.attr_by_name(p, "open").is_none());
            if own.is_none_or(|s| s.layout.display == Display::None) {
                // What is skipped as it is far away has no styles yet.
                let skipped = own.is_none() && doc.flat_parent_element(node).and_then(|p| styles.get(p)).is_some_and(|s| s.rare.content_visibility != ContentVisibility::Visible);
                if !closed && parent.is_none() && !skipped {
                    continue;
                }
                closed = true;
                inline = is_inline(doc, node);
            } else if let Some(s) = own {
                if s.rare.content_visibility == ContentVisibility::Hidden && !is_until_found(doc, node) {
                    out.end_line();
                    continue;
                }
                shown = s.text.visibility == Visibility::Visible;
                inline = matches!(s.layout.display, Display::Inline | Display::Contents);
            }
            inline &= !matches!(doc.tag(node), Some(a::BR | a::IMG));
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
    out
}

impl PageSession<'_> {
    /// The user has typed something to look for; nothing ends the search.
    pub(super) fn find(&mut self, what: &str) {
        let what = folded(what);
        if what.is_empty() {
            self.search = None;
            self.updates.push(Update::Found(Found::default()));
            return;
        }
        let old = self.search.take();
        let pace = old.as_ref().map(|s| s.pace);
        let before = old.and_then(|s| Some(s.all.get(s.at?)?.from));
        self.search = Some(Search {
            what,
            all: Vec::new(),
            more: false,
            at: None,
            generation: 0,
            coming: None,
            pace: pace.unwrap_or_else(|| Pace::new(Instant::now())),
            told: None,
            asked: true,
            marks: None,
        });
        self.search_again();
        // Typing on stays at a match that still is one.
        if let Some(s) = &mut self.search {
            s.at = before.and_then(|b| s.all.iter().position(|m| m.from == b));
        }
        self.tell_found();
    }

    /// The text of the document as it is, and of which layout that is.
    fn read_page(&mut self) -> Option<(u64, Folded)> {
        self.thaw();
        self.refresh_now();
        let v = self.view.borrow();
        let styles = v.styles.as_ref()?;
        Some((self.generation(), self.engine.doc(|doc| fold_document(doc, styles))))
    }

    /// The user wants all matches in the document as it is.
    fn search_again(&mut self) {
        let Some((generation, page)) = self.read_page() else { return };
        let Some(s) = &mut self.search else { return };
        s.coming = None;
        s.asked = true;
        let found = page.matches(&s.what);
        s.take(generation, found);
    }

    fn tell_found(&mut self) {
        let Some(s) = &mut self.search else { return };
        let found = Found { count: s.all.len(), more: s.more, at: s.at };
        if s.told.replace(found) != Some(found) {
            self.updates.push(Update::Found(found));
        }
    }

    /// When a page that has changed is to be searched again, or that was done.
    pub(super) fn search_at(&self, now: Instant) -> Option<Instant> {
        let s = self.search.as_ref()?;
        if let Some((_, slot)) = &s.coming {
            return slot.lock().unwrap_or_else(PoisonError::into_inner).is_some().then_some(now);
        }
        if s.pace.seen != self.generation() {
            return Some(now);
        }
        s.pace.due()
    }

    /// The page has changed meanwhile, or matches have come.
    pub(super) fn follow_search(&mut self, now: Instant) {
        let generation = self.generation();
        let Some(s) = &mut self.search else { return };
        s.pace.see(generation, now);
        if s.generation == generation {
            s.pace.outdated = None;
        }
        if let Some((of, slot)) = s.coming.take() {
            let found = slot.lock().unwrap_or_else(PoisonError::into_inner).take();
            match found {
                Some(found) => {
                    s.take(of, found);
                    s.pace.outdated = (of != generation).then_some(now);
                    self.tell_found();
                }
                None => s.coming = Some((of, slot)),
            }
            return;
        }
        if s.pace.due().is_none_or(|at| at > now) {
            return;
        }
        s.pace.spare = s.pace.spare.saturating_sub(1);
        let what = s.what.clone();
        let Some((of, page)) = self.read_page() else { return };
        let slot = Arc::new(Mutex::new(None));
        let (theirs, bell) = (slot.clone(), self.services.borrow().bell.clone());
        std::thread::spawn(lean_sys::same_job(move || {
            let found = page.matches(&what);
            *theirs.lock().unwrap_or_else(PoisonError::into_inner) = Some(found);
            bell.ring();
        }));
        if let Some(s) = &mut self.search {
            s.coming = Some((of, slot));
        }
    }

    /// The user goes to the next match, or the one before. The first time it is
    /// the first one in sight or below.
    pub(super) fn find_next(&mut self, back: bool) {
        if self.search.as_ref().is_some_and(|s| s.generation != self.generation()) || self.is_outdated() {
            self.search_again();
        }
        let Some(s) = &self.search else { return };
        let count = s.all.len();
        if count == 0 {
            return self.tell_found();
        }
        let to = match s.at {
            Some(i) if back => (i + count - 1) % count,
            Some(i) => (i + 1) % count,
            None => {
                let top = self.scroll().1;
                let below = |m: &Match| self.text_rect(m.from.node).is_some_and(|(_, r)| r.bottom() > top);
                let first = s.all.iter().position(below).unwrap_or(0);
                if back { (first + count - 1) % count } else { first }
            }
        };
        let goal = s.all[to];
        if let Some(s) = &mut self.search {
            (s.at, s.marks, s.asked) = (Some(to), None, true);
        }
        self.show_match(goal);
        // The page may have changed everything.
        if self.search.as_ref().is_some_and(|s| s.generation != self.generation()) {
            self.search_again();
        }
        self.tell_found();
    }

    /// Goes to the first passage that the link to this page is about, once the
    /// page is there. The page hears of nothing but of that. If the user has
    /// scrolled meanwhile, he stays there.
    pub(super) fn meet_passage(&mut self) {
        if self.passages.is_empty() || !self.is_loaded() || self.frozen || self.frost.bare || self.frost.packed.is_some() {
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
        // First the boxes around it, which the page knows by element.
        if !seen(self).is_some_and(|s| s.1) {
            self.scroll_into_view(parent, ScrollAlign::Center);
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

    /// The box that a text node is in, with the element it is of.
    fn text_rect(&self, node: NodeId) -> Option<(NodeId, Rect)> {
        let v = self.view.borrow();
        let layout = v.layout.as_ref()?;
        let index = &mut v.index.borrow_mut();
        self.engine.doc(|doc| {
            let mut at = Some(node).filter(|n| doc.is_alive(*n));
            while let Some(n) = at {
                at = doc.flat_parent_element(n);
                if let Some(r) = at.and_then(|p| layout.node_rect_with(p, index)) {
                    return at.map(|p| (p, r));
                }
            }
            None
        })
    }

    /// The marks for the matches around what is in sight, and for the one the
    /// user has gone to, in page coordinates.
    pub(super) fn found_marks(&mut self) -> (Vec<Rect>, Vec<Rect>) {
        let (at, height) = (self.scroll(), self.height());
        let Some(s) = &self.search else {
            return (Vec::new(), self.passage.map(|m| self.rects_of(&m)).unwrap_or_default());
        };
        // Those that come into sight are there before.
        let near = |old: (f32, f32)| (old.1 - at.1).abs() < height / 2.0 && old.0 == at.0;
        if let Some((key, all, now)) = &s.marks {
            // Until a page that has changed was searched again, they stay.
            if key.1 == s.at && (near(key.0) || s.generation != self.generation()) {
                return (all.clone(), now.clone());
            }
        }
        let start = Instant::now();
        let time = if s.asked { MARK_TIME } else { MARK_SLICE };
        let (top, bottom) = (at.1 - height, at.1 + 2.0 * height);
        let seen = |r: &Rect| r.bottom() > top && r.y < bottom;
        let now = s.at.and_then(|i| s.all.get(i)).map(|m| self.rects_of(m)).unwrap_or_default();
        let mut all: Vec<Rect> = Vec::new();
        // Most pages go from top to bottom.
        let begin = s.all.partition_point(|m| self.text_rect(m.from.node).is_some_and(|(_, r)| r.bottom() <= top));
        // One is marked however long it takes.
        let full = |all: &Vec<Rect>| all.len() >= MARKS || !all.is_empty() && start.elapsed() > time;
        let mut i = begin;
        let mut wrapped = false;
        let most = if s.asked { time * 2 } else { time };
        while !full(&all) && start.elapsed() < most {
            if i >= s.all.len() && !wrapped {
                (i, wrapped) = (0, true);
            }
            if i >= if wrapped { begin } else { s.all.len() } {
                break;
            }
            let Some((parent, around)) = self.text_rect(s.all[i].from.node) else {
                i += 1;
                continue;
            };
            // All that are in the same element, one below the other.
            let inside = |m: &Match| self.text_rect(m.from.node).is_some_and(|r| r.0 == parent);
            let count = s.all[i..].iter().take_while(|m| start.elapsed() < most && inside(m)).count().max(1);
            let group = &s.all[i..i + count];
            i += count;
            if !seen(&around) {
                continue;
            }
            // From what is in sight downwards, then upwards.
            let above = |m: &Match| self.rects_of(m).first().is_some_and(|r| r.bottom() <= at.1);
            let from = if count > 8 && around.y < at.1 { group.partition_point(above) } else { 0 };
            for part in [&mut group[from..].iter() as &mut dyn Iterator<Item = &Match>, &mut group[..from].iter().rev()] {
                for m in part {
                    let rects = self.rects_of(m);
                    if !rects.is_empty() && !rects.iter().any(seen) || full(&all) {
                        break;
                    }
                    if now.first() != rects.first() {
                        all.extend(rects.into_iter().filter(seen));
                    }
                }
            }
        }
        let asked = s.asked;
        if let Some(s) = &mut self.search {
            s.marks = Some(((at, s.at), all.clone(), now.clone()));
            s.asked = false;
        }
        if !asked {
            // The page may look how long it had to wait.
            std::thread::sleep(MARK_SLICE.saturating_sub(start.elapsed()));
        }
        (all, now)
    }
}

impl Search {
    /// These are the matches now.
    fn take(&mut self, generation: u64, (all, more): Matches) {
        let here = self.at.and_then(|i| self.all.get(i)).copied();
        (self.all, self.more) = (all, more);
        self.at = here.and_then(|h| self.all.iter().position(|m| m.from == h.from).or(self.at.filter(|i| *i < self.all.len())));
        (self.generation, self.marks) = (generation, None);
        self.pace.outdated = None;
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
    use std::time::{Duration, Instant};

    use super::{folded, passages, split_directive, Pace, QUIET, RESTLESS};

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
