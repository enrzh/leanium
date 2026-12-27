//! Refuses requests for advertising and trackers, and hides what is left of them, by filter lists
//! that the user has chosen. It is off until he turns it on, and no list comes with the browser.
//!
//! * `rule`: one line of a list.
//! * [`Table`]: all lists compiled, shared by all pages.
//! * [`Blocker`]: the one of a profile, with the sites that it is off for. The browser has it;
//!   the process of a page has none and asks.
//! * `hiding`: which selectors a document gets.
//!
//! `security::blocked` asks it for every request of a page, where the policies are asked too.
//! Rules can refuse and hide, nothing else: they lead nowhere and run nothing. What the user opens
//! in a tab is never asked about.

mod added;
mod hiding;
mod rule;
mod table;

use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use lean_net::{registrable_domain, Profile};
use lean_style::Url;

pub use added::{Added, Sight, Step, Watch};
pub(crate) use added::Seen;
pub(crate) use hiding::{answer, expect, Hiding};
pub use table::{Builder, Counts, Table, MAX_TABLE};

use table::Asked;

/// How long a request waits at the start for the table to be read.
const PATIENCE: Duration = Duration::from_secs(2);

/// What a request is for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u16)]
pub(crate) enum Kind {
    Script = rule::SCRIPT,
    Image = rule::IMAGE,
    Style = rule::STYLE,
    Font = rule::FONT,
    Media = rule::MEDIA,
    Object = rule::OBJECT,
    Xhr = rule::XHR,
    Socket = rule::SOCKET,
    Ping = rule::PING,
    Frame = rule::FRAME,
}

/// The site that the user turns the blocker off for: the registrable domain of a page on the web,
/// or its host if it has none. A `blob:` address is of the site of its maker.
pub fn site_of(url: &str) -> Option<String> {
    let url = url.strip_prefix("blob:").unwrap_or(url);
    let url = Url::parse(url).ok().filter(|u| matches!(u.scheme(), "http" | "https"))?;
    let host = url.host_str().filter(|h| !h.is_empty())?;
    Some(registrable_domain(host).unwrap_or(host).to_owned())
}

/// What was refused on one page with all its frames.
#[derive(Debug)]
pub struct Tally {
    /// The address of the page, not that of a frame in it.
    top: Url,
    /// Numbers of the addresses: the parser asks for what was looked for ahead of it again.
    refused: Mutex<HashSet<u32>>,
    /// What exceptions say of the page, with the number of the table that said so above it.
    says: AtomicU64,
    /// See [`Tally::set_page`].
    page: AtomicU64,
}

/// Nobody wants to know more.
const MAX_COUNT: usize = 10_000;

/// Set in [`Tally::says`] once it is known.
const KNOWN: u64 = 1 << 15;

impl Tally {
    pub(crate) fn of(page: &Url) -> Tally {
        Tally { top: page.clone(), refused: Mutex::default(), says: AtomicU64::new(0), page: AtomicU64::new(0) }
    }

    /// How many files, each counted once.
    pub fn refused(&self) -> u32 {
        self.refused.lock().unwrap_or_else(PoisonError::into_inner).len() as u32
    }

    pub(crate) fn add(&self, url: &Url) {
        let mut all = self.refused.lock().unwrap_or_else(PoisonError::into_inner);
        if all.len() < MAX_COUNT {
            all.insert(rule::hash(b'u', url.as_str()));
        }
    }
}

#[derive(Default)]
struct State {
    table: Option<Arc<Table>>,
    /// Counts the tables, from 1.
    number: u64,
    /// What its owner knows it by.
    stamp: Option<u64>,
    /// The table is being read from the disk since then.
    since: Option<Instant>,
    /// Sites that it is off for.
    off: HashSet<String>,
}

/// The blocker of a profile. See the [module](self).
#[derive(Default)]
pub struct Blocker {
    /// That of a private profile has the one of the ordinary profile.
    core: Arc<Core>,
    /// Sites that are switched in a private window, and whether it is off for them. Nobody else
    /// hears of them, and they go with the profile.
    own: Option<Mutex<HashMap<String, bool>>>,
    /// Rules of extensions, and whether there are any. Private windows have others.
    added: Mutex<Arc<Vec<Added>>>,
    has_added: AtomicBool,
    /// Who looks at the requests, and whether anybody does.
    watch: Mutex<Option<Watch>>,
    is_watched: AtomicBool,
}

#[derive(Default)]
struct Core {
    on: AtomicBool,
    state: Mutex<State>,
    ready: Condvar,
}

impl Blocker {
    /// The one of a profile.
    pub fn of(profile: &Profile) -> Arc<Blocker> {
        profile.companion(Blocker::default)
    }

    /// Has a private profile follow that of the ordinary windows: the same switch, the same table
    /// and the same sites that it is off for, except those of [`switch_here`](Self::switch_here).
    /// Before anybody asks for the one of `private`.
    pub fn follow(private: &Profile, home: &Profile) {
        // One after the other, as nobody may ask for one while he makes one.
        let core = Blocker::of(home).core.clone();
        private.companion(|| Blocker { core, own: Some(Mutex::default()), ..Blocker::default() });
    }

    /// Turns it off for the site of a page, or on again, in private windows only. False if this
    /// is the blocker of ordinary ones, where it is for the owner to keep that.
    pub fn switch_here(&self, url: &str) -> bool {
        let Some(own) = &self.own else { return false };
        if let Some(site) = site_of(url) {
            let is_off = self.is_off_for(url);
            own.lock().unwrap_or_else(PoisonError::into_inner).insert(site, !is_off);
        }
        true
    }

    /// The same if it is there and on.
    pub(crate) fn working(profile: &Profile) -> Option<Arc<Blocker>> {
        profile.known_companion::<Blocker>().filter(|b| b.is_on())
    }

    fn lock(&self) -> MutexGuard<'_, State> {
        self.core.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Whether the user has turned it on.
    pub fn is_on(&self) -> bool {
        self.core.on.load(Ordering::Acquire)
    }

    /// Turns it on: requests wait a moment for the table.
    pub fn begin(&self) {
        self.lock().since = Some(Instant::now());
        self.core.on.store(true, Ordering::Release);
    }

    /// Puts a table in place of the one before. `None` if there is none. `stamp` is for its
    /// owner, see [`stamp`](Self::stamp).
    pub fn set(&self, table: Option<Arc<Table>>, stamp: u64) {
        let mut state = self.lock();
        state.number += 1;
        (state.table, state.stamp, state.since) = (table, Some(stamp), None);
        self.core.ready.notify_all();
    }

    /// What was given with the table that is in place.
    pub fn stamp(&self) -> Option<u64> {
        self.lock().stamp
    }

    /// What is in that table.
    pub fn counts(&self) -> Option<Counts> {
        self.with(Table::counts)
    }

    /// Turns it off and forgets the table.
    pub fn end(&self) {
        self.core.on.store(false, Ordering::Release);
        let mut state = self.lock();
        state.number += 1;
        (state.table, state.stamp, state.since) = (None, None, None);
        self.core.ready.notify_all();
    }

    /// Says for which [sites](site_of) it is off.
    pub fn leave_alone(&self, sites: impl IntoIterator<Item = String>) {
        self.lock().off = sites.into_iter().collect();
    }

    /// Whether it does nothing on a page with this address.
    pub fn is_off_for(&self, url: &str) -> bool {
        site_of(url).is_some_and(|s| self.is_off(&self.lock(), &s))
    }

    fn is_off(&self, state: &State, site: &str) -> bool {
        let own = self.own.as_ref().and_then(|own| own.lock().unwrap_or_else(PoisonError::into_inner).get(site).copied());
        own.unwrap_or_else(|| state.off.contains(site))
    }

    /// Whether it is worth asking what is hidden on this page. Nobody waits for the table here.
    pub(crate) fn may_hide(&self, page: &Tally) -> bool {
        self.is_on() && matches!(page.top.scheme(), "http" | "https") && !self.is_off_for(page.top.as_str())
    }

    /// The table and its number, unless it is off for the page.
    fn table_for(&self, page: &Url) -> Option<(Arc<Table>, u64)> {
        let mut state = self.lock();
        while let Some(left) = state.since.and_then(|t| PATIENCE.checked_sub(t.elapsed())) {
            state = self.core.ready.wait_timeout(state, left).unwrap_or_else(PoisonError::into_inner).0;
        }
        let table = state.table.clone().filter(|_| self.is_on())?;
        let host = page.host_str().unwrap_or("");
        let is_off = self.is_off(&state, registrable_domain(host).unwrap_or(host));
        (!is_off).then_some((table, state.number))
    }

    /// What exceptions say of the page at the top.
    fn of_page(table: &Table, number: u64, page: &Tally) -> u16 {
        let known = page.says.load(Ordering::Relaxed);
        if known & KNOWN != 0 && known >> 16 == number {
            return (known & (KNOWN - 1)) as u16;
        }
        let bits = table.of_page(page.top.as_str(), page.top.host_str().unwrap_or("")) & (KNOWN - 1) as u16;
        page.says.store(number << 16 | KNOWN | u64::from(bits), Ordering::Relaxed);
        bits
    }

    /// Whether a rule refuses a request of a document at `by` in this page.
    pub(crate) fn refuses(&self, page: &Tally, by: &Url, url: &Url, kind: Kind) -> bool {
        let Some((table, number)) = self.table_for(&page.top) else { return false };
        if Self::of_page(&table, number, page) & rule::DOCUMENT != 0 {
            return false;
        }
        asked(by, url, kind, |asked| table.refuses(asked))
    }

    /// Style rules for a document: those for its site if it is the `first` question, and the
    /// general ones below these names. `None` if nothing is hidden there.
    pub(crate) fn hide(&self, page: &Tally, by: &Url, first: bool, names: &[u32]) -> Option<String> {
        let (table, number) = self.table_for(&page.top)?;
        let host = by.host_str().unwrap_or("");
        let says = Self::of_page(&table, number, page) & rule::DOCUMENT | table.of_page(by.as_str(), host);
        if says & (rule::DOCUMENT | rule::NO_HIDING) != 0 {
            return None;
        }
        let names = if says & rule::NO_GENERIC != 0 { &[][..] } else { names };
        Some(table.hide(host, first && says & rule::NO_SPECIFIC == 0, names))
    }

    /// Asks the table something, if there is one.
    fn with<T>(&self, ask: impl FnOnce(&Table) -> T) -> Option<T> {
        let table = self.lock().table.clone()?;
        Some(ask(&table))
    }
}

/// Asks something about a request as a table wants to have it.
fn asked<T>(by: &Url, url: &Url, kind: Kind, ask: impl FnOnce(&Asked) -> T) -> T {
    let (own, other) = (by.host_str().unwrap_or(""), url.host_str().unwrap_or(""));
    let third = own != other && registrable_domain(own).is_none_or(|s| registrable_domain(other) != Some(s));
    let address = url.as_str();
    let address = address.split_once('#').map_or(address, |(a, _)| a);
    ask(&Asked { url: address, by: own, third, kind: kind as u16 })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_private_profile_follows_the_ordinary_one_and_tells_it_nothing() {
        let (home, private) = (Profile::ephemeral(), Profile::ephemeral());
        let ordinary = Blocker::of(&home);
        Blocker::follow(&private, &home);
        let beside = Blocker::of(&private);
        assert!(!beside.is_on());
        ordinary.begin();
        let mut b = Builder::default();
        b.add("||ads.test^");
        ordinary.set(b.build().map(Arc::new), 1);
        ordinary.leave_alone(["off.test".to_owned()]);
        assert!(beside.is_on() && beside.is_off_for("https://off.test/"));
        let table = |b: &Blocker| b.lock().table.clone().unwrap();
        assert!(Arc::ptr_eq(&table(&ordinary), &table(&beside)), "one table for both");
        // What is switched there stays there, in both directions.
        assert!(beside.switch_here("https://www.a.test/") && beside.switch_here("https://off.test/"));
        assert!(beside.is_off_for("https://a.test/") && !beside.is_off_for("https://off.test/"));
        assert!(!ordinary.is_off_for("https://a.test/") && ordinary.is_off_for("https://off.test/"));
        assert!(!ordinary.switch_here("https://a.test/") && !ordinary.is_off_for("https://a.test/"));
        let refuses = |b: &Blocker, page: &str| {
            let url = |s: &str| Url::parse(s).unwrap();
            b.refuses(&Tally::of(&url(page)), &url(page), &url("https://ads.test/x.js"), Kind::Script)
        };
        assert!(refuses(&ordinary, "https://a.test/") && !refuses(&beside, "https://a.test/") && refuses(&beside, "https://off.test/"));
        // A later private one knows nothing of it.
        let later = Profile::ephemeral();
        Blocker::follow(&later, &home);
        assert!(!Blocker::of(&later).is_off_for("https://a.test/"));
        ordinary.end();
        assert!(!beside.is_on());
    }

    #[test]
    fn a_page_is_told_whether_to_ask() {
        let blocker = Blocker::default();
        let page = |url: &str| Tally::of(&Url::parse(url).unwrap());
        assert!(!blocker.may_hide(&page("https://a.test/")));
        blocker.begin();
        blocker.leave_alone(["off.test".to_owned()]);
        assert!(blocker.may_hide(&page("https://a.test/")) && !blocker.may_hide(&page("https://off.test/")) && !blocker.may_hide(&page("data:,")));
    }
}
