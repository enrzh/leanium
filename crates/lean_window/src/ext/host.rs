//! What extensions ask for and hear, apart from any window: their storage, the messages between
//! their pages and scripts, the page in the background that sleeps, alarms, entries of the menu.
//!
//! Everything that comes in is JSON that a page process has sent, see `world.js`, so each word
//! is weighed: whether the extension is in this page at all, whether it is one of its own pages
//! (the others can only store, send messages and hear them), and whether it was allowed what it
//! asks for. What is to be done comes out as [`Order`]s for the windows.

use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::sync::Arc;
use std::time::{Duration, Instant};

use super::installed::{owner, Extension, BACKGROUND};
use super::json::Json;
use super::manifest::{file_name, ContentScript};
use super::pattern::{fits, Pattern};

/// A document of a window: the number that the events of its page have, and that of the frame
/// above it, see [`at`]. The page itself is just its number.
pub type PageId = u64;

/// The page in the background ends when nothing has happened in it for so long.
const IDLE: Duration = Duration::from_secs(30);
/// It has to be ready by then.
const BEGINS: Duration = Duration::from_secs(30);
/// What was stored is written after this.
const WRITES: Duration = Duration::from_secs(2);
/// Shortest time of an alarm.
const LEAST_ALARM: Duration = Duration::from_secs(30);
/// Bytes that an extension may store in an area, and with `unlimitedStorage`.
const MAX_AREA: (usize, usize) = (10 << 20, 64 << 20);
/// Values that an extension may store in an area, so that they can be read again. A set of
/// numbers is as good as one text for this, but not for memory.
const MAX_KEPT: usize = 1_000_000;
/// Longest text that goes to a page: `lean_ipc::act::MAX_PASTE`.
const MAX_TEXT: usize = 1 << 20;
/// Most messages that wait for a page to be ready, answers, ports, alarms and entries.
const MOST: usize = 500;

/// What a window has to do.
#[derive(Clone, Debug, PartialEq)]
pub enum Order {
    /// This is for a page.
    Send(PageId, String),
    /// Main-document injection, bound to the displayed page and its approved address.
    Inject(PageId, String, u64, String),
    /// The page in the background of an extension is to begin at this address.
    Start(String, String),
    /// The same for the document out of sight, see [`Host::begun_beside`].
    StartBeside(String, String),
    /// It ends.
    End(PageId),
    /// From now on requests are refused by the rules in these files of an extension, and by these
    /// that it has brought itself.
    Rules { extension: String, files: Vec<String>, rules: Vec<Json> },
    /// The user is to read this; it takes the place of one with the same name.
    Notice(Notice),
    /// A new tab. The number is for [`Host::opened`].
    Open { url: String, front: bool, ask: u64 },
    /// A tab goes to this address.
    Go(u64, String),
    /// It comes to the front.
    Front(u64),
    /// It is closed.
    Close(u64),
    /// The page of a button opens below that, over the tab that the user is at.
    Popup { extension: String, url: String, tab: u64 },
    /// A page opens beside the tabs of a window; with a tab, as long as that is in front.
    Panel { extension: String, url: String, window: u64, tab: Option<u64> },
    /// Such a page closes.
    Dismiss(PageId),
    /// A picture of the page in front, for [`Host::captured`].
    Capture(Snap),
    /// It is loaded anew.
    Reload(u64),
    /// Pages that come get these scripts of an extension, besides those of its manifest.
    Scripts(String, Vec<ContentScript>),
    /// The user is asked on this page whether an extension may have these rights, too. The number
    /// is for [`Host::answered`].
    Ask { page: PageId, extension: String, wants: Vec<String>, ask: u64 },
    /// Save the removal of these optional rights before replying to the caller.
    Give(String, Vec<String>, u64),
}

/// A tab as extensions see it.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Tab {
    /// Its number.
    pub id: u64,
    /// Its window.
    pub window: u64,
    /// The page that is shown, and the one that is loading.
    pub pages: [PageId; 2],
    /// Its address.
    pub url: String,
    /// Its title.
    pub title: String,
    /// It is in front in its window.
    pub active: bool,
    /// It is loading.
    pub loading: bool,
    /// It is pinned.
    pub pinned: bool,
}

/// An entry of the context menu.
#[derive(Clone, Debug, PartialEq)]
pub struct Item {
    /// Whose it is.
    pub extension: String,
    /// Its name there; `None` for the button of the extension.
    pub id: Option<String>,
    /// What the user reads.
    pub label: String,
}

/// What the menu was opened on.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Under {
    /// A link.
    pub link: Option<String>,
    /// A picture.
    pub image: Option<String>,
    /// The selected text.
    pub selected: String,
    /// Whether it is a field.
    pub field: bool,
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
enum Back {
    #[default]
    None,
    /// It was asked for.
    Asked(Instant),
    /// It has begun.
    Starting(PageId, Instant),
    /// It has run its script; and when something has happened there last.
    Awake(PageId, Instant),
}

struct Entry {
    id: String,
    title: String,
    parent: Option<String>,
    contexts: Vec<String>,
    patterns: Vec<Pattern>,
    usable: bool,
}

struct Alarm {
    name: String,
    at: Instant,
    /// The same in milliseconds since 1970, for script.
    ms: f64,
    every: Option<Duration>,
}

type Area = BTreeMap<String, (Json, usize, usize)>;

#[derive(Default)]
struct State {
    /// `local`, `sync` and `session`.
    areas: [Area; 3],
    /// Whether scripts in pages have the area, if the extension has said so.
    open: [Option<bool>; 3],
    unwritten: Option<Instant>,
    /// What there was could not be read, and is still where the next is written to.
    is_damaged: bool,
    back: Back,
    /// What the page in the background listens to, also while it sleeps.
    heeds: BTreeSet<String>,
    /// It is told of this as soon as it is ready.
    waits: Vec<String>,
    alarms: Vec<Alarm>,
    entries: Vec<Entry>,
    /// Scripts for pages that it has added while it runs, as it has described them.
    added: Vec<(String, Json, ContentScript)>,
    /// The page of the button, if script has chosen another one.
    popup: Option<String>,
    title: Option<String>,
    badge: String,
    /// What the button says and has on it for single tabs, until they are on another page.
    of_tabs: Vec<(u64, String, Option<String>, Option<String>)>,
    /// Tabs where the user has used it, and the address there: `activeTab`.
    lent: Vec<(u64, String)>,
    /// The picture of the button, if script has chosen another one.
    icon: Option<String>,
    panels: Panels,
    beside: Beside,
    rules: Rules,
    /// Its notifications that the user has not closed yet, the oldest first.
    notices: Vec<Notice>,
    /// The blocker has some of it.
    has_rules: bool,
    /// Seconds after which the user is away, and what was last said of that.
    away: Option<f64>,
    presence: &'static str,
    /// When it has had a picture of a page last.
    snapped: Option<Instant>,
}

struct Asked {
    deadline: Option<Instant>,
    extension: String,
    /// Who waits, and the number there. `None` if nobody does.
    from: Option<(PageId, f64)>,
    /// Who has not said anything yet.
    left: Vec<PageId>,
    /// The answers are those of a script that was put into documents,
    is_script: bool,
    /// and these are there.
    results: Vec<Json>,
}

struct Port {
    extension: String,
    from: PageId,
    to: Vec<PageId>,
}

const AREAS: [&str; 3] = ["local", "sync", "session"];

fn object(all: Vec<(&str, Json)>) -> Json {
    Json::Object(all.into_iter().map(|(n, v)| (n.to_owned(), v)).collect())
}

fn text(t: &str) -> Json {
    Json::Text(t.to_owned())
}

fn event(extension: &str, name: &str, args: Vec<Json>, n: Option<u64>) -> String {
    let mut all = vec![("do", text("event")), ("x", text(extension)), ("name", text(name)), ("args", Json::List(args))];
    all.extend(n.map(|n| ("n", Json::Number(n as f64))));
    object(all).write()
}

/// What comes of a call.
enum Came {
    Now(Json),
    Later,
}

type Called = Result<Came, String>;

/// See the module.
#[derive(Default)]
pub struct Host {
    extensions: Vec<Arc<Extension>>,
    states: BTreeMap<String, State>,
    /// Worlds by document and extension, including those with no listeners yet.
    heeds: BTreeMap<(PageId, String), BTreeSet<String>>,
    tabs: Vec<Tab>,
    /// Their pages that are in none.
    panes: Vec<Pane>,
    /// Documents in frames that have something of an extension.
    frames: BTreeMap<PageId, Framed>,
    /// The tab in front of each window that shows no page of an extension.
    fronts: BTreeMap<u64, u64>,
    /// The window that was used last.
    window: u64,
    asked: BTreeMap<u64, Asked>,
    /// The user is asked for these rights: the number of the question.
    asking: Option<(u64, Vec<String>)>,
    ports: BTreeMap<String, Port>,
    /// Tabs that extensions take for windows, questions that wait for one, and the window in front.
    popups: BTreeSet<u64>,
    making: BTreeSet<u64>,
    focus: Option<f64>,
    /// How many seconds the user has done nothing, and whether the screen is locked.
    pub sense: Option<fn() -> (f64, bool)>,
    /// When that was asked last to tell of it.
    looked: Option<Instant>,
    last: u64,
    orders: VecDeque<Order>,
    /// Servers that want a name and a password.
    logins: Logins,
    private: bool,
}

impl Host {
    /// One for private windows or for the others.
    pub fn new(private: bool) -> Host {
        Host { private, ..Host::default() }
    }

    /// Whether there is anything to do at all.
    pub fn is_idle(&self) -> bool {
        self.extensions.is_empty() && self.orders.is_empty()
    }

    /// These extensions are on. `stored` has what one has kept.
    pub fn set_extensions(&mut self, all: Vec<Arc<Extension>>, now: Instant, mut stored: impl FnMut(&str) -> Option<String>) {
        for gone in self.extensions.iter().filter(|e| !all.iter().any(|a| a.id == e.id)) {
            let Some(state) = self.states.remove(&gone.id) else { continue };
            self.orders.extend(state.beside.page().map(Order::End));
            if state.has_rules {
                self.orders.push_back(Order::Rules { extension: gone.id.clone(), files: Vec::new(), rules: Vec::new() });
            }
            if let Back::Starting(page, _) | Back::Awake(page, _) = state.back {
                self.orders.push_back(Order::End(page));
            }
            self.heeds.retain(|(_, x), _| *x != gone.id);
            self.ports.retain(|_, p| p.extension != gone.id);
            self.orders.retain(|o| !matches!(o, Order::Scripts(id, _) if id == &gone.id));
            self.asked.retain(|_, a| a.extension != gone.id);
        }
        let before = std::mem::replace(&mut self.extensions, all);
        for e in self.extensions.clone() {
            if let Some(old) = before.iter().find(|b| b.id == e.id && b.granted != e.granted) {
                self.tell_rights(old, &e, now);
                self.tell_rules(&e);
            } else if before.iter().any(|b| b.id == e.id && b.sites != e.sites) {
                self.tell_rules(&e);
            }
            if self.states.contains_key(&e.id) {
                continue;
            }
            let mut state = State::default();
            let kept = stored(&e.id);
            // What is there and cannot be read is not written over.
            let is_new = kept.is_none();
            let kept = kept.and_then(|t| Json::parse_own(&t, 3 * MAX_KEPT));
            state.is_damaged = !is_new && kept.is_none();
            for (area, name) in state.areas.iter_mut().zip(AREAS).take(2) {
                for (key, value) in kept.iter().filter_map(|k| k.get(name)).flat_map(Json::members) {
                    area.insert(key.clone(), (value.clone(), key.len() + value.write().len(), value.count()));
                }
            }
            state.rules = Rules::read(kept.as_ref().and_then(|k| k.get("rules")));
            state.unwritten = is_new.then(|| now + WRITES);
            self.states.insert(e.id.clone(), state);
            self.tell_rules(&e);
            if let Some(scripts) = kept.as_ref().and_then(|k| k.get("scripts")) {
                self.restore_scripts(&e, scripts);
            }
            self.tell_added(&e);
            // It runs once, so that it is known what it listens to.
            self.tell_back(&e, event(&e.id, "runtime.onStartup", Vec::new(), None), now);
            if is_new {
                let why = object(vec![("reason", text("install"))]);
                self.tell_back(&e, event(&e.id, "runtime.onInstalled", vec![why], None), now);
            }
        }
    }

    /// What there is to do, for whoever `takes` it.
    #[cfg(test)]
    fn take_orders(&mut self, takes: impl Fn(&Order) -> bool) -> Vec<Order> {
        let (own, others) = std::mem::take(&mut self.orders).into_iter().partition(takes);
        self.orders = others;
        let own: VecDeque<Order> = own;
        own.into()
    }

    /// Whether something waits to be done.
    pub fn has_orders(&self) -> bool {
        !self.orders.is_empty()
    }

    /// What this window has to do: what is about its own tabs or about none, and what was for a
    /// window that is not there any more.
    pub fn orders_for(&mut self, window: u64, is_there: impl Fn(u64) -> bool) -> Vec<Order> {
        let all = std::mem::take(&mut self.orders);
        let (own, others): (VecDeque<Order>, _) = all.into_iter().partition(|o| self.window_of(o).is_none_or(|w| w == window || !is_there(w)));
        self.orders = others;
        own.into()
    }

    /// The window of a page or a tab, or the one that was used last.
    pub fn window_of(&self, order: &Order) -> Option<u64> {
        let find = |f: &dyn Fn(&Tab) -> bool| self.tabs.iter().find(|t| f(t)).map(|t| t.window);
        match order {
            Order::Send(page, _) | Order::Inject(page, ..) | Order::Ask { page, .. } => find(&|t| t.pages.contains(&top(*page))).or_else(|| self.pane(*page).map(|p| p.window)),
            Order::Dismiss(page) => self.pane(*page).map(|p| p.window),
            Order::Popup { tab, .. } => find(&|t| t.id == *tab),
            Order::Panel { window, .. } => Some(*window),
            Order::Capture(snap) => Some(snap.window),
            Order::Go(tab, _) | Order::Front(tab) | Order::Close(tab) | Order::Reload(tab) => find(&|t| t.id == *tab),
            Order::Open { .. } | Order::Notice(_) => Some(self.window),
            Order::Start(..) | Order::End(_) | Order::Scripts(..) | Order::Give(..) | Order::StartBeside(..) | Order::Rules { .. } => None,
        }
    }

    /// Whether this page is one in the background.
    pub fn is_back(&self, page: PageId) -> bool {
        self.states.values().any(|s| matches!(s.back, Back::Starting(p, _) | Back::Awake(p, _) if p == page))
    }

    // ----- pages -----

    /// The page in the background has begun.
    pub fn started(&mut self, extension: &str, page: PageId, now: Instant) {
        if let Some(s) = self.states.get_mut(extension) {
            s.back = Back::Starting(page, now);
        }
    }

    /// A page is gone, with all that is in it.
    pub fn gone(&mut self, page: PageId) {
        self.frames_of(page).into_iter().for_each(|f| self.gone_alone(f));
        self.gone_alone(page);
    }

    fn gone_alone(&mut self, page: PageId) {
        self.frames.remove(&page);
        for s in self.states.values_mut() {
            if matches!(s.back, Back::Starting(p, _) | Back::Awake(p, _) if p == page) {
                s.back = Back::None;
                s.waits.clear();
            }
        }
        if let Some(id) = self.states.iter().find(|(_, s)| s.beside.page() == Some(page)).map(|(id, _)| id.clone()) {
            // The number is of nobody now.
            let was = self.states.get_mut(&id).map(|s| std::mem::take(&mut s.beside));
            if let Some(Beside::Starting(_, n, ..)) = was {
                if let Some(Asked { from: Some(from), .. }) = self.asked.remove(&n) {
                    self.reply(&id, from, Err("the document could not be loaded".into()));
                }
            }
        }
        self.heeds.retain(|(p, _), _| *p != page);
        let ports: Vec<String> = self.ports.iter().filter(|(_, p)| p.from == page || p.to.contains(&page)).map(|(id, _)| id.clone()).collect();
        for id in ports {
            self.close_port(&id, page);
        }
        let open: Vec<u64> = self.asked.iter().filter(|(_, a)| a.left.contains(&page)).map(|(n, _)| *n).collect();
        for n in open {
            self.no_answer(n, page);
        }
        self.asked.retain(|_, a| a.from.is_none_or(|f| f.0 != page));
    }

    /// These are the tabs of a window, which is the one that is used or not.
    pub fn set_tabs(&mut self, window: u64, used: bool, tabs: Vec<Tab>, now: Instant) {
        if used {
            self.window = window;
        }
        let before: Vec<Tab> = self.tabs.iter().filter(|t| t.window == window).cloned().collect();
        if before == tabs {
            return;
        }
        let gone: Vec<PageId> = before.iter().flat_map(|t| t.pages).filter(|p| *p != 0 && !tabs.iter().any(|t| t.pages.contains(p))).collect();
        let windows = self.windows_before();
        self.tabs.retain(|t| t.window != window);
        self.tabs.extend(tabs.iter().cloned());
        if let Some(front) = tabs.iter().find(|t| t.active && owner(&t.url).is_none()) {
            self.fronts.insert(window, front.id);
        }
        self.fronts.retain(|_, id| self.tabs.iter().any(|t| t.id == *id));
        gone.into_iter().for_each(|p| self.gone(p));
        for s in self.states.values_mut() {
            // So is what the button says of a tab.
            s.of_tabs.retain(|(id, url, ..)| self.tabs.iter().any(|t| t.id == *id && t.url == *url));
            // It is lent for this page only.
            s.lent.retain(|(id, url)| self.tabs.iter().any(|t| t.id == *id && same_site(&t.url, url)));
        }
        let number = |id: u64| Json::Number(id as f64);
        for t in &tabs {
            let old = before.iter().find(|b| b.id == t.id);
            if old.is_none() {
                self.tell_tabs("tabs.onCreated", now, |h, e| Some(vec![h.tab_for(e, t)]));
            }
            let mut change = Vec::new();
            if old.is_none_or(|o| o.loading != t.loading || o.url != t.url) {
                change.push(("status", text(if t.loading { "loading" } else { "complete" })));
            }
            if old.is_some() && !change.is_empty() || old.is_some_and(|o| o.title != t.title) {
                self.tell_tabs("tabs.onUpdated", now, |h, e| {
                    let mut change = change.clone();
                    if h.sees(e, t) {
                        if old.is_some_and(|o| o.url != t.url) {
                            change.push(("url", text(&t.url)));
                        }
                        if old.is_some_and(|o| o.title != t.title) {
                            change.push(("title", text(&t.title)));
                        }
                    }
                    (!change.is_empty()).then(|| vec![number(t.id), object(change), h.tab_for(e, t)])
                });
            }
            let page = t.pages.into_iter().find(|p| *p != 0).unwrap_or(0);
            if old.is_none_or(|o| o.url != t.url || !o.loading && t.loading) {
                self.tell_way(page, &["webNavigation.onBeforeNavigate", "webNavigation.onCommitted"], now, millis());
            }
            if !t.loading && old.is_none_or(|o| o.loading || o.url != t.url) {
                self.tell_way(page, &["webNavigation.onDOMContentLoaded", "webNavigation.onCompleted"], now, millis());
            }
            if t.active && old.is_none_or(|o| !o.active) {
                self.tell_tabs("tabs.onActivated", now, |h, _| Some(vec![object(vec![("tabId", number(t.id)), ("windowId", Json::Number(h.window_number(t)))])]));
            }
        }
        for b in before.iter().filter(|b| !tabs.iter().any(|t| t.id == b.id)) {
            let info = object(vec![("windowId", Json::Number(self.window_number(b))), ("isWindowClosing", Json::Bool(tabs.is_empty()))]);
            self.tell_tabs("tabs.onRemoved", now, |_, _| Some(vec![number(b.id), info.clone()]));
        }
        self.tell_windows(&windows, now);
    }

    fn tell_tabs(&mut self, name: &str, now: Instant, args: impl Fn(&Host, &Extension) -> Option<Vec<Json>>) {
        for e in self.extensions.clone() {
            if let Some(args) = args(self, &e) {
                self.tell(&e, name, args, false, now);
            }
        }
    }

    /// Whether the user has used the extension on the page in this tab.
    fn is_lent(&self, e: &Extension, tab: &Tab) -> bool {
        e.has("activeTab") && e.is_let_to(&tab.url) && self.states.get(&e.id).is_some_and(|s| s.lent.iter().any(|l| l.0 == tab.id))
    }

    /// Whether it may know what is in the tab.
    fn sees(&self, e: &Extension, tab: &Tab) -> bool {
        owner(&tab.url) == Some(&e.id) || e.has("tabs") && e.is_let_to(&tab.url) || e.may_see(&tab.url) || self.is_lent(e, tab)
    }

    fn is_front(&self, tab: &Tab) -> bool {
        self.popups.contains(&tab.id) || self.fronts.get(&tab.window) == Some(&tab.id)
    }

    fn tab_for(&self, e: &Extension, tab: &Tab) -> Json {
        let index = self.tabs.iter().filter(|t| t.window == tab.window).position(|t| t.id == tab.id).unwrap_or(0);
        let front = Json::Bool(self.is_front(tab));
        let mut all = vec![
            ("id", Json::Number(tab.id as f64)),
            ("index", Json::Number(index as f64)),
            ("windowId", Json::Number(self.window_number(tab))),
            ("active", front.clone()),
            ("highlighted", front),
            ("pinned", Json::Bool(tab.pinned)),
            ("incognito", Json::Bool(self.private)),
            ("status", text(if tab.loading { "loading" } else { "complete" })),
        ];
        if self.sees(e, tab) {
            all.push(("url", text(&tab.url)));
            all.push(("title", text(&tab.title)));
        }
        object(all)
    }

    // ----- to the pages -----

    fn send(&mut self, page: PageId, words: String) {
        if words.len() <= MAX_TEXT && self.orders.len() < 10 * MOST {
            self.orders.push_back(Order::Send(page, words));
        }
    }

    /// To the page in the background, which is begun for that if it is not there.
    fn tell_back(&mut self, e: &Extension, words: String, now: Instant) {
        if e.manifest.background.is_none() || words.len() > MAX_TEXT {
            return;
        }
        let Some(s) = self.states.get_mut(&e.id) else { return };
        match &mut s.back {
            Back::Awake(page, used) => {
                *used = now;
                let page = *page;
                return self.send(page, words);
            }
            Back::None => {
                s.back = Back::Asked(now);
                self.orders.push_back(Order::Start(e.id.clone(), e.address(BACKGROUND)));
            }
            Back::Asked(_) | Back::Starting(..) => {}
        }
        if s.waits.len() < MOST {
            s.waits.push(words);
        }
    }

    /// The pages of windows where the extension listens to this: all, or only its own.
    fn listeners(&self, extension: &str, name: &str, own: bool) -> Vec<PageId> {
        let of = self.heeds.iter().filter(|((p, x), names)| x == extension && names.contains(name) && !self.is_back(*p));
        of.map(|((p, _), _)| *p).filter(|p| !own || self.is_own(extension, *p)).collect()
    }

    fn is_own(&self, extension: &str, page: PageId) -> bool {
        if self.is_beside(extension, page) || self.panes.iter().any(|p| p.page == page && p.extension == extension) {
            return true;
        }
        match self.frames.get(&page) {
            Some(frame) => owner(&frame.url) == Some(extension),
            None => frame_of(page) == 0 && self.tabs.iter().any(|t| t.pages.contains(&page) && owner(&t.url) == Some(extension)),
        }
    }

    fn back_heeds(&self, extension: &str, name: &str) -> bool {
        self.states.get(extension).is_some_and(|s| s.heeds.contains(name) || matches!(s.back, Back::Asked(_) | Back::Starting(..)))
    }

    /// Something has happened.
    fn tell(&mut self, e: &Extension, name: &str, args: Vec<Json>, all: bool, now: Instant) {
        let pages = self.listeners(&e.id, name, !all);
        let back = self.back_heeds(&e.id, name);
        if pages.is_empty() && !back {
            return;
        }
        let words = event(&e.id, name, args, None);
        for page in pages {
            self.send(page, words.clone());
        }
        if back {
            self.tell_back(e, words, now);
        }
    }

    fn reply(&mut self, extension: &str, to: (PageId, f64), came: Result<Json, String>) {
        let (what, value) = match came {
            Ok(value) => ("value", value),
            Err(why) => ("error", Json::Text(why)),
        };
        let words = object(vec![("do", text("result")), ("x", text(extension)), ("n", Json::Number(to.1)), (what, value)]).write();
        if words.len() > MAX_TEXT {
            return self.reply(extension, to, Err("the answer is too long".into()));
        }
        self.send(to.0, words);
    }

    // ----- from the pages -----

    /// Takes the words of a page at this address. `ms` is the time since 1970.
    pub fn hear(&mut self, page: PageId, url: &str, words: &str, now: Instant, ms: f64) {
        let Some(m) = Json::parse(words) else { return };
        let Some(e) = m.get("x").and_then(Json::text).and_then(|x| self.extensions.iter().find(|e| e.id == x)).cloned() else { return };
        let own = owner(url) == Some(&e.id);
        if own && e.is_boxed(url) {
            return;
        }
        let tab = self.tabs.iter().find(|t| t.pages.contains(&top(page))).cloned();
        // It is in this page only if it was let in.
        let lent = |t: &Tab| self.is_lent(&e, t) && same_site(url, &t.url);
        let place = if frame_of(page) == 0 { super::manifest::Place::Page } else { super::manifest::Place::Frame };
        if !own && !e.is_at(url, place) && !tab.as_ref().is_some_and(lent) {
            return;
        }
        let is_back = self.is_back(page);
        if is_back {
            if let Some(Back::Awake(_, used)) = self.states.get_mut(&e.id).map(|s| &mut s.back) {
                *used = now;
            }
        }
        let name = m.get("name").and_then(Json::text).unwrap_or_default();
        let n = m.get("n").and_then(Json::number);
        match m.get("do").and_then(Json::text).unwrap_or_default() {
            "world" if !own => {
                // Even a world without listeners is ready for injection.
                self.heeds.entry((page, e.id.clone())).or_default();
            }
            "ready" if is_back => {
                let Some(s) = self.states.get_mut(&e.id) else { return };
                s.back = Back::Awake(page, now);
                for words in std::mem::take(&mut s.waits) {
                    self.send(page, words);
                }
            }
            "ready" => self.beside_ready_if(&e.id, page),
            "login" if own => {
                if let Some(n) = n.filter(|n| *n >= 0.0) {
                    self.login_said(&e.id, n as u64, m.get("value"), now);
                }
            }
            "listen" if name.len() <= 100 => {
                let known = if is_back {
                    self.states.get_mut(&e.id).map(|s| &mut s.heeds)
                } else {
                    Some(self.heeds.entry((page, e.id.clone())).or_default())
                };
                if let Some(known) = known.filter(|k| k.len() < 100) {
                    known.insert(name.to_owned());
                }
            }
            "call" => {
                let Some(n) = n else { return };
                let args = m.get("args").map(Json::items).unwrap_or_default();
                match self.call(&e, (page, n), (own, url), tab.as_ref(), name, args, now, ms) {
                    Ok(Came::Now(value)) => self.reply(&e.id, (page, n), Ok(value)),
                    Ok(Came::Later) => {}
                    Err(why) => self.reply(&e.id, (page, n), Err(why)),
                }
            }
            "answer" | "none" => {
                let Some(n) = n.filter(|n| *n >= 0.0).map(|n| n as u64) else { return };
                if !self.asked.get(&n).is_some_and(|a| a.extension == e.id && a.left.contains(&page)) {
                    return;
                }
                if m.get("do").and_then(Json::text) == Some("none") {
                    return self.no_answer(n, page);
                }
                let came = match m.get("error").and_then(Json::text) {
                    Some(why) => Err(why.to_owned()),
                    None => Ok(m.get("value").cloned().unwrap_or(Json::Null)),
                };
                if self.asked.get(&n).is_some_and(|a| a.is_script) {
                    return self.script_ends(n, page, came);
                }
                let Some(asked) = self.asked.remove(&n) else { return };
                if let Some(from) = asked.from {
                    self.reply(&e.id, from, came);
                }
            }
            "connect" => self.connect(&e, page, own, url, tab.as_ref(), &m, now),
            "post" => {
                let id = m.get("port").and_then(Json::text).unwrap_or_default();
                let Some(port) = self.ports.get(id).filter(|p| p.extension == e.id) else { return };
                let to = if port.from == page { port.to.clone() } else if port.to.contains(&page) { vec![port.from] } else { return };
                let value = m.get("value").cloned().unwrap_or(Json::Null);
                let words = object(vec![("do", text("post")), ("x", text(&e.id)), ("port", text(id)), ("value", value)]).write();
                for page in to {
                    if page == 0 || self.is_back(page) {
                        self.tell_back(&e, words.clone(), now);
                    } else {
                        self.send(page, words.clone());
                    }
                }
            }
            "close" => {
                let id = m.get("port").and_then(Json::text).unwrap_or_default().to_owned();
                if self.ports.get(&id).is_some_and(|p| p.extension == e.id && (p.from == page || p.to.contains(&page))) {
                    self.close_port(&id, page);
                }
            }
            _ => {}
        }
    }

    /// One side is gone. The port is open as long as anybody is on the other one.
    fn close_port(&mut self, id: &str, page: PageId) {
        let Some(mut port) = self.ports.remove(id) else { return };
        port.to.retain(|p| *p != page);
        if port.from != page && !port.to.is_empty() {
            self.ports.insert(id.to_owned(), port);
            return;
        }
        let words = object(vec![("do", text("close")), ("x", text(&port.extension)), ("port", text(id))]).write();
        let others = if port.from == page { port.to } else { vec![port.from] };
        for other in others {
            if other == 0 || self.is_back(other) {
                if let Some(e) = self.extensions.iter().find(|e| e.id == port.extension).cloned() {
                    self.tell_back(&e, words.clone(), Instant::now());
                }
            } else {
                self.send(other, words.clone());
            }
        }
    }

    fn no_answer(&mut self, n: u64, page: PageId) {
        let Some(asked) = self.asked.get_mut(&n) else { return };
        if asked.is_script {
            return self.script_ends(n, page, Err("the page is gone".into()));
        }
        asked.left.retain(|p| *p != page);
        if !asked.left.is_empty() {
            return;
        }
        let Some(asked) = self.asked.remove(&n) else { return };
        if let Some(from) = asked.from {
            self.reply(&asked.extension, from, Ok(Json::Null));
        }
    }

    /// Who speaks, for the listener.
    fn sender(&self, e: &Extension, page: PageId, url: &str, tab: Option<&Tab>) -> Json {
        let mut all = vec![("id", text(&e.id)), ("url", text(url))];
        // The one in the background is in no tab, and so has no frames.
        all.extend(tab.map(|_| ("frameId", Json::Number(f64::from(frame_of(page))))));
        let origin = url.match_indices('/').nth(2).map_or(url, |(at, _)| &url[..at]);
        all.push(("origin", text(origin)));
        all.extend(tab.map(|t| ("tab", self.tab_for(e, t))));
        object(all)
    }

    /// The page in the background, if it listens or may do so once it has begun.
    fn back_for(&self, e: &Extension, name: &str) -> Option<Option<PageId>> {
        if e.manifest.background.is_none() || !self.back_heeds(&e.id, name) {
            return None;
        }
        Some(match self.states.get(&e.id)?.back {
            Back::Starting(p, _) | Back::Awake(p, _) => Some(p),
            _ => None,
        })
    }

    #[allow(clippy::too_many_arguments)]
    fn connect(&mut self, e: &Extension, page: PageId, own: bool, url: &str, tab: Option<&Tab>, m: &Json, now: Instant) {
        let id = m.get("port").and_then(Json::text).unwrap_or_default().to_owned();
        if id.is_empty() || id.len() > 60 || self.ports.contains_key(&id) || self.ports.len() >= MOST {
            return;
        }
        let name = "runtime.onConnect";
        let mut to: Vec<PageId>;
        let mut back = None;
        if let Some(target) = m.get("tab") {
            let there = target.number().and_then(|n| self.tabs.iter().find(|t| t.id as f64 == n)).map(|t| t.pages).filter(|_| own);
            let frame = m.get("frame").and_then(Json::number);
            to = there.map(|pages| self.listeners(&e.id, name, false).into_iter().filter(|p| is_in(*p, pages, frame)).collect()).unwrap_or_default();
        } else {
            to = self.listeners(&e.id, name, true);
            back = self.back_for(e, name);
        }
        to.retain(|p| *p != page);
        back = back.filter(|b| *b != Some(page));
        let mut open = vec![("do", text("connect")), ("x", text(&e.id)), ("port", text(&id)), ("name", m.get("name").cloned().unwrap_or(text("")))];
        open.push(("sender", self.sender(e, page, url, tab)));
        let open = object(open).write();
        for page in &to {
            self.send(*page, open.clone());
        }
        if let Some(there) = back {
            self.tell_back(e, open, now);
            // Without a number yet it is entered when it has begun.
            to.push(there.unwrap_or(0));
        }
        if to.is_empty() {
            let words = object(vec![("do", text("close")), ("x", text(&e.id)), ("port", text(&id))]).write();
            return self.send(page, words);
        }
        self.ports.insert(id, Port { extension: e.id.clone(), from: page, to });
    }

    /// Puts the number of the page in the background where it was not known yet.
    pub fn begun(&mut self, extension: &str, page: PageId, now: Instant) {
        self.started(extension, page, now);
        let known = |all: &mut Vec<PageId>| all.iter_mut().filter(|p| **p == 0).for_each(|p| *p = page);
        self.ports.values_mut().filter(|p| p.extension == extension).for_each(|p| known(&mut p.to));
        self.asked.values_mut().filter(|a| a.extension == extension).for_each(|a| known(&mut a.left));
    }

    fn ask(&mut self, extension: &str, from: Option<(PageId, f64)>, left: Vec<PageId>, is_script: bool) -> Result<u64, String> {
        if self.asked.len() >= MOST {
            return Err("too many messages wait for an answer".into());
        }
        self.last = self.last.checked_add(1).ok_or("no more message numbers")?;
        self.asked.insert(self.last, Asked { deadline: None, extension: extension.to_owned(), from, left, is_script, results: Vec::new() });
        Ok(self.last)
    }

    fn message(&mut self, e: &Extension, from: (PageId, f64), sender: Json, to: Option<([PageId; 2], Option<f64>)>, value: Json, now: Instant) -> Called {
        let name = "runtime.onMessage";
        let mut pages = self.listeners(&e.id, name, to.is_none());
        pages.retain(|p| *p != from.0 && to.is_none_or(|(pages, frame)| is_in(*p, pages, frame)));
        let back = if to.is_none() { self.back_for(e, name).filter(|b| *b != Some(from.0)) } else { None };
        if pages.is_empty() && back.is_none() {
            return Err("Could not establish connection. Receiving end does not exist.".into());
        }
        let mut left = pages.clone();
        left.extend(back.map(|b| b.unwrap_or(0)));
        // Include the sender and request number before reserving a pending reply.
        let number = self.last.checked_add(1).ok_or("no more message numbers")?;
        let words = event(&e.id, name, vec![value, sender], Some(number));
        if words.len() > MAX_TEXT {
            return Err("the message is too long".into());
        }
        let full = back.is_some() && self.states.get(&e.id).is_none_or(|s| !matches!(s.back, Back::Awake(..)) && s.waits.len() >= MOST);
        if full || self.orders.len() + pages.len() + usize::from(back.is_some()) > 10 * MOST {
            return Err("too many messages are waiting".into());
        }
        let n = self.ask(&e.id, Some(from), left, false)?;
        if let Some(asked) = self.asked.get_mut(&n) {
            asked.deadline = Some(now + Duration::from_secs(60));
        }
        for page in pages {
            self.send(page, words.clone());
        }
        if back.is_some() {
            self.tell_back(e, words, now);
        }
        Ok(Came::Later)
    }

    #[allow(clippy::too_many_arguments)]
    fn call(&mut self, e: &Extension, from: (PageId, f64), (own, url): (bool, &str), tab: Option<&Tab>, name: &str, args: &[Json], now: Instant, ms: f64) -> Called {
        let arg = |i: usize| args.get(i).cloned().unwrap_or(Json::Null);
        if let Some((area, what)) = name.strip_prefix("storage.").and_then(|n| n.split_once('.')) {
            return self.storage(e, own, area, what, arg(0), now).map(Came::Now);
        }
        match name {
            "runtime.sendMessage" => {
                let sender = self.sender(e, from.0, url, tab);
                return self.message(e, from, sender, None, arg(0), now);
            }
            "runtime.nobody" => return Err("Could not establish connection. Receiving end does not exist.".into()),
            _ if !own => return Err(format!("{name} is not for scripts in pages")),
            _ => {}
        }
        let done = Ok(Came::Now(Json::Null));
        // The tab that is meant: that of the page itself for -1, and the one in front for none.
        let meant = |h: &Host, of: Option<&Json>| {
            let found = match of.and_then(Json::number) {
                Some(-1.0) => tab,
                Some(n) => h.tabs.iter().find(|t| t.id as f64 == n),
                None => h.front(),
            };
            found.cloned().ok_or_else(|| "No tab with that id.".to_owned())
        };
        match name {
            "runtime.openOptionsPage" => {
                let page = e.manifest.options.as_ref().ok_or("there is no page for options")?;
                self.orders.push_back(Order::Open { url: e.address(page), front: true, ask: 0 });
                done
            }
            // It begins anew with the next thing that happens.
            "runtime.reload" => {
                if let Some(Back::Awake(page, _)) = self.states.get(&e.id).map(|s| s.back) {
                    self.orders.push_back(Order::End(page));
                }
                done
            }
            "tabs.query" => Ok(Came::Now(Json::List(self.query(e, &arg(0)).iter().map(|t| self.tab_for(e, t)).collect()))),
            "tabs.get" => meant(self, args.first()).map(|t| Came::Now(self.tab_for(e, &t))),
            "tabs.getCurrent" => Ok(Came::Now(tab.map_or(Json::Null, |t| self.tab_for(e, t)))),
            "tabs.create" => {
                let info = arg(0);
                let to = info.get("url").and_then(Json::text).map_or_else(|| Ok("about:newtab".to_owned()), |u| self.way(e, u))?;
                if self.orders.len() > MOST {
                    return Err("too many tabs at once".into());
                }
                let ask = self.ask(&e.id, Some(from), Vec::new(), false)?;
                let front = info.get("active").is_none_or(Json::is_true);
                self.orders.push_back(Order::Open { url: to, front, ask });
                Ok(Came::Later)
            }
            "tabs.update" => {
                // The number may be left out.
                let (which, info) = if matches!(arg(0), Json::Object(_)) { (None, arg(0)) } else { (args.first(), arg(1)) };
                let t = meant(self, which)?;
                if let Some(to) = info.get("url").and_then(Json::text) {
                    let to = self.way(e, to)?;
                    self.orders.push_back(Order::Go(t.id, to));
                }
                if info.get("active").is_some_and(Json::is_true) || info.get("highlighted").is_some_and(Json::is_true) {
                    self.orders.push_back(Order::Front(t.id));
                }
                Ok(Came::Now(self.tab_for(e, &t)))
            }
            "tabs.remove" => {
                let which = arg(0);
                let all = if let Json::List(all) = &which { all.as_slice() } else { std::slice::from_ref(&which) };
                for one in all.iter().take(100) {
                    if let Some(p) = self.pane(from.0).filter(|_| one.number() == Some(-1.0)) {
                        let page = p.page;
                        self.orders.push_back(Order::Dismiss(page));
                        continue;
                    }
                    let t = meant(self, Some(one))?;
                    self.orders.push_back(Order::Close(t.id));
                }
                done
            }
            "tabs.reload" => {
                let t = meant(self, args.first())?;
                self.orders.push_back(Order::Reload(t.id));
                done
            }
            "tabs.captureVisibleTab" => self.capture(e, from, tab, args, now),
            "tabs.sendMessage" => {
                let t = meant(self, args.first())?;
                let sender = self.sender(e, from.0, url, tab);
                let frame = arg(2).get("frameId").and_then(Json::number);
                self.message(e, from, sender, Some((t.pages, frame)), arg(1), now)
            }
            "action.setIcon" => {
                let path = arg(0).get("path").and_then(panes::picture_of).ok_or("this is no file of the extension")?;
                if let Some(s) = self.states.get_mut(&e.id) {
                    s.icon = Some(path);
                }
                done
            }
            "action.setBadgeText" | "action.setTitle" | "action.setPopup" => {
                let info = arg(0);
                let of = |name: &str| info.get(name).and_then(Json::text).map(|t| t.chars().filter(|c| !c.is_control()).take(100).collect::<String>());
                // With a tab it is for that alone. A page below the button is the same for all.
                let tab = match info.get("tabId").filter(|t| name != "action.setPopup" && **t != Json::Null) {
                    Some(id) => Some(meant(self, Some(id))?),
                    None => None,
                };
                let Some(s) = self.states.get_mut(&e.id) else { return done };
                if let Some(tab) = tab {
                    let at = s.of_tabs.iter().position(|t| t.0 == tab.id).unwrap_or_else(|| {
                        s.of_tabs.push((tab.id, tab.url.clone(), None, None));
                        s.of_tabs.len() - 1
                    });
                    match name {
                        "action.setBadgeText" => s.of_tabs[at].2 = of("text").map(|t| t.chars().take(6).collect()),
                        _ => s.of_tabs[at].3 = of("title").filter(|t| !t.trim().is_empty()),
                    }
                    return done;
                }
                match name {
                    "action.setBadgeText" => s.badge = of("text").unwrap_or_default().chars().take(6).collect(),
                    "action.setTitle" => s.title = of("title").filter(|t| !t.trim().is_empty()),
                    // An empty one means that a click is heard.
                    _ => s.popup = of("popup").map(|p| file_name(p.strip_prefix(&e.address("")).unwrap_or(&p)).unwrap_or_default()),
                }
                done
            }
            "action.getBadgeText" | "action.getTitle" | "action.getPopup" => {
                let tab = arg(0).get("tabId").and_then(Json::number);
                Ok(Came::Now(Json::Text(match name {
                    "action.getBadgeText" => self.badge_of(&e.id, tab),
                    "action.getTitle" => self.title_of(e, tab),
                    _ => self.popup_of(e).map(|p| e.address(&p)).unwrap_or_default(),
                })))
            }
            // Only the user opens it.
            "action.openPopup" => Err("the popup opens with a click only".into()),
            "runtime.getContexts" => Ok(Came::Now(self.contexts(e, &arg(0)))),
            "commands.getAll" => {
                let told = |c: &crate::ext::commands::Command| object(vec![("name", text(&c.name)), ("description", text(&c.description)), ("shortcut", text(if c.keys.is_some() { &c.shortcut } else { "" }))]);
                Ok(Came::Now(Json::List(e.manifest.commands.iter().map(told).collect())))
            }
            _ if name.starts_with("windows.") => self.windows(e, from, tab, name, args),
            _ if name.starts_with("sidePanel.") && e.has("sidePanel") => self.panel(e, from.0, tab, name, &arg(0)),
            _ if name.starts_with("offscreen.") && e.has("offscreen") => self.offscreen(e, from, name, &arg(0), now),
            _ if name.starts_with("notifications.") && e.has("notifications") => self.notices(e, name, &arg(0), &arg(1), now),
            _ if name.starts_with("declarativeNetRequest.") && e.has("declarativeNetRequest") => self.net_rules(e, name, &arg(0), now),
            _ if name.starts_with("idle.") && e.has("idle") => self.idle(e, name, &arg(0)),
            _ if name.starts_with("permissions.") => self.rights(e, from, tab, name, &arg(0)),
            _ if name.starts_with("scripting.") && e.has("scripting") => self.scripting(e, from, name, &arg(0), now),
            _ if name.starts_with("webNavigation.") && e.has("webNavigation") => self.ways(e, name, &arg(0)).map(Came::Now),
            _ if name.starts_with("alarms.") && e.has("alarms") => self.alarm(e, name, &arg(0), &arg(1), now, ms).map(Came::Now),
            _ if name.starts_with("contextMenus.") && e.has("contextMenus") => self.change_menu(e, name, &arg(0), &arg(1)).map(|()| Came::Now(Json::Null)),
            _ => Err(format!("{name} is not there, or was not allowed")),
        }
    }

    /// An address that an extension leads to: a site, or one of its own pages.
    fn way(&self, e: &Extension, to: &str) -> Result<String, String> {
        if to.starts_with("https://") || to.starts_with("http://") {
            return if owner(to).is_none_or(|o| o == e.id) { Ok(to.to_owned()) } else { Err("this address belongs to another extension".into()) };
        }
        let name = to.split(['?', '#']).next().unwrap_or_default();
        file_name(name).filter(|_| !to.contains(':')).map(|_| e.address(to.trim_start_matches("./").trim_start_matches('/'))).ok_or_else(|| "extensions cannot open this address".into())
    }

    /// The tab in front of the window that was used last.
    fn front(&self) -> Option<&Tab> {
        let id = self.fronts.get(&self.window)?;
        self.tabs.iter().find(|t| t.id == *id)
    }

    fn query(&self, e: &Extension, what: &Json) -> Vec<Tab> {
        let is = |name: &str, value: bool| what.get(name).is_none_or(|w| *w == Json::Bool(value));
        let urls = match what.get("url") {
            Some(Json::Text(one)) => Some(vec![one.clone()]),
            Some(Json::List(_)) => Some(what.texts("url")),
            _ => None,
        };
        let patterns: Option<Vec<Pattern>> = urls.map(|all| all.iter().take(100).filter_map(|p| Pattern::parse(p)).collect());
        let fits_tab = |t: &&Tab| {
            is("active", self.is_front(t))
                && is("highlighted", self.is_front(t))
                && is("currentWindow", self.window_number(t) == self.window as f64)
                && is("lastFocusedWindow", self.window_number(t) == self.window as f64)
                && what.get("windowId").is_none_or(|w| self.meant_window(Some(w), None) == self.window_number(t))
                && what.get("windowType").and_then(Json::text).is_none_or(|k| k == if self.popups.contains(&t.id) { "popup" } else { "normal" })
                && is("pinned", t.pinned)
                && what.get("status").and_then(Json::text).is_none_or(|s| s == if t.loading { "loading" } else { "complete" })
                && what.get("title").and_then(Json::text).is_none_or(|p| self.sees(e, t) && fits(p, &t.title))
                && patterns.as_ref().is_none_or(|all| self.sees(e, t) && all.iter().any(|p| p.matches(&t.url)))
        };
        self.tabs.iter().filter(fits_tab).cloned().collect()
    }

    /// The tab that was asked for is there, or not.
    pub fn opened(&mut self, ask: u64, tab: Option<u64>, now: Instant) {
        let is_window = self.making.remove(&ask);
        let Some(asked) = self.asked.remove(&ask) else { return };
        let Some((from, e)) = asked.from.zip(self.extensions.iter().find(|e| e.id == asked.extension).cloned()) else { return };
        let found = if is_window { self.window_opened(&e, tab, now) } else { tab.and_then(|id| self.tabs.iter().find(|t| t.id == id)).map(|t| self.tab_for(&e, t)) };
        self.reply(&e.id, from, found.ok_or_else(|| "there was no room for a tab".into()));
    }

    // ----- storage -----

    fn storage(&mut self, e: &Extension, own: bool, area: &str, what: &str, arg: Json, now: Instant) -> Result<Json, String> {
        if !e.has("storage") {
            return Err("the extension has no storage".into());
        }
        if area == "managed" {
            // Nobody manages this browser.
            return match (what, &arg) {
                ("get", Json::Object(all)) => Ok(Json::Object(all.clone())),
                ("get", _) => Ok(Json::Object(Vec::new())),
                ("getBytesInUse", _) => Ok(Json::Number(0.0)),
                _ => Err("This is a read-only store.".into()),
            };
        }
        let at = AREAS.iter().position(|a| *a == area).ok_or("there is no such storage")?;
        let Some(state) = self.states.get_mut(&e.id) else { return Err("the extension is off".into()) };
        // What is in `session` is for the extension alone at first.
        let open = state.open[at].unwrap_or(at != 2);
        if !own && (!open || what == "setAccessLevel") {
            return Err("Access to storage is not allowed from this context.".into());
        }
        if what == "setAccessLevel" {
            state.open[at] = Some(match arg.get("accessLevel").and_then(Json::text) {
                Some("TRUSTED_CONTEXTS") => false,
                Some("TRUSTED_AND_UNTRUSTED_CONTEXTS") => true,
                _ => return Err("there is no such access level".into()),
            });
            return Ok(Json::Null);
        }
        let there = &mut state.areas[at];
        // Names, and what counts without a value.
        let names: Option<BTreeMap<&str, Option<&Json>>> = match &arg {
            Json::Text(one) => Some(BTreeMap::from([(one.as_str(), None)])),
            Json::List(all) => Some(all.iter().filter_map(|n| Some((n.text()?, None))).collect()),
            Json::Object(all) => Some(all.iter().map(|(n, v)| (n.as_str(), Some(v))).collect()),
            _ => None,
        };
        let mut changes = Vec::new();
        match what {
            "get" => {
                let mut left = MAX_TEXT - 2;
                let mut found = Vec::new();
                let mut add = |n: &str, value: &Json| -> Result<(), String> {
                    let bytes = super::json::quoted_len(n) + value.written_len() + 2;
                    left = left.checked_sub(bytes).ok_or("the answer is too long")?;
                    found.push((n.to_owned(), value.clone()));
                    Ok(())
                };
                match names {
                    None => {
                        for (n, v) in there.iter() {
                            add(n, &v.0)?;
                        }
                    }
                    Some(names) => {
                        for (n, or) in names {
                            if let Some(v) = there.get(n).map(|v| &v.0).or(or) {
                                add(n, v)?;
                            }
                        }
                    }
                }
                return Ok(Json::Object(found));
            }
            "getBytesInUse" => {
                let bytes: usize = match names {
                    None => there.values().map(|v| v.1).sum(),
                    Some(names) => names.into_keys().filter_map(|n| there.get(n)).map(|v| v.1).sum(),
                };
                return Ok(Json::Number(bytes as f64));
            }
            "set" => {
                let Json::Object(new) = arg else { return Err("an object is needed".into()) };
                let new: Vec<(String, Json, usize)> = new.into_iter().map(|(n, v)| (n.len() + v.write().len(), n, v)).map(|(size, n, v)| (n, v, size)).collect();
                let most = if e.has("unlimitedStorage") { MAX_AREA.1 } else { MAX_AREA.0 };
                let names: BTreeSet<&str> = new.iter().map(|w| w.0.as_str()).collect();
                let stays: Vec<(usize, usize)> = there.iter().filter(|(n, _)| !names.contains(n.as_str())).map(|(_, v)| (v.1, v.2)).collect();
                let kept: usize = stays.iter().map(|s| s.0).sum();
                if new.iter().fold(kept, |sum, w| sum.saturating_add(w.2)) > most {
                    return Err("QUOTA_BYTES quota exceeded".into());
                }
                let kept: usize = stays.iter().map(|s| s.1).sum();
                if at < 2 && new.iter().fold(kept, |sum, w| sum.saturating_add(w.1.count())) > MAX_KEPT {
                    return Err("QUOTA_BYTES quota exceeded: too many values".into());
                }
                for (name, value, size) in new {
                    let count = value.count();
                    let old = there.insert(name.clone(), (value.clone(), size, count)).map(|o| o.0);
                    if old.as_ref() != Some(&value) {
                        changes.push((name, old, Some(value)));
                    }
                }
            }
            "remove" => {
                for (name, _) in names.unwrap_or_default() {
                    if let Some((old, ..)) = there.remove(name) {
                        changes.push((name.to_owned(), Some(old), None));
                    }
                }
            }
            "clear" => changes.extend(std::mem::take(there).into_iter().map(|(n, v)| (n, Some(v.0), None))),
            _ => return Err("there is no such storage".into()),
        }
        if changes.is_empty() {
            return Ok(Json::Null);
        }
        if at < 2 && state.unwritten.is_none() {
            state.unwritten = Some(now + WRITES);
        }
        let told = changes.into_iter().map(|(name, old, new)| {
            let sides = old.map(|o| ("oldValue", o)).into_iter().chain(new.map(|n| ("newValue", n))).collect();
            (name, object(sides))
        });
        let told = Json::Object(told.collect());
        self.tell(e, "storage.onChanged", vec![told.clone(), text(area)], open, now);
        self.tell(e, &format!("storage.{area}.onChanged"), vec![told], open, now);
        Ok(Json::Null)
    }

    /// Whether what is kept of this one could not be read, and has to be set aside before anything is
    /// written. Says so once.
    pub fn take_damaged(&mut self, id: &str) -> bool {
        self.states.get_mut(id).is_some_and(|s| std::mem::take(&mut s.is_damaged))
    }

    /// It could not be set aside.
    pub fn still_damaged(&mut self, id: &str) {
        if let Some(s) = self.states.get_mut(id) {
            s.is_damaged = true;
        }
    }

    /// What is to be written now: the extension, and the text for it. `all` if this is the end.
    pub fn unwritten(&mut self, now: Instant, all: bool) -> Vec<(String, String)> {
        let mut out = Vec::new();
        for (id, s) in &mut self.states {
            if s.unwritten.take_if(|at| all || *at <= now).is_some() {
                let area = |a: &Area| Json::Object(a.iter().map(|(n, v)| (n.clone(), v.0.clone())).collect());
                let mut all = vec![("local", area(&s.areas[0])), ("sync", area(&s.areas[1]))];
                all.extend(s.rules.kept().map(|r| ("rules", r)));
                let version = self.extensions.iter().find(|e| e.id == *id).map_or("", |e| &e.manifest.version);
                all.extend(frames::kept_scripts(&s.added, version).map(|k| ("scripts", k)));
                out.push((id.clone(), object(all).write()));
            }
        }
        out
    }

    // ----- alarms and the menu -----

    fn alarm(&mut self, e: &Extension, name: &str, first: &Json, info: &Json, now: Instant, ms: f64) -> Result<Json, String> {
        let Some(s) = self.states.get_mut(&e.id) else { return Ok(Json::Null) };
        let of = first.text().unwrap_or_default();
        let told = |a: &Alarm| {
            let mut all = vec![("name", text(&a.name)), ("scheduledTime", Json::Number(a.ms))];
            all.extend(a.every.map(|t| ("periodInMinutes", Json::Number(t.as_secs_f64() / 60.0))));
            object(all)
        };
        match name {
            "alarms.create" => {
                let time = |minutes: f64| Duration::try_from_secs_f64((minutes * 60.0).min(1e9)).unwrap_or_default().max(LEAST_ALARM);
                let every = info.get("periodInMinutes").and_then(Json::number).map(time);
                let first = match (info.get("when").and_then(Json::number), info.get("delayInMinutes").and_then(Json::number)) {
                    (Some(when), _) => time((when - ms) / 60000.0),
                    (None, Some(minutes)) => time(minutes),
                    (None, None) => every.ok_or("an alarm needs a time")?,
                };
                s.alarms.retain(|a| a.name != of);
                if s.alarms.len() >= MOST || of.len() > 1000 {
                    return Err("there are too many alarms".into());
                }
                s.alarms.push(Alarm { name: of.to_owned(), at: now + first, ms: ms + first.as_secs_f64() * 1000.0, every });
                Ok(Json::Null)
            }
            "alarms.get" => Ok(s.alarms.iter().find(|a| a.name == of).map_or(Json::Null, told)),
            "alarms.getAll" => Ok(Json::List(s.alarms.iter().map(told).collect())),
            "alarms.clear" | "alarms.clearAll" => {
                let before = s.alarms.len();
                s.alarms.retain(|a| name == "alarms.clear" && a.name != of);
                Ok(Json::Bool(s.alarms.len() < before || name == "alarms.clearAll"))
            }
            _ => Err(format!("{name} is not there")),
        }
    }

    fn change_menu(&mut self, e: &Extension, name: &str, first: &Json, second: &Json) -> Result<(), String> {
        let Some(s) = self.states.get_mut(&e.id) else { return Ok(()) };
        let id_of = |j: &Json| match j {
            Json::Text(t) => Some(t.clone()),
            Json::Number(n) => Some(n.to_string()),
            _ => None,
        };
        let title_of = |j: &Json| j.get("title").and_then(Json::text).map(|t| t.chars().filter(|c| !c.is_control()).take(80).collect::<String>());
        let usable = |j: &Json| j.get("enabled") != Some(&Json::Bool(false)) && j.get("visible") != Some(&Json::Bool(false));
        match name {
            "contextMenus.create" => {
                let id = first.get("id").and_then(id_of).filter(|i| i.len() <= 1000).ok_or("an entry needs an id")?;
                if s.entries.iter().any(|m| m.id == id) {
                    return Err(format!("Cannot create item with duplicate id {id}"));
                }
                if s.entries.len() >= MOST {
                    return Err("there are too many entries".into());
                }
                let contexts = Some(first.texts("contexts")).filter(|c| !c.is_empty()).unwrap_or_else(|| vec!["page".into()]);
                let patterns = first.texts("documentUrlPatterns").iter().take(100).filter_map(|p| Pattern::parse(p)).collect();
                let title = title_of(first).filter(|_| first.get("type").and_then(Json::text) != Some("separator")).unwrap_or_default();
                s.entries.push(Entry { id, title, parent: first.get("parentId").and_then(id_of), contexts, patterns, usable: usable(first) });
            }
            "contextMenus.update" => {
                let entry = id_of(first).and_then(|id| s.entries.iter_mut().find(|m| m.id == id)).ok_or("there is no such entry")?;
                if let Some(title) = title_of(second) {
                    entry.title = title;
                }
                if second.get("enabled").or_else(|| second.get("visible")).is_some() {
                    entry.usable = usable(second);
                }
                if second.get("contexts").is_some() {
                    entry.contexts = second.texts("contexts");
                }
            }
            "contextMenus.remove" => {
                let id = id_of(first);
                s.entries.retain(|m| Some(&m.id) != id.as_ref() && (m.parent.is_none() || m.parent != id));
            }
            "contextMenus.removeAll" => s.entries.clear(),
            _ => return Err(format!("{name} is not there")),
        }
        Ok(())
    }

    /// What the extensions add to the menu of a page: the button of each, and their entries.
    pub fn menu(&self, url: &str, under: &Under) -> Vec<Item> {
        let plain = under.link.is_none() && under.image.is_none() && under.selected.trim().is_empty() && !under.field;
        let fits_place = |c: &str| match c {
            "all" => true,
            "page" => plain,
            "link" => under.link.is_some(),
            "image" => under.image.is_some(),
            "selection" => !under.selected.trim().is_empty(),
            "editable" => under.field,
            _ => false,
        };
        let mut out = Vec::new();
        for e in &self.extensions {
            let Some(s) = self.states.get(&e.id) else { continue };
            if plain && e.manifest.whole.get("action").is_some() {
                let badge = self.badge_of(&e.id, self.front().map(|t| t.id as f64));
                let badge = if badge.trim().is_empty() { String::new() } else { format!(" ({badge})") };
                out.push(Item { extension: e.id.clone(), id: None, label: format!("{}{badge}", e.manifest.name) });
            }
            for m in s.entries.iter().take(30) {
                let is_parent = s.entries.iter().any(|c| c.parent.as_ref() == Some(&m.id));
                let here = m.contexts.iter().any(|c| fits_place(c)) && (m.patterns.is_empty() || m.patterns.iter().any(|p| p.matches(url)));
                if is_parent || !m.usable || m.title.is_empty() || !here {
                    continue;
                }
                let selected: String = under.selected.chars().filter(|c| !c.is_control()).take(30).collect();
                // The user has to know whose it is.
                out.push(Item { extension: e.id.clone(), id: Some(m.id.clone()), label: format!("{}: {}", e.manifest.name, m.title.replace("%s", &selected)) });
            }
        }
        out
    }

    /// The user has used the extension on this tab: `activeTab`.
    fn lend(&mut self, e: &Extension, tab: &Tab) {
        let Some(s) = self.states.get_mut(&e.id) else { return };
        s.lent.retain(|l| l.0 != tab.id);
        if e.has("activeTab") && e.is_let_to(&tab.url) {
            s.lent.push((tab.id, tab.url.clone()));
        }
    }

    /// The user has chosen such an entry on the page of a tab. That lends the page to the
    /// extension until the tab is on another site.
    pub fn choose(&mut self, item: &Item, tab: u64, under: &Under, now: Instant) {
        let Some(e) = self.extensions.iter().find(|e| e.id == item.extension).cloned() else { return };
        if item.id.is_some() && !e.has("contextMenus") {
            return;
        }
        let Some(tab) = self.tabs.iter().find(|t| t.id == tab).cloned() else { return };
        self.lend(&e, &tab);
        let popup = self.popup_of(&e);
        let there = self.tab_for(&e, &tab);
        match (&item.id, popup) {
            (None, Some(popup)) => self.orders.push_back(Order::Popup { extension: e.id.clone(), url: e.address(&popup), tab: tab.id }),
            (None, None) if self.button_for_panel(&e, &tab) => {}
            (None, None) => self.tell(&e, "action.onClicked", vec![there], false, now),
            (Some(id), _) => {
                let mut info = vec![("menuItemId", text(id)), ("pageUrl", text(&tab.url)), ("editable", Json::Bool(under.field)), ("frameId", Json::Number(0.0))];
                info.extend(under.link.as_deref().map(|l| ("linkUrl", text(l))));
                info.extend(under.image.as_deref().map(|l| ("srcUrl", text(l))));
                if !under.selected.is_empty() {
                    info.push(("selectionText", text(&under.selected)));
                }
                self.tell(&e, "contextMenus.onClicked", vec![object(info), there], false, now);
            }
        }
    }

    // ----- time -----

    /// Rings the alarms that are due, and lets pages in the background sleep.
    pub fn tick(&mut self, now: Instant) {
        self.look_for_user(now);
        self.logins.tick(now);
        let expired: Vec<_> = self.asked.iter().filter_map(|(&n, a)| a.deadline.filter(|at| *at <= now).map(|_| n)).collect();
        for n in expired {
            if let Some(Asked { extension, from: Some(from), .. }) = self.asked.remove(&n) {
                self.reply(&extension, from, Err("the message timed out".into()));
            }
        }
        let late: Vec<String> = self.states.iter().filter(|(_, s)| s.beside.until().is_some_and(|at| at <= now)).map(|(id, _)| id.clone()).collect();
        late.iter().for_each(|id| self.end_beside(id, "the document did not come"));
        for e in self.extensions.clone() {
            let Some(s) = self.states.get_mut(&e.id) else { continue };
            let mut rung = Vec::new();
            s.alarms.retain_mut(|a| {
                if a.at > now {
                    return true;
                }
                rung.push(object(vec![("name", text(&a.name)), ("scheduledTime", Json::Number(a.ms))]));
                let Some(every) = a.every else { return false };
                a.at = now + every;
                a.ms += every.as_secs_f64() * 1000.0;
                true
            });
            let end = match s.back {
                Back::Awake(page, used) if now.saturating_duration_since(used) >= IDLE => Some(page),
                Back::Starting(page, since) if now.saturating_duration_since(since) >= BEGINS => Some(page),
                _ => None,
            };
            let busy = |p: PageId| self.ports.values().any(|o| o.from == p || o.to.contains(&p)) || self.asked.values().any(|a| a.left.contains(&p)) || self.logins.waits_for(&e.id);
            match end {
                Some(page) if matches!(s.back, Back::Awake(..)) && busy(page) => s.back = Back::Awake(page, now),
                Some(page) => {
                    self.orders.push_back(Order::End(page));
                    self.gone(page);
                }
                None => {}
            }
            for alarm in rung {
                self.tell(&e, "alarms.onAlarm", vec![alarm], false, now);
            }
        }
    }

    /// When to come again although nothing happens.
    pub fn wake_at(&self) -> Option<Instant> {
        let of = |s: &State| {
            let back = match s.back {
                Back::Awake(_, used) => Some(used + IDLE),
                Back::Starting(_, since) => Some(since + BEGINS),
                _ => None,
            };
            s.alarms.iter().map(|a| a.at).chain(back).chain(s.unwritten).chain(s.beside.until()).min()
        };
        self.states.values().filter_map(of).chain(self.looks_at()).chain(self.asked.values().filter_map(|a| a.deadline)).min()
    }
}

/// Milliseconds since 1970.
fn millis() -> f64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0.0, |t| t.as_secs_f64() * 1000.0)
}

/// Whether two addresses are of one scheme and host.
fn same_site(a: &str, b: &str) -> bool {
    let start = |u: &str| u.match_indices('/').nth(2).map_or(u.len(), |(at, _)| at);
    a[..start(a)] == b[..start(b)]
}

mod logins;
mod notices;
mod panes;
mod snaps;
mod requests;
mod rights;
mod services;
mod windows;
use requests::Rules;
use services::Beside;
mod frames;
pub(crate) use panes::picture_of;
pub use panes::{Button, Pane};
pub use logins::LoginAsk;
pub use notices::{Notice, Said};
use logins::Logins;
pub use snaps::Snap;
use panes::Panels;
pub use frames::{at, frame_of, top};
use frames::{is_in, Framed};

#[cfg(test)]
mod tests;
