//! Filter lists as one table of bytes, the same in memory and on the disk.
//!
//! Every rule stands in the table once, below one name that an address, a site or a document
//! has to have for the rule to matter: a whole host, a word of the address, the site that asks,
//! a class. Who asks looks up the names that there are, some twenty for a request, and compares
//! only the rules that he finds there.
//!
//! The parts, all numbers with the low byte first:
//!
//! ```text
//! head     mark, version, lengths, counts, checksum
//! starts   65537 x u32   where the names with these upper 16 bits begin in `names`
//! names    n x (u32 name, u32 place of the rule), sorted
//! sites    lists of sites: u32 length, then the numbers of `rule::domain`, sorted
//! rules    u16 flags, then for a request u16 kinds; u16 length; u32 place of its sites if it
//!          has some; the pattern or the selector
//! ```
//!
//! With 8 bytes for a name and 6 in front of the pattern, `||ads.example^` takes 26 bytes: 100000
//! rules like it are 2.6 MB, and 0.3 MB for the starts. Lists as people use them, with longer
//! patterns, sites and 40000 selectors among them, come to 5 to 7 MB (calculated, not measured).
//!
//! A damaged table gives wrong answers, but nothing reads beyond it.

use std::collections::{HashMap, HashSet};
use std::ops::Range;
use std::sync::OnceLock;

use super::rule::*;

const MARK: &[u8; 8] = b"LFTABLE\x01";
const HEAD: usize = 48;
const STARTS: usize = (1 << 16) + 1;
/// Most bytes of a table.
pub const MAX_TABLE: usize = 64 << 20;
/// Most rules in all lists.
const MAX_RULES: usize = 600_000;
/// Most rules below one name. A list with more of them would hold up every request.
const MOST: u32 = 1024;
/// The same for words that are in most addresses, and for rules without any name.
const MOST_COMMON: u32 = 128;
/// Below this name are the rules for requests that have none.
const NAMELESS: u32 = 0;
/// Rules that are compared, and steps in patterns, before a request is let through.
const MAX_WORK: u32 = 200_000;
/// Bytes of an address that are looked at.
const MAX_ADDRESS: usize = 4096;
/// Words of it.
const MAX_WORDS: usize = 256;
/// Names of sites that a rule without a word can stand below.
const MAX_BELOW: usize = 64;
/// Bytes of the filter of [`Table::outline`].
pub(super) const OUTLINE: usize = 1 << 16;
/// Most text of a style sheet for one question.
const MAX_SHEET: usize = 256 << 10;

/// Words that say little about an address.
const COMMON: [&str; 24] = [
    "http", "https", "www", "com", "net", "org", "de", "io", "js", "css", "html", "php", "png", "jpg", "gif", "svg", "webp", "img", "images", "image", "static",
    "cdn", "assets", "api",
];

fn is_common(word: &str) -> bool {
    COMMON.iter().any(|c| c.eq_ignore_ascii_case(word))
}

/// The name of a class, an id or an attribute.
pub(super) fn name_of(text: &str) -> u32 {
    hash(b'k', text)
}

fn word_of(text: &str) -> u32 {
    text.bytes().any(|b| b.is_ascii_uppercase()).then(|| hash(b't', &text.to_ascii_lowercase())).unwrap_or_else(|| hash(b't', text))
}

/// What a rule for this site stands below, by the number that the rule has of it: the site
/// asks, or something is hidden on it. An empty name is any site.
fn of_asker(site: u32) -> u32 {
    site ^ 0x5bd1_e995
}

fn of_site(site: u32) -> u32 {
    site ^ 0x1b87_3593
}

/// A request, as the rules see it.
pub(super) struct Asked<'a> {
    /// Without a fragment.
    pub url: &'a str,
    /// The host of the document that asks, empty if it has none.
    pub by: &'a str,
    /// The request goes to another site.
    pub third: bool,
    /// One bit of `rule::REQUESTS`, or those of `rule::OF_PAGES`.
    pub kind: u16,
}

/// How much was understood.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Counts {
    /// Rules for requests.
    pub requests: u32,
    /// Selectors.
    pub hiding: u32,
    /// Lines that are left out: not understood, too general, or too many.
    pub left: u32,
}

impl Counts {
    /// What is in use.
    pub fn used(&self) -> u32 {
        self.requests.saturating_add(self.hiding)
    }
}

/// All lists together, shared by all pages.
pub struct Table {
    bytes: Box<[u8]>,
    names: Range<usize>,
    sites: Range<usize>,
    rules: Range<usize>,
    counts: Counts,
    outline: OnceLock<Box<[u8]>>,
}

impl std::fmt::Debug for Table {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Table").field("bytes", &self.bytes.len()).field("counts", &self.counts).finish()
    }
}

fn u32_at(bytes: &[u8], at: usize) -> Option<u32> {
    bytes.get(at..at.checked_add(4)?)?.try_into().ok().map(u32::from_le_bytes)
}

fn u16_at(bytes: &[u8], at: usize) -> Option<u16> {
    bytes.get(at..at.checked_add(2)?)?.try_into().ok().map(u16::from_le_bytes)
}

/// For damage on the disk, not against anybody.
fn checksum(bytes: &[u8]) -> u32 {
    let (words, rest) = bytes.split_at(bytes.len() - bytes.len() % 8);
    let step = |h: u64, w: u64| (h ^ w).wrapping_mul(0x9e37_79b9_7f4a_7c15).rotate_left(23);
    let mut h = 0;
    for w in words.chunks_exact(8) {
        h = step(h, w.try_into().map_or(0, u64::from_le_bytes));
    }
    h = rest.iter().fold(h, |h, b| step(h, u64::from(*b)));
    (h ^ h >> 32) as u32
}

/// A rule in the table.
struct Rule<'a> {
    flags: u16,
    kinds: u16,
    sites: Option<u32>,
    text: &'a [u8],
}

impl Table {
    /// The table that [`bytes`](Self::bytes) were of. `None` if they are damaged or of another version.
    pub fn from_bytes(bytes: Vec<u8>) -> Option<Table> {
        if bytes.len() > MAX_TABLE || bytes.get(..8)? != MARK {
            return None;
        }
        let field = |i: usize| u32_at(&bytes, 8 + 4 * i);
        let (names, sites, rules) = (field(0)? as usize, field(1)? as usize, field(2)? as usize);
        let counts = Counts { requests: field(3)?, hiding: field(4)?, left: field(5)? };
        let from = HEAD + 4 * STARTS;
        let names = from..from.checked_add(names)?;
        let sites = names.end..names.end.checked_add(sites)?;
        let rules = sites.end..sites.end.checked_add(rules)?;
        if rules.end != bytes.len() || checksum(bytes.get(HEAD..)?) != field(6)? {
            return None;
        }
        Some(Table { bytes: bytes.into(), names, sites, rules, counts, outline: OnceLock::new() })
    }

    /// For the disk.
    pub fn bytes(&self) -> &[u8] {
        &self.bytes
    }

    /// What is in it.
    pub fn counts(&self) -> Counts {
        self.counts
    }

    fn name(&self, i: usize) -> u32 {
        u32_at(&self.bytes, self.names.start + 8 * i).unwrap_or(0)
    }

    /// The places of the rules below a name.
    fn below(&self, name: u32) -> impl Iterator<Item = u32> + '_ {
        let all = self.names.len() / 8;
        let start = |i: usize| (u32_at(&self.bytes, HEAD + 4 * i).unwrap_or(0) as usize).min(all);
        let upper = (name >> 16) as usize;
        let (mut from, mut to) = (start(upper), start(upper + 1));
        // The first one that is not less.
        while from < to {
            let mid = from + (to - from) / 2;
            if self.name(mid) < name {
                from = mid + 1;
            } else {
                to = mid;
            }
        }
        (from..all).take_while(move |i| self.name(*i) == name).map(move |i| u32_at(&self.bytes, self.names.start + 8 * i + 4).unwrap_or(u32::MAX))
    }

    fn rule(&self, place: u32) -> Option<Rule<'_>> {
        let all = self.bytes.get(self.rules.clone())?;
        let mut at = place as usize;
        let flags = u16_at(all, at)?;
        at += 2;
        let mut kinds = 0;
        if flags & (HIDE | UNHIDE) == 0 {
            kinds = u16_at(all, at)?;
            at += 2;
        }
        let length = usize::from(u16_at(all, at)?);
        at += 2;
        let mut sites = None;
        if flags & DOMAINS != 0 {
            sites = Some(u32_at(all, at)?);
            at += 4;
        }
        Some(Rule { flags, kinds, sites, text: all.get(at..at + length)? })
    }

    /// Whether a rule holds on a site: the nearest host in its list decides, else whether the
    /// list only takes some out.
    fn holds(&self, sites: Option<u32>, host: &str) -> bool {
        let Some(place) = sites else { return true };
        let Some(all) = self.bytes.get(self.sites.clone()) else { return false };
        let at = place as usize;
        let Some(length) = u32_at(all, at).map(|n| n as usize).filter(|n| *n <= all.len() / 4) else { return false };
        let get = |i: usize| u32_at(all, at + 4 + 4 * i).unwrap_or(0);
        for above in hosts_above(host) {
            let wanted = domain(above, false);
            let (mut from, mut to) = (0, length);
            while from < to {
                let mid = from + (to - from) / 2;
                if get(mid) & !1 < wanted {
                    from = mid + 1;
                } else {
                    to = mid;
                }
            }
            if from < length && get(from) & !1 == wanted {
                return get(from) & 1 == 0;
            }
        }
        (0..length).all(|i| get(i) & 1 != 0)
    }

    /// Whether a request is refused.
    pub(super) fn refuses(&self, asked: &Asked) -> bool {
        let seen = Seen::new(asked);
        let mut work = 0;
        let mut refused = false;
        for rule in seen.names().iter().flat_map(|n| self.below(*n)).filter_map(|place| self.rule(place)) {
            let wanted = rule.flags & (ALLOW | HIDE | UNHIDE) == 0 && (!refused || rule.flags & IMPORTANT != 0);
            if wanted && self.fits(&rule, asked, &seen, &mut work) {
                if rule.flags & IMPORTANT != 0 {
                    return true;
                }
                refused = true;
            }
        }
        // If there was too much to do, an exception may have been missed.
        refused && self.exceptions(asked, &seen, &mut work) == 0 && work < MAX_WORK
    }

    /// What exceptions say of a document as a whole: bits of `rule::OF_PAGES`.
    pub(super) fn of_page(&self, url: &str, host: &str) -> u16 {
        let asked = Asked { url, by: host, third: false, kind: OF_PAGES };
        self.exceptions(&asked, &Seen::new(&asked), &mut 0) & OF_PAGES
    }

    fn exceptions(&self, asked: &Asked, seen: &Seen, work: &mut u32) -> u16 {
        let mut found = 0;
        for rule in seen.names().iter().flat_map(|n| self.below(*n)).filter_map(|place| self.rule(place)) {
            let news = rule.kinds & asked.kind & !found;
            if rule.flags & ALLOW != 0 && news != 0 && self.fits(&rule, asked, seen, work) {
                found |= news;
                if found == asked.kind {
                    break;
                }
            }
        }
        found
    }

    fn fits(&self, rule: &Rule, asked: &Asked, seen: &Seen, work: &mut u32) -> bool {
        *work += 1;
        rule.kinds & asked.kind != 0
            && rule.flags & (if asked.third { FIRST } else { THIRD }) == 0
            && *work < MAX_WORK
            && matches(rule, seen, work)
            && self.holds(rule.sites, asked.by)
    }

    /// Selectors to hide on a site: its own if `own`, and the general ones below these names.
    /// A style sheet.
    pub(super) fn hide(&self, host: &str, own: bool, names: &[u32]) -> String {
        let of_host: Vec<u32> = hosts_above(host).map(|h| of_site(domain(h, false))).collect();
        let found = |name: &u32, kind: u16| {
            let rules = self.below(*name).filter_map(|place| self.rule(place));
            rules.filter(move |r| r.flags & kind != 0 && self.holds(r.sites, host)).map(|r| r.text).collect::<Vec<_>>()
        };
        let mut done: HashSet<&[u8]> = of_host.iter().chain([&of_site(domain("", false))]).flat_map(|n| found(n, UNHIDE)).collect();
        let mut out = String::new();
        let own = of_host.iter().filter(|_| own);
        for text in own.chain(names).flat_map(|n| found(n, HIDE)) {
            let Ok(selector) = std::str::from_utf8(text) else { continue };
            if done.insert(text) && out.len() + selector.len() < MAX_SHEET {
                out.push_str(selector);
                // One that is not valid takes no other one with it.
                out.push_str("{display:none!important}\n");
            }
        }
        out
    }

    /// Whether there are general selectors below a name.
    pub(super) fn knows(&self, name: u32) -> bool {
        self.below(name).next().is_some()
    }

    /// The names of all general selectors as a filter: the bit of a name is [`spot`]. For who has
    /// no table.
    pub(super) fn outline(&self) -> &[u8] {
        self.outline.get_or_init(|| {
            let mut out = vec![0u8; OUTLINE];
            for i in 0..self.names.len() / 8 {
                let place = u32_at(&self.bytes, self.names.start + 8 * i + 4).unwrap_or(u32::MAX);
                if self.rule(place).is_some_and(|r| r.flags & GENERIC != 0) {
                    let (byte, bit) = spot(self.name(i));
                    if let Some(b) = out.get_mut(byte) {
                        *b |= bit;
                    }
                }
            }
            out.into()
        })
    }
}

/// Where the filter of [`Table::outline`] has the bit of a name.
pub(super) fn spot(name: u32) -> (usize, u8) {
    let bit = name as usize % (OUTLINE * 8);
    (bit / 8, 1 << (bit % 8))
}

/// An address, taken apart.
struct Seen<'a> {
    /// As it is, and in small letters.
    raw: &'a [u8],
    low: Vec<u8>,
    host: Range<usize>,
    names: Vec<u32>,
}

/// Where the host is in an address.
fn host_in(url: &str) -> Range<usize> {
    let Some(from) = url.find("://").map(|at| at + 3) else { return 0..0 };
    let end = url[from..].find(['/', '?', '#']).map_or(url.len(), |n| from + n);
    let from = url[from..end].rfind('@').map_or(from, |n| from + n + 1);
    let port = url[from..end].rfind(':').filter(|n| !url[from + n..end].contains(']'));
    from..port.map_or(end, |n| from + n)
}

impl<'a> Seen<'a> {
    fn new(asked: &Asked<'a>) -> Seen<'a> {
        let mut end = asked.url.len().min(MAX_ADDRESS);
        while !asked.url.is_char_boundary(end) {
            end -= 1;
        }
        let url = &asked.url[..end];
        let low = url.to_ascii_lowercase();
        let host = host_in(&low);
        let mut names: Vec<u32> = Vec::with_capacity(48);
        let words = low.split(|c: char| !(c.is_ascii() && in_word(c as u8))).filter(|w| w.len() > 1);
        names.extend(words.take(MAX_WORDS).map(|w| hash(b't', w)));
        names.sort_unstable();
        names.dedup();
        names.extend(hosts_above(low.get(host.clone()).unwrap_or("")).map(|h| hash(b'h', h)));
        names.extend(hosts_above(asked.by).map(|h| of_asker(domain(h, false))));
        names.push(NAMELESS);
        Seen { raw: url.as_bytes(), low: low.into_bytes(), host, names }
    }

    fn names(&self) -> &[u32] {
        &self.names
    }
}

fn matches(rule: &Rule, seen: &Seen, work: &mut u32) -> bool {
    let text = if rule.flags & CASE != 0 { seen.raw } else { &seen.low[..] };
    let end = rule.flags & END != 0;
    if rule.flags & HOST != 0 {
        let dots = seen.host.clone().filter(|i| text.get(*i) == Some(&b'.')).map(|i| i + 1);
        return std::iter::once(seen.host.start).chain(dots).any(|from| glob(text, from, rule.text, true, end, work));
    }
    glob(text, 0, rule.text, rule.flags & START != 0, end, work)
}

/// Where a part of a pattern ends if it stands at `from`, and what it costs to see that: one for
/// every few signs that were looked at.
fn weighed(text: &[u8], from: usize, part: &[u8], work: &mut u32) -> Option<usize> {
    let (to, seen) = stands(text, from, part);
    *work = work.saturating_add(1 + (seen / 8) as u32);
    to
}

/// Where a part of a pattern ends if it stands at `from`, and how many of its signs were looked
/// at. `^` is any sign that separates, or the
/// end of the address.
fn stands(text: &[u8], from: usize, part: &[u8]) -> (Option<usize>, usize) {
    for (i, p) in part.iter().enumerate() {
        match (text.get(from + i), p) {
            (None, b'^') if i + 1 == part.len() => return (Some(text.len()), i),
            (None, _) => return (None, i),
            (Some(t), b'^') if t.is_ascii_alphanumeric() || matches!(t, b'_' | b'-' | b'.' | b'%') => return (None, i),
            (Some(_), b'^') => {}
            (Some(t), p) if t != p => return (None, i),
            _ => {}
        }
    }
    (Some(from + part.len()), part.len())
}

/// Whether a pattern with `*` fits from a place on, or with `fixed` just there; with `end` it
/// has to go to the end. It fits nowhere once there was too much [work](MAX_WORK).
fn glob(text: &[u8], from: usize, pattern: &[u8], fixed: bool, end: bool, work: &mut u32) -> bool {
    let mut at = from;
    let mut parts = pattern.split(|b| *b == b'*').enumerate().peekable();
    while let Some((i, part)) = parts.next() {
        let is_last = parts.peek().is_none();
        let ends = |to: usize| !(is_last && end) || to == text.len();
        if i == 0 && fixed {
            match weighed(text, at, part, work).filter(|to| ends(*to)) {
                Some(to) => at = to,
                None => return false,
            }
            continue;
        }
        if is_last && end {
            at = at.max(text.len().saturating_sub(part.len()));
        }
        let first = part.first().copied().filter(|b| *b != b'^');
        let mut found = None;
        for i in at..=text.len() {
            if *work >= MAX_WORK {
                return false;
            }
            if first.is_some() && text.get(i).copied() != first {
                *work += 1;
                continue;
            }
            found = weighed(text, i, part, work).filter(|to| ends(*to));
            if found.is_some() {
                break;
            }
        }
        match found {
            Some(to) => at = to,
            None => return false,
        }
    }
    true
}

/// Makes a [`Table`] of lists.
#[derive(Default)]
pub struct Builder {
    rules: Vec<Net>,
    bad: HashSet<Net>,
    /// Selector, sites, and whether it is an exception.
    hides: Vec<(Box<str>, Vec<u32>, bool)>,
    left: u32,
}

impl Builder {
    /// Takes the rules of a list, and says how many there were.
    pub fn add(&mut self, text: &str) -> Counts {
        let mut counts = Counts::default();
        for line in text.trim_start_matches('\u{feff}').lines() {
            let full = self.rules.len() + self.hides.len() >= MAX_RULES;
            match read(line) {
                Line::Nothing => {}
                Line::Net(rule) if !full => {
                    counts.requests += 1;
                    self.rules.push(rule);
                }
                Line::Bad(rule) if self.bad.len() < MAX_RULES => {
                    self.bad.insert(rule);
                }
                Line::Hide(hide) if !full => {
                    counts.hiding += 1;
                    self.hides.push((hide.selector.into(), hide.domains, hide.not));
                }
                _ => counts.left = counts.left.saturating_add(1),
            }
        }
        self.left = self.left.saturating_add(counts.left);
        counts
    }

    /// The table. `None` if it would be too large.
    pub fn build(mut self) -> Option<Table> {
        let mut out = Writer::default();
        let bad = std::mem::take(&mut self.bad);
        let mut seen: HashSet<Net> = HashSet::with_capacity(self.rules.len());
        let mut rules = std::mem::take(&mut self.rules);
        rules.retain(|r| !bad.contains(r) && seen.insert(r.clone()));
        drop((seen, bad));
        // How often each word is there: the rarest one finds a rule with the least work.
        let mut often: HashMap<u32, u32> = HashMap::new();
        for rule in &rules {
            for word in rule.words() {
                *often.entry(word_of(word)).or_default() += 1;
            }
        }
        let mut counts = Counts { left: self.left, ..Counts::default() };
        for rule in &rules {
            if out.request(rule, &often) { counts.requests += 1 } else { counts.left += 1 }
        }
        drop((rules, often));

        // An exception that names no site takes the selector out everywhere.
        let never: HashSet<Box<str>> = self.hides.iter().filter(|h| h.2 && h.1.is_empty()).map(|h| h.0.clone()).collect();
        let mut seen: HashSet<(&str, &[u32], bool)> = HashSet::new();
        for (selector, sites, not) in &self.hides {
            if !seen.insert((&**selector, sites.as_slice(), *not)) || !*not && never.contains(selector) && sites.iter().all(|s| s & 1 != 0) || *not && sites.is_empty() {
                continue;
            }
            if out.hide(selector, sites, *not) { counts.hiding += 1 } else { counts.left += 1 }
        }
        out.finish(counts)
    }
}

#[derive(Default)]
struct Writer {
    names: Vec<(u32, u32)>,
    /// How many are below each name.
    below: HashMap<u32, u32>,
    sites: Vec<u8>,
    /// Where lists of sites are already.
    known: HashMap<Vec<u32>, u32>,
    rules: Vec<u8>,
}

impl Writer {
    fn has_room(&self, name: u32, most: u32) -> bool {
        self.below.get(&name).is_none_or(|n| *n < most)
    }

    fn file(&mut self, name: u32, place: u32) {
        *self.below.entry(name).or_default() += 1;
        self.names.push((name, place));
    }

    fn sites_at(&mut self, sites: &[u32]) -> u32 {
        if let Some(at) = self.known.get(sites) {
            return *at;
        }
        let at = self.sites.len() as u32;
        self.sites.extend((sites.len() as u32).to_le_bytes());
        self.sites.extend(sites.iter().flat_map(|s| s.to_le_bytes()));
        self.known.insert(sites.to_vec(), at);
        at
    }

    fn write(&mut self, flags: u16, kinds: Option<u16>, sites: &[u32], text: &str) -> Option<u32> {
        let length = u16::try_from(text.len()).ok()?;
        let at = u32::try_from(self.rules.len()).ok().filter(|_| self.rules.len() + self.sites.len() < MAX_TABLE)?;
        self.rules.extend(flags.to_le_bytes());
        self.rules.extend(kinds.into_iter().flat_map(u16::to_le_bytes));
        self.rules.extend(length.to_le_bytes());
        if flags & DOMAINS != 0 {
            let sites = self.sites_at(sites);
            self.rules.extend(sites.to_le_bytes());
        }
        self.rules.extend(text.as_bytes());
        Some(at)
    }

    /// False if there is no room for the rule.
    fn request(&mut self, rule: &Net, often: &HashMap<u32, u32>) -> bool {
        let mut names: Vec<(u32, u32)> = Vec::new();
        if let Some(host) = rule.host() {
            // Most hosts are there once.
            names.push((0, hash(b'h', host)));
        }
        for word in rule.words() {
            let name = word_of(word);
            let much = if is_common(word) { u32::MAX - 1 } else { often.get(&name).copied().unwrap_or(0) };
            names.push((much, name));
        }
        names.sort_unstable();
        let most = |much: u32| if much == u32::MAX - 1 { MOST_COMMON } else { MOST };
        let name = names.iter().find(|(much, name)| self.has_room(*name, most(*much))).map(|n| n.1);
        let mut below = Vec::new();
        let only = rule.domains.iter().filter(|d| *d & 1 == 0).count();
        if let Some(name) = name {
            below.push(name);
        } else if self.has_room(NAMELESS, MOST_COMMON) && (only == 0 || only > MAX_BELOW) {
            below.push(NAMELESS);
        } else if only > 0 && only <= MAX_BELOW {
            // The number of a site is known here, not its name, so that is what it is below.
            below.extend(rule.domains.iter().filter(|d| *d & 1 == 0).map(|d| of_asker(*d)));
            below.retain(|n| self.has_room(*n, MOST));
            if below.len() < only {
                return false;
            }
        }
        if below.is_empty() {
            return false;
        }
        let Some(at) = self.write(rule.flags, Some(rule.kinds), &rule.domains, &rule.pattern) else { return false };
        below.into_iter().for_each(|name| self.file(name, at));
        true
    }

    fn hide(&mut self, selector: &str, sites: &[u32], not: bool) -> bool {
        let listed = if sites.is_empty() { 0 } else { DOMAINS };
        if not || sites.iter().any(|s| s & 1 == 0) {
            let flags = listed | if not { UNHIDE } else { HIDE };
            // An exception that takes some sites out holds on all others.
            let mut below: Vec<u32> = sites.iter().filter(|s| *s & 1 == 0).map(|s| of_site(*s)).collect();
            if below.is_empty() {
                below.push(of_site(domain("", false)));
            }
            if !below.iter().all(|n| self.has_room(*n, 4 * MOST)) {
                return false;
            }
            let Some(at) = self.write(flags, None, sites, selector) else { return false };
            below.into_iter().for_each(|name| self.file(name, at));
            return true;
        }
        // Each part of a general one is a rule of its own, if it has a name.
        let mut all = true;
        for part in parts(selector) {
            let name = key_of(part).map(name_of).filter(|n| self.has_room(*n, MOST));
            let at = name.and_then(|n| Some((n, self.write(listed | HIDE | GENERIC, None, sites, part)?)));
            match at {
                Some((name, at)) => self.file(name, at),
                None => all = false,
            }
        }
        all
    }

    fn finish(mut self, counts: Counts) -> Option<Table> {
        self.names.sort_unstable();
        let size = HEAD + 4 * STARTS + 8 * self.names.len() + self.sites.len() + self.rules.len();
        if size > MAX_TABLE {
            return None;
        }
        let mut out = Vec::with_capacity(size);
        out.extend(MARK);
        for n in [8 * self.names.len() as u32, self.sites.len() as u32, self.rules.len() as u32, counts.requests, counts.hiding, counts.left] {
            out.extend(n.to_le_bytes());
        }
        out.resize(HEAD, 0);
        let mut at = 0;
        for upper in 0..STARTS as u32 {
            while self.names.get(at).is_some_and(|n| n.0 >> 16 < upper) {
                at += 1;
            }
            out.extend((at as u32).to_le_bytes());
        }
        for (name, place) in &self.names {
            out.extend(name.to_le_bytes());
            out.extend(place.to_le_bytes());
        }
        out.extend(&self.sites);
        out.extend(&self.rules);
        let sum = checksum(out.get(HEAD..)?).to_le_bytes();
        out.get_mut(32..36)?.copy_from_slice(&sum);
        Table::from_bytes(out)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn table(text: &str) -> Table {
        let mut b = Builder::default();
        b.add(text);
        b.build().unwrap()
    }

    fn asks(t: &Table, by: &str, url: &str, kind: u16) -> bool {
        let host = url[host_in(url)].to_owned();
        let site = |h: &str| lean_net::registrable_domain(h).unwrap_or(h).to_owned();
        t.refuses(&Asked { url, by, third: site(&host) != site(by), kind })
    }

    #[test]
    fn hosts_paths_and_exceptions() {
        let t = table(
            "||ads.test^\n||b.test/pic/*/x^\n/banner/ad.\n|https://start.test/a|\n&ad_box=\n||third.test^$third-party\n||own.test^$~third-party\n\
             @@||ads.test/ok/\n||hard.test^$important\n@@||hard.test^\n||gone.test^\n||gone.test^$badfilter\n||case.test/Ab$match-case\nodd",
        );
        for (url, refused) in [
            ("https://ads.test/x.js", true),
            ("https://sub.ads.test:81/", true),
            ("https://ads.test", true),
            ("https://notads.test/", false),
            ("https://ads.test.other.test/", false),
            ("https://a.test/?u=ads.test/", false),
            ("https://ads.test/ok/1", false),
            ("https://b.test/pic/1/2/x", true),
            ("https://b.test/pic/1/2/xy", false),
            ("https://c.test/banner/ad.png", true),
            ("https://c.test/xbanner/ad.png", false),
            ("https://start.test/a", true),
            ("https://start.test/ab", false),
            ("https://c.test/?q=1&AD_BOX=2", true),
            ("https://third.test/", true),
            ("https://own.test/", false),
            ("https://hard.test/", true),
            ("https://gone.test/", false),
            ("https://case.test/Ab", true),
            ("https://case.test/ab", false),
            ("https://c.test/anodder", true),
            ("https://u:p@ads.test/", true),
        ] {
            assert_eq!(asks(&t, "page.test", url, SCRIPT), refused, "{url}");
        }
        assert!(!asks(&t, "www.third.test", "https://third.test/", SCRIPT) && asks(&t, "www.own.test", "https://own.test/", SCRIPT));
    }

    #[test]
    fn kinds_and_sites() {
        let t = table("||a.test^$image,domain=x.test|~n.x.test\n||b.test^$~script\n$script,domain=y.test\n@@||z.test^$document\n@@||g.test^$generichide");
        let a = "https://a.test/";
        assert!(asks(&t, "x.test", a, IMAGE) && asks(&t, "w.x.test", a, IMAGE));
        assert!(!asks(&t, "n.x.test", a, IMAGE) && !asks(&t, "m.n.x.test", a, IMAGE) && !asks(&t, "q.test", a, IMAGE) && !asks(&t, "x.test", a, SCRIPT));
        assert!(asks(&t, "", "wss://b.test/", SOCKET) && !asks(&t, "", "https://b.test/", SCRIPT));
        assert!(asks(&t, "y.test", "https://any.test/", SCRIPT) && !asks(&t, "q.test", "https://any.test/", SCRIPT));
        assert_eq!(t.of_page("https://z.test/x", "z.test"), DOCUMENT);
        assert_eq!(t.of_page("https://g.test/x", "g.test"), NO_GENERIC);
        assert_eq!(t.of_page("https://q.test/x", "q.test"), 0);
    }

    #[test]
    fn selectors_of_sites_and_general_ones() {
        let t = table("##.ad, #top\n##.never\n#@#.never\na.test##.own > b\na.test#@##top\n~b.test##.but\n##a[href^=\"http://ads\"]\na.test##div:has(> .x)");
        assert_eq!(t.counts().left, 1);
        let names = ["ad", "top", "never", "but", "zzz"].map(name_of);
        let on = |host: &str, own| t.hide(host, own, &names).lines().map(|l| l.replace("{display:none!important}", "")).collect::<Vec<_>>();
        assert_eq!(on("www.a.test", true), [".own > b", "div:has(> .x)", ".ad", ".but"]);
        assert_eq!(on("b.test", true), [".ad", "#top"]);
        assert_eq!(on("a.test", false), [".ad", ".but"]);
        assert!(t.knows(names[0]) && !t.knows(names[2]) && !t.knows(names[4]));
        let has = |n: u32| t.outline()[spot(n).0] & spot(n).1 != 0;
        assert!(has(names[0]) && has(names[3]));
    }

    #[test]
    fn tables_come_back_whole_or_not_at_all() {
        let t = table("||ads.test^\n##.ad");
        let bytes = t.bytes().to_vec();
        assert!(asks(&Table::from_bytes(bytes.clone()).unwrap(), "a.test", "https://ads.test/", IMAGE));
        for i in (0..bytes.len()).step_by(37).chain([0, 8, 33, bytes.len() - 1]) {
            let mut bad = bytes.clone();
            bad[i] ^= 0x10;
            // The number of rules left out may be wrong, nothing else.
            if let Some(t) = Table::from_bytes(bad) {
                assert!((20..HEAD).contains(&i) && t.bytes().len() == bytes.len());
            }
        }
        assert!(Table::from_bytes(bytes[..bytes.len() - 1].to_vec()).is_none() && Table::from_bytes(Vec::new()).is_none());
    }

    #[test]
    fn a_list_cannot_hold_up_requests() {
        // All below one word, and with patterns that take long to refuse.
        let line = |i: usize| format!("/word/*{}*{i}*q\n", "a*".repeat(100));
        let t = table(&(0..5000).map(line).collect::<String>());
        assert_eq!(t.counts().requests, MOST + MOST_COMMON);
        assert_eq!(t.counts().left, 5000 - MOST - MOST_COMMON);
        let url = format!("https://a.test/word/{}", "a".repeat(4000));
        let mut work = 0;
        let asked = Asked { url: &url, by: "", third: true, kind: IMAGE };
        let seen = Seen::new(&asked);
        for rule in seen.names().iter().flat_map(|n| t.below(*n)).filter_map(|p| t.rule(p)) {
            t.fits(&rule, &asked, &seen, &mut work);
        }
        assert!(work < MAX_WORK + 5000, "{work}");
    }

    #[test]
    fn a_single_rule_cannot_either() {
        // At every place of the address nearly all of the pattern fits.
        let rule = |allow: &str| format!("{allow}/word/*{}b\n", "a".repeat(800));
        let url = |end: &str| format!("https://a.test/word/{}{end}", "a".repeat(100_000));
        let (long, fits) = (url(""), format!("https://a.test/word/{}b", "a".repeat(900)));
        let asked = |url| Asked { url, by: "", third: true, kind: IMAGE };
        let t = table(&rule(""));
        let seen = Seen::new(&asked(&long));
        let mut work = 0;
        for rule in seen.names().iter().flat_map(|n| t.below(*n)).filter_map(|p| t.rule(p)) {
            assert!(!t.fits(&rule, &asked(&long), &seen, &mut work));
        }
        assert!((MAX_WORK..MAX_WORK + 200).contains(&work), "{work}");
        assert!(t.refuses(&asked(&fits)));
        // An exception that nobody has got to the end of may have held.
        // With a star, as it would be a regular expression without, which no table has.
        let t = table(&format!("/word/*\n{}", rule("@@")));
        assert!(!t.refuses(&asked(&long)) && !t.refuses(&asked(&fits)));
        assert!(t.refuses(&asked("https://a.test/word/x")));
    }

    #[test]
    fn many_rules_are_small() {
        let mut text = String::new();
        for i in 0..80_000 {
            text.push_str(&format!("||tracker{i}.example{}.test^\n", i % 700));
        }
        for i in 0..20_000 {
            text.push_str(&format!("##.banner-box-{i}\n"));
        }
        let t = table(&text);
        assert_eq!(t.counts(), Counts { requests: 80_000, hiding: 20_000, left: 0 });
        assert!(t.bytes().len() < 5 << 20, "{}", t.bytes().len());
        let began = std::time::Instant::now();
        let urls: Vec<String> = (0..1000).map(|i| format!("https://cdn{i}.tracker{i}.example{}.test/lib/v{i}/some-script.min.js?x={i}&lang=en", i % 700)).collect();
        assert!(urls.iter().all(|u| asks(&t, "news.test", u, SCRIPT)));
        eprintln!("{} bytes, {:?} for a request", t.bytes().len(), began.elapsed() / 1000);
    }
}
