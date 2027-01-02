//! The filter lists that the user has chosen for the blocker (`lean_shell::blocker`): what he has
//! set, their texts, and when they are looked at again.
//!
//! No list comes with the browser, and nothing is fetched until the user turns the blocker on.
//! Then a thread fetches the lists over HTTPS and compiles them; the table is kept, so that the
//! next start only reads it. A list takes the place of the one before only if all of it came and
//! it looks like one. What is sent says nothing of the user: no cookies, no referrer, and the
//! same language for everybody.

use std::collections::{BTreeSet, HashMap};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use lean_net::{AddressPolicy, AddressSpace, CacheMode, CancelHandle, Client, Profile, RedirectMode, Request, RequestCookies};
use lean_shell::blocker::{site_of, Blocker, Builder, Counts, Table, MAX_TABLE};
use lean_style::Url;

use crate::page::Waker;
use crate::pages::escape;
use crate::settings::FORM;

/// Lists that many people use. They belong to those who make them; only their addresses are here.
const KNOWN: [(&str, &str); 4] = [
    ("EasyList: advertising", "https://easylist.to/easylist/easylist.txt"),
    ("EasyPrivacy: trackers", "https://easylist.to/easylist/easyprivacy.txt"),
    ("EasyList Germany: advertising on German sites", "https://easylist.to/easylistgermany/easylistgermany.txt"),
    ("Peter Lowe's list: hosts of both", "https://pgl.yoyo.org/adservers/serverlist.php?hostformat=adblockplus&showintro=1&mimetype=plaintext"),
];

const HEAD: &str = "leanium-filters 1";
/// The files in the profile: what is set, the table, and one for the text of each list.
const NAME: &str = "filters";
const TABLE: &str = "filtertable";
const TEXT: &str = "filterlist";
const MAX_FILE: usize = 256 << 10;
/// Longest list.
const MAX_LIST: usize = 16 << 20;
const MAX_LISTS: u8 = 16;
/// Sites that the blocker is off for.
const MAX_SITES: usize = 2000;
const MAX_ADDRESS: usize = 2048;
/// Lists are fetched again after so many seconds,
const FRESH: u64 = 3 * 86_400;
/// or after a failure.
const AGAIN: u64 = 3600;
/// So often somebody looks whether it is time.
const LOOK: u64 = 60;
const MAX_HOPS: usize = 5;
const PATIENCE: Duration = Duration::from_secs(120);
/// In place of the address for one that came from a file.
const FILE: &str = "file ";

#[derive(Clone, Debug, Default, PartialEq)]
struct List {
    /// Its letter: where its text is kept.
    place: u8,
    /// The address, or [`FILE`] and the name.
    from: String,
    /// When it came, and when somebody asked for it last. Seconds since 1970.
    fetched: u64,
    tried: u64,
    /// Rules in use, and those left out.
    used: u32,
    left: u32,
    /// What went wrong last.
    why: String,
}

#[derive(Debug, Default, PartialEq)]
struct State {
    on: bool,
    lists: Vec<List>,
    /// Sites that it is off for.
    off: BTreeSet<String>,
    /// Another one whenever the texts are others: the table says which it is of.
    stamp: u64,
    is_loaded: bool,
    /// How often it was turned off: what was begun before that is not gone on with.
    ends: u64,
    /// A thread is at work, and something has changed since it looked.
    busy: bool,
    again: bool,
    /// Texts that no profile keeps.
    loose: HashMap<u8, String>,
}

/// One for each profile.
#[derive(Default)]
pub(crate) struct Filters {
    state: Mutex<State>,
    next: AtomicU64,
    /// Ends the request that is under way.
    asks: Mutex<Option<CancelHandle>>,
}

fn now() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |t| t.as_secs())
}

fn name_of(place: u8) -> String {
    format!("{TEXT}{}", char::from(b'a' + place % 26))
}

impl List {
    fn is_file(&self) -> bool {
        self.from.starts_with(FILE)
    }

    fn is_due(&self, now: u64) -> bool {
        let since = |t: u64, wait: u64| t > now || now - t >= wait;
        !self.is_file() && since(self.fetched, FRESH) && since(self.tried, AGAIN)
    }
}

impl State {
    fn to_bytes(&self) -> Vec<u8> {
        let mut out = format!("{HEAD}\nstamp {}\n", self.stamp);
        if self.on {
            out.push_str("blocker on\n");
        }
        for l in &self.lists {
            out.push_str(&format!("list {} {} {} {} {} {}\n", l.place, l.fetched, l.tried, l.used, l.left, l.from));
        }
        for site in &self.off {
            out.push_str(&format!("off {site}\n"));
        }
        out.into_bytes()
    }

    fn parse(bytes: &[u8]) -> State {
        let text = String::from_utf8_lossy(bytes);
        let mut lines = text.lines();
        let mut s = State::default();
        if lines.next() != Some(HEAD) {
            return s;
        }
        for (key, value) in lines.filter_map(|l| l.split_once(' ')) {
            match key {
                "stamp" => s.stamp = value.parse().unwrap_or(0),
                "blocker" => s.on = value == "on",
                "list" => s.lists.extend(parse_list(value).filter(|l| s.lists.iter().all(|o| o.place != l.place))),
                "off" if s.off.len() < MAX_SITES => {
                    s.off.insert(value.to_owned());
                }
                _ => {}
            }
        }
        s
    }

    /// The list from there, a new one if there is none yet. `None` if there is no room.
    fn add(&mut self, from: String) -> Option<&mut List> {
        let at = match self.lists.iter().position(|l| l.from == from) {
            Some(at) => at,
            None => {
                let place = (0..MAX_LISTS).find(|p| self.lists.iter().all(|l| l.place != *p))?;
                self.lists.push(List { place, from, ..List::default() });
                self.lists.len() - 1
            }
        };
        self.lists.get_mut(at)
    }
}

fn parse_list(text: &str) -> Option<List> {
    let mut parts = text.splitn(6, ' ');
    let mut number = || parts.next()?.parse::<u64>().ok();
    let place = u8::try_from(number()?).ok().filter(|p| *p < MAX_LISTS)?;
    let (fetched, tried, used, left) = (number()?, number()?, number()? as u32, number()? as u32);
    Some(List { place, fetched, tried, used, left, from: parts.next()?.to_owned(), why: String::new() })
}

/// An address that a list may be fetched from.
fn address(text: &str) -> Result<Url, String> {
    let url = Url::parse(text).map_err(|_| "This is no address".to_owned())?;
    if url.scheme() != "https" || !url.username().is_empty() || url.password().is_some() || text.len() > MAX_ADDRESS {
        return Err("Lists are only fetched from https addresses".into());
    }
    Ok(url)
}

/// What a server has said.
struct Said {
    status: u16,
    to: Option<String>,
    body: Vec<u8>,
}

/// Asks for a list, and goes where the server leads. `ask` hears whether it is the address that
/// the user has given.
fn fetch(from: &str, ask: impl Fn(&Url, bool) -> Result<Said, String>) -> Result<String, String> {
    let mut url = address(from)?;
    for hop in 0..=MAX_HOPS {
        let said = ask(&url, hop == 0)?;
        match said.status {
            200 => return Ok(String::from_utf8(said.body).unwrap_or_else(|e| String::from_utf8_lossy(e.as_bytes()).into_owned())),
            301 | 302 | 303 | 307 | 308 => {
                let to = said.to.and_then(|to| url.join(&to).ok()).ok_or("The server leads nowhere")?;
                url = address(to.as_str())?;
            }
            other => return Err(format!("The server answered {other}")),
        }
    }
    Err("The server leads around in circles".into())
}

fn ask(client: &Client, url: &Url, first: bool, cancel: CancelHandle) -> Result<Said, String> {
    let mut r = Request::get(url.as_str());
    r.cancel = Some(cancel);
    r.headers = vec![("Accept".into(), "text/plain,*/*;q=0.5".into()), ("Accept-Language".into(), "en".into())];
    r.timeout = Some(PATIENCE);
    r.max_response_bytes = Some(MAX_LIST);
    r.redirects = RedirectMode::Manual;
    r.cookies = RequestCookies::Omit;
    r.cache_mode = CacheMode::NoStore;
    r.cache_partition = Some("filters".into());
    r.disk_cache = false;
    if !first {
        // Only the user can name something in his own network.
        r.addresses = AddressPolicy::AtLeast(AddressSpace::Public);
    }
    let answer = client.fetch(&r).map_err(|e| e.to_string())?;
    let to = answer.header("location").map(str::to_owned);
    Ok(Said { status: answer.status, to, body: answer.body })
}

/// Whether a text is a list, and one that can take the place of one with so many rules.
fn check(text: &str, before: u32) -> Result<Counts, String> {
    if text.trim_start_matches(['\u{feff}', ' ', '\r', '\n', '\t']).starts_with('<') {
        return Err("This is a page, not a list".into());
    }
    let counts = Builder::default().add(text);
    match counts.used() {
        0 => Err("There is no rule in it that is understood".into()),
        used if used < before / 4 => Err("It has far fewer rules than before".into()),
        _ => Ok(counts),
    }
}

impl Filters {
    /// Those of a profile.
    pub fn of(profile: &Profile) -> Arc<Filters> {
        let filters = profile.companion(Filters::default);
        {
            let mut state = filters.lock();
            if !state.is_loaded {
                *state = profile.read_own(NAME, MAX_FILE).map(|b| State::parse(&b)).unwrap_or_default();
                state.is_loaded = true;
            }
        }
        filters
    }

    fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn keep(&self, profile: &Profile, state: &State) -> bool {
        // What is not kept holds as long as the window.
        let kept = profile.write_own(NAME, &state.to_bytes()).is_ok();
        // Somebody looks soon.
        self.next.store(0, Ordering::Relaxed);
        kept
    }

    /// Before the first page: pages wait a moment for the table if it is on.
    pub fn start(self: &Arc<Self>, client: &Arc<Client>, waker: &Waker) {
        let (on, off) = {
            let state = self.lock();
            (state.on, state.off.clone())
        };
        if on {
            let blocker = Blocker::of(client.profile());
            blocker.leave_alone(off);
            if !blocker.is_on() {
                blocker.begin();
                self.work(client, waker);
            }
        }
    }

    /// Now and then: fetches the lists again when it is time.
    pub fn tend(self: &Arc<Self>, client: &Arc<Client>, waker: &Waker) {
        if self.is_time(now()) {
            self.work(client, waker);
        }
    }

    /// Whether a list is due. Every window asks, but only one of them in a while is told so, and
    /// none while a thread is at work.
    fn is_time(&self, now: u64) -> bool {
        // Far beyond that the clock was set back.
        if self.next.load(Ordering::Relaxed).checked_sub(now).is_some_and(|left| left > 0 && left <= LOOK) {
            return false;
        }
        self.next.store(now + LOOK, Ordering::Relaxed);
        let state = self.lock();
        state.on && !state.busy && state.lists.iter().any(|l| l.is_due(now))
    }

    /// Has a thread do what is to be done.
    fn work(self: &Arc<Self>, client: &Arc<Client>, waker: &Waker) {
        {
            let mut state = self.lock();
            state.again = true;
            if std::mem::replace(&mut state.busy, true) {
                return;
            }
        }
        let (filters, client, waker) = (self.clone(), client.clone(), waker.clone());
        let begun = std::thread::Builder::new().name("filters".into()).spawn(move || {
            while filters.goes_on() {
                filters.round(client.profile(), |url, first| ask(&client, url, first, filters.may_ask()?));
                waker();
            }
        });
        if begun.is_err() {
            self.lock().busy = false;
        }
    }

    /// Whether something has changed since the last round. If not, the work is over.
    fn goes_on(&self) -> bool {
        let mut state = self.lock();
        state.busy = std::mem::take(&mut state.again);
        state.busy
    }

    /// What ends the next request. An error if the user has turned it off meanwhile.
    fn may_ask(&self) -> Result<CancelHandle, String> {
        let state = self.lock();
        if !state.on {
            return Err("It is off".into());
        }
        // Whoever turns it off does so before or after, but not in between.
        let cancel = CancelHandle::new();
        *self.asks.lock().unwrap_or_else(PoisonError::into_inner) = Some(cancel.clone());
        drop(state);
        Ok(cancel)
    }

    /// The table that there is, then the lists that are due, then the table of those.
    fn round(&self, profile: &Profile, ask: impl Fn(&Url, bool) -> Result<Said, String>) {
        let blocker = Blocker::of(profile);
        let (on, ends) = {
            let state = self.lock();
            (state.on, state.ends)
        };
        if !on {
            return blocker.end();
        }
        self.renew(profile, &blocker);
        let due: Vec<List> = self.lock().lists.iter().filter(|l| l.is_due(now())).cloned().collect();
        // One that the user has taken out, or all of them, are not asked for any more.
        let is_wanted = |list: &List| {
            let state = self.lock();
            state.on && state.ends == ends && state.lists.iter().any(|l| l.place == list.place && l.from == list.from)
        };
        for list in due {
            if !is_wanted(&list) {
                continue;
            }
            // The way there may lead over several addresses.
            let ask = |url: &Url, first: bool| if is_wanted(&list) { ask(url, first) } else { Err("It is not wanted any more".into()) };
            let came = fetch(&list.from, ask).and_then(|text| Ok((check(&text, list.used)?, text)));
            let mut state = self.lock();
            if !state.on || state.ends != ends {
                // It is still due when it is on again.
                break;
            }
            // The user may have taken it out meanwhile.
            let Some(l) = state.lists.iter_mut().find(|l| l.place == list.place && l.from == list.from) else { continue };
            l.tried = now();
            match came {
                Ok((counts, text)) => {
                    (l.fetched, l.why) = (l.tried, String::new());
                    (l.used, l.left) = (counts.used(), counts.left);
                    put(&mut state, profile, list.place, text);
                }
                Err(why) => l.why = why,
            }
            self.keep(profile, &state);
        }
        self.renew(profile, &blocker);
    }

    /// Puts the table in place that is of the texts as they are now, from the disk if it is there.
    fn renew(&self, profile: &Profile, blocker: &Blocker) {
        let (stamp, places) = {
            let state = self.lock();
            (state.stamp, state.lists.iter().map(|l| l.place).collect::<Vec<u8>>())
        };
        if blocker.stamp() == Some(stamp) {
            return;
        }
        let kept = profile.read_own(TABLE, MAX_TABLE + 8).and_then(|mut bytes| {
            let table = (bytes.len() > 8).then(|| bytes.split_off(8))?;
            (bytes == stamp.to_le_bytes()).then(|| Table::from_bytes(table)).flatten()
        });
        let table = kept.or_else(|| {
            let mut builder = Builder::default();
            for place in places {
                let loose = self.lock().loose.get(&place).cloned();
                let text = loose.or_else(|| Some(String::from_utf8_lossy(&profile.read_own(&name_of(place), MAX_LIST)?).into_owned()));
                builder.add(&text.unwrap_or_default());
            }
            let table = builder.build()?;
            let _ = profile.write_own(TABLE, &[&stamp.to_le_bytes()[..], table.bytes()].concat());
            Some(table)
        });
        // Turned off meanwhile, it must not come back.
        let state = self.lock();
        if state.on {
            blocker.set(table.map(Arc::new), stamp);
        }
    }

    // ----- what the user does -----

    /// Whether a change was persisted. `None` if this is not a filter setting.
    pub fn change(&self, profile: &Profile, key: &str, value: &str) -> Option<Result<bool, String>> {
        let mut state = self.lock();
        match key {
            "blocker" if matches!(value, "on" | "off") => {
                let was = std::mem::replace(&mut state.on, value == "on");
                if was && !state.on {
                    state.ends += 1;
                    if let Some(asks) = self.asks.lock().unwrap_or_else(PoisonError::into_inner).take() {
                        asks.cancel();
                    }
                }
            }
            "filter-list-0" | "filter-list-1" | "filter-list-2" | "filter-list-3" if matches!(value, "on" | "off") => {
                let at = key.bytes().last().map_or(0, |b| usize::from(b.wrapping_sub(b'0')));
                let (_, from) = KNOWN.get(at)?;
                if value == "off" {
                    take_out(&mut state, profile, |l| l.from == *from);
                } else if state.add((*from).to_owned()).is_none() {
                    return Some(Err("There are too many lists".into()));
                }
            }
            "filter-add" if value.is_empty() => {}
            "filter-add" => match address(value) {
                Ok(url) if state.add(url.to_string()).is_some() => {}
                Ok(_) => return Some(Err("There are too many lists".into())),
                Err(why) => return Some(Err(why)),
            },
            "filter-remove" => {
                let place = value.parse().unwrap_or(u8::MAX);
                take_out(&mut state, profile, |l| l.place == place);
            }
            "filter-look" => {
                for l in &mut state.lists {
                    (l.fetched, l.tried) = (0, 0);
                }
            }
            "filter-site" => {
                state.off.remove(value);
            }
            _ => return None,
        }
        Some(Ok(self.keep(profile, &state)))
    }

    /// Has what was changed count.
    pub fn apply(self: &Arc<Self>, client: &Arc<Client>, waker: &Waker) {
        let blocker = Blocker::of(client.profile());
        let (on, off) = {
            let state = self.lock();
            (state.on, state.off.clone())
        };
        blocker.leave_alone(off);
        if !on {
            return blocker.end();
        }
        if !blocker.is_on() {
            blocker.begin();
        }
        self.work(client, waker);
    }

    /// Takes a list from a file of the user. Returns what to tell him.
    pub fn add_file(&self, profile: &Profile, name: &str, text: String) -> String {
        if text.len() > MAX_LIST {
            return "The list is too large".into();
        }
        let counts = match check(&text, 0) {
            Ok(counts) => counts,
            Err(why) => return why,
        };
        let name: String = name.chars().filter(|c| !c.is_control()).take(100).collect();
        let mut state = self.lock();
        let Some(list) = state.add(format!("{FILE}{name}")) else { return "There are too many lists".into() };
        (list.used, list.left, list.fetched) = (counts.used(), counts.left, now());
        let place = list.place;
        put(&mut state, profile, place, text);
        self.keep(profile, &state);
        format!("{} rules, {} left out", counts.used(), counts.left)
    }

    /// Turns it off for the site of this address, or on again.
    pub fn switch_site(&self, profile: &Profile, url: &str) {
        let Some(site) = site_of(url) else { return };
        let mut state = self.lock();
        if !state.off.remove(&site) && state.off.len() < MAX_SITES {
            state.off.insert(site);
        }
        Blocker::of(profile).leave_alone(state.off.clone());
        self.keep(profile, &state);
    }

    #[cfg(test)]
    /// The part of `about:settings`.
    pub fn section(&self) -> String {
        self.section_in(false)
    }

    /// The settings panel in the window's language.
    pub(crate) fn section_in(&self, german: bool) -> String {
        let tr = |en, de| if german { de } else { en };
        let state = self.lock();
        let checked = |on: bool| if on { " checked" } else { "" };
        let mut out = format!(
            "<h2>Blocker</h2><p>{}</p>\
             <div id=lists><p class=toggle><input type=hidden name=blocker value=off>\
             <label><input type=checkbox name=blocker value=on{}> {}</label></p>",
            tr("Block ads and trackers using lists that refresh every few days while enabled.",
               "Bei aktivem Schutz lädt Leanium die Listen alle paar Tage von den angegebenen Adressen."),
            checked(state.on),
            tr("Block by these lists", "Werbung und Tracker mit diesen Listen blockieren")
        );
        for (i, (name, from)) in KNOWN.iter().enumerate() {
            const GERMAN: [&str; KNOWN.len()] = [
                "EasyList · Werbung",
                "EasyPrivacy · Tracker",
                "EasyList Germany · Werbung auf deutschen Seiten",
                "Peter Lowe · Werbung und Tracker",
            ];
            let name = tr(*name, GERMAN[i]);
            let list = state.lists.iter().find(|l| l.from == *from);
            out.push_str(&format!(
                "<p class=toggle><input type=hidden name=filter-list-{i} value=off><label><input type=checkbox name=filter-list-{i} value=on{}> {}</label><small>{}{}</small></p>",
                checked(list.is_some()),
                escape(name),
                escape(from),
                list.map(|l| format!("<br>{}", standing(l, now()))).unwrap_or_default()
            ));
        }
        out.push_str(&format!(
            "</div><form method=get action=\"{FORM}\" class=line><label class=field><b>{}</b><input name=filter-add aria-describedby=list-error placeholder=\"https://\"></label><button>{}</button><small class=error id=list-error role=alert></small></form>",
            tr("Another list", "Weitere Liste"), tr("Add list", "Liste hinzufügen")
        ));
        let button = |key: &str, value: &str, label: &str| {
            format!("<form method=get action=\"{FORM}\"><input type=hidden name={key} value=\"{}\"><button>{label}</button></form>", escape(value))
        };
        for l in state.lists.iter().filter(|l| KNOWN.iter().all(|k| k.1 != l.from)) {
            out.push_str(&format!("<div class=row><span>{}<br><small>{}</small></span>{}</div>", escape(&l.from), standing(l, now()), button("filter-remove", &l.place.to_string(), tr("Remove", "Entfernen"))));
        }
        out.push_str(&button("filter-file", "open", tr("Take a list from a file", "Liste aus Datei laden")));
        let custom = state.lists.iter().any(|l| !l.is_file() && KNOWN.iter().all(|k| k.1 != l.from));
        let show = state.on && state.lists.iter().any(|l| !l.is_file());
        out.push_str(&format!("<div id=refresh-lists{}{}>{}</div>",
            if custom { " data-custom" } else { "" },
            if show { "" } else { " style=\"display:none\"" },
            button("filter-look", "now", tr("Fetch the lists now", "Listen jetzt aktualisieren"))));
        for site in &state.off {
            out.push_str(&format!("<div class=row><span>{} {}</span>{}</div>", tr("Off for", "Deaktiviert für"), escape(site), button("filter-site", site, tr("Turn on again", "Wieder aktivieren"))));
        }
        out
    }
}

/// Keeps the text of a list.
fn put(state: &mut State, profile: &Profile, place: u8, text: String) {
    state.stamp += 1;
    state.loose.remove(&place);
    if profile.write_own(&name_of(place), text.as_bytes()).is_err() {
        state.loose.insert(place, text);
    }
}

fn take_out(state: &mut State, profile: &Profile, which: impl Fn(&List) -> bool) {
    let gone: Vec<u8> = state.lists.iter().filter(|l| which(l)).map(|l| l.place).collect();
    state.lists.retain(|l| !gone.contains(&l.place));
    for place in gone {
        state.stamp += 1;
        state.loose.remove(&place);
        let _ = profile.remove_own(&name_of(place));
    }
}

/// What there is to say about a list.
fn standing(l: &List, now: u64) -> String {
    let mut out = if l.fetched == 0 && l.used == 0 {
        "Not fetched yet".to_owned()
    } else {
        let age = match now.saturating_sub(l.fetched) / 86_400 {
            _ if l.fetched == 0 => "to be fetched again".to_owned(),
            0 => "from today".to_owned(),
            1 => "from yesterday".to_owned(),
            days => format!("{days} days old"),
        };
        format!("{} rules, {} left out, {age}", l.used, l.left)
    };
    if !l.why.is_empty() {
        out.push_str(&format!(". The last try failed: {}", escape(&l.why)));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    const ONE: &str = KNOWN[0].1;

    fn said(status: u16, to: Option<&str>, body: &str) -> Result<Said, String> {
        Ok(Said { status, to: to.map(str::to_owned), body: body.into() })
    }

    #[test]
    fn what_is_set_comes_back() {
        let mut s = State { on: true, stamp: 7, ..State::default() };
        s.off.insert("a.test".into());
        s.add("https://l.test/a b".into()).unwrap().used = 12;
        s.add(format!("{FILE}my list.txt")).unwrap().fetched = 5;
        assert_eq!(State::parse(&s.to_bytes()), s);
        assert_eq!(State::parse(b"garbage\nblocker on"), State::default());
        assert!(!State::parse(HEAD.as_bytes()).on);
    }

    #[test]
    fn lists_come_over_https_only_and_whole() {
        let lead = |to: &'static str| move |url: &Url, first: bool| if first { said(302, Some(to), "") } else { said(200, None, url.as_str()) };
        assert_eq!(fetch("https://l.test/x", lead("/y")).unwrap(), "https://l.test/y");
        assert!(fetch("https://l.test/x", lead("http://l.test/y")).is_err());
        assert!(fetch("https://l.test/x", |_, _| said(302, Some("/x"), "")).is_err());
        assert!(fetch("https://l.test/x", |_, _| said(404, None, "||a.test^")).is_err());
        assert!(fetch("http://l.test/x", |_, _| panic!("asked")).is_err());
        assert!(check("<!doctype html>\n||a.test^", 0).is_err() && check("! nothing", 0).is_err() && check("||a.test^", 100).is_err());
        assert_eq!(check("||a.test^\n##.b\n/x[0-9]/", 0), Ok(Counts { requests: 1, hiding: 1, left: 1 }));
    }

    #[test]
    fn nothing_is_asked_for_until_it_is_on_and_a_failure_leaves_the_old_list() {
        let profile = Profile::ephemeral();
        let filters = Filters::of(&profile);
        filters.change(&profile, "filter-list-0", "on").unwrap().unwrap();
        filters.round(&profile, |_, _| panic!("asked"));
        filters.change(&profile, "blocker", "on").unwrap().unwrap();
        let blocker = Blocker::of(&profile);
        blocker.begin();
        filters.round(&profile, |url, _| {
            assert_eq!(url.as_str(), ONE);
            said(200, None, "||ads.test^\n##.ad")
        });
        assert_eq!(blocker.counts(), Some(Counts { requests: 1, hiding: 1, left: 0 }));
        // It is fresh.
        filters.round(&profile, |_, _| panic!("asked"));
        filters.change(&profile, "filter-look", "now").unwrap().unwrap();
        filters.round(&profile, |_, _| Err("gone".into()));
        assert_eq!(blocker.counts().unwrap().requests, 1);
        assert!(filters.section().contains("The last try failed: gone"));
        // Not at once again.
        filters.round(&profile, |_, _| panic!("asked"));
        assert!(filters.add_file(&profile, "own.txt", "||b.test^\n||c.test^".into()).starts_with("2 rules"));
        filters.round(&profile, |_, _| panic!("asked"));
        assert_eq!(blocker.counts().unwrap().requests, 3);
        filters.change(&profile, "filter-list-0", "off").unwrap().unwrap();
        filters.round(&profile, |_, _| panic!("asked"));
        assert_eq!(blocker.counts().unwrap().requests, 2);
        filters.change(&profile, "blocker", "off").unwrap().unwrap();
        filters.round(&profile, |_, _| panic!("asked"));
        assert!(!blocker.is_on() && blocker.counts().is_none());
        assert!(filters.change(&profile, "search", "x").is_none() && filters.change(&profile, "filter-add", "http://x.test/").unwrap().is_err());
    }

    #[test]
    fn nothing_more_is_asked_for_once_it_is_off() {
        let profile = Profile::ephemeral();
        let filters = Filters::of(&profile);
        for (key, value) in [("filter-list-0", "on"), ("filter-list-1", "on"), ("filter-list-2", "on"), ("blocker", "on")] {
            filters.change(&profile, key, value).unwrap().unwrap();
        }
        let asked = std::cell::RefCell::new(Vec::new());
        // Turned off during the first one, which leads elsewhere.
        let cancel = filters.may_ask().unwrap();
        filters.round(&profile, |url, _| {
            asked.borrow_mut().push(url.to_string());
            filters.change(&profile, "blocker", "off").unwrap().unwrap();
            said(302, Some("https://other.test/list"), "")
        });
        assert_eq!(asked.take(), [ONE]);
        assert!(cancel.is_cancelled() && filters.may_ask().is_err());
        // One that has come all the same is not kept, and has not failed either.
        filters.change(&profile, "blocker", "on").unwrap().unwrap();
        filters.round(&profile, |url, _| {
            asked.borrow_mut().push(url.to_string());
            filters.change(&profile, "blocker", "off").unwrap().unwrap();
            said(200, None, "||ads.test^")
        });
        assert_eq!(asked.take(), [ONE]);
        assert!(filters.lock().lists.iter().all(|l| l.tried == 0 && l.used == 0 && l.why.is_empty()));
        // Nor is one that was taken out before it was its turn.
        filters.change(&profile, "blocker", "on").unwrap().unwrap();
        filters.round(&profile, |url, _| {
            asked.borrow_mut().push(url.to_string());
            filters.change(&profile, "filter-list-1", "off").unwrap().unwrap();
            said(200, None, "||ads.test^")
        });
        assert_eq!(asked.take(), [ONE, KNOWN[2].1]);
    }

    #[test]
    fn the_first_window_that_looks_looks_for_all() {
        let profile = Profile::ephemeral();
        let (one, other) = (Filters::of(&profile), Filters::of(&profile));
        assert!(Arc::ptr_eq(&one, &other));
        let now = now();
        one.change(&profile, "filter-list-0", "on").unwrap().unwrap();
        assert!(!one.is_time(now), "it is off");
        one.change(&profile, "blocker", "on").unwrap().unwrap();
        assert!(other.is_time(now) && !one.is_time(now) && !other.is_time(now + LOOK - 1));
        assert!(one.is_time(now + LOOK));
        one.lock().busy = true;
        assert!(!other.is_time(now + 2 * LOOK), "a thread is at work");
    }

    #[test]
    fn sites_are_left_alone() {
        let profile = Profile::ephemeral();
        let filters = Filters::of(&profile);
        filters.switch_site(&profile, "https://www.a.test/x");
        assert!(Blocker::of(&profile).is_off_for("http://a.test/") && filters.section().contains("Off for a.test"));
        filters.switch_site(&profile, "https://a.test/");
        assert!(!Blocker::of(&profile).is_off_for("http://a.test/"));
        filters.switch_site(&profile, "about:settings");
        assert!(filters.lock().off.is_empty());
    }
}
