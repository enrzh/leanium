//! What a window does for extensions: it tells `ext::host` of its tabs and passes on what their
//! pages say, and carries out what comes of that. The host is one for all windows of a house; the
//! pages in the background belong to it as well, and each window looks after them.

mod writes;

use std::cell::RefCell;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::time::{Instant, SystemTime, UNIX_EPOCH};

use lean_ipc::act::MAX_PASTE;
use lean_shell::blocker::{Added, Blocker, Builder, Watch};
use lean_shell::security::PermissionAsk;
use lean_shell::session::{Command, FrameSaid, Key, Menu, Mods, Navigation, Update};
use lean_shell::TabStorage;

use super::files::Wanted;
use super::permissions::More;
use super::{Browser, Kind};
use crate::ext::commands::Keys;
use crate::ext::host::{frame_of, top, Host, Item, Order, Tab as Seen, Under};
use crate::ext::installed::{owner, BACKGROUND, ZONE};
use crate::ext::json::Json;
use crate::ext::market;
use crate::ext::rules::{list, Rule, MAX_FILTER, MAX_RULES};
use crate::ext::store::Extensions;
use crate::page::{Inbox, PageEvent, PageHandle, PageId};

/// What a key writes with nothing held, and what the one at its place writes on an American keyboard.
pub(super) type Bare = (Option<String>, Option<char>);

/// Extensions that are dropped at once.
const MOST_DROPPED: usize = 10;

/// What a house has of extensions.
pub(super) struct State {
    host: RefCell<Host>,
    pending: RefCell<Vec<writes::Pending>>,
    /// The version of the list that the host knows.
    version: std::cell::Cell<u64>,
    /// The pages in the background, and where their events come.
    pages: RefCell<Vec<PageHandle>>,
    inbox: Inbox,
    /// Requests of pages are looked at for an extension.
    watches: std::cell::Cell<bool>,
    /// Pictures of pages that extensions wait for.
    snaps: super::snaps::Snaps,
}

impl State {
    pub(super) fn new(private: bool) -> State {
        let mut host = Host::new(private);
        host.sense = Some(lean_sys::user_idle);
        State { host: RefCell::new(host), pending: RefCell::default(), version: Default::default(), pages: RefCell::default(), inbox: Inbox::default(), watches: Default::default(), snaps: Default::default() }
    }

    pub(super) fn host(&self) -> &RefCell<Host> {
        &self.host
    }

    /// The last window goes.
    fn end(&self) {
        for page in std::mem::take(&mut *self.pages.borrow_mut()) {
            self.host.borrow_mut().gone(page.id);
        }
    }
}

fn millis() -> f64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0.0, |t| t.as_secs_f64() * 1000.0)
}

/// What the menu was opened on, for the extensions.
pub(super) fn under(what: &Menu) -> Under {
    Under {
        link: what.link.as_ref().map(|l| l.url.clone()),
        image: what.image.as_ref().map(|i| i.url.clone()),
        selected: what.selected.clone(),
        field: what.field.is_some(),
    }
}

impl Browser {
    fn uses_extensions(&self) -> bool {
        let e = &self.shared.extensions;
        e.is_used() || self.house.extend.version.get() != 0 && !self.house.extend.host.borrow().is_idle()
    }

    fn tell_tabs(&self, now: Instant) {
        if self.is_pane() {
            return;
        }
        let tabs = self.tabs.iter().enumerate().map(|(i, t)| Seen {
            id: t.number.number(),
            window: self.window,
            pages: t.pages(),
            url: t.shown.as_ref().map_or_else(|| t.url(), |s| s.info.url.as_str()).to_owned(),
            title: t.title(),
            active: i == self.active,
            loading: t.loading.is_some(),
            pinned: t.pinned,
        });
        self.house.extend.host.borrow_mut().set_tabs(self.window, self.in_front, tabs.collect(), now);
    }

    /// Does what is due for extensions. Costs a look at a number if there is none.
    pub(super) fn tend_extensions(&mut self, now: Instant) {
        if self.is_pane() {
            return;
        }
        self.finish_writes(now);
        self.tend_cards(now);
        if !self.uses_extensions() {
            return self.tend_buttons(Vec::new());
        }
        let house = self.house.clone();
        let x = &house.extend;
        self.look_at_list(now);
        self.tell_tabs(now);
        self.hear_backgrounds(now);
        self.look_at_requests(now);
        let snaps = std::mem::take(&mut *x.snaps.lock().unwrap_or_else(|e| e.into_inner()));
        for (ask, picture) in snaps {
            x.host.borrow_mut().captured(ask, picture);
        }
        x.host.borrow_mut().tick(now);
        let kept = x.host.borrow_mut().unwritten(now, false);
        self.keep_stored(kept);
        // What they do may lead to more, but not without end.
        for _ in 0..4 {
            let orders = {
                let mut host = x.host.borrow_mut();
                host.orders_for(self.window, |w| house.has(w))
            };
            if orders.is_empty() {
                break;
            }
            for order in orders {
                self.carry_out(order, now);
            }
            self.tell_tabs(now);
        }
        let buttons = x.host.borrow().buttons_in(self.window);
        self.tend_buttons(buttons);
        if x.host.borrow().has_orders() {
            // They are for another window.
            (self.waker)();
        }
    }

    /// Tells the host which extensions there are, if that has changed.
    fn look_at_list(&self, now: Instant) {
        let (x, all, profile) = (&self.house.extend, &self.shared.extensions, self.home_profile());
        let version = all.version();
        if x.version.replace(version) != version {
            x.host.borrow_mut().set_extensions(all.in_use(self.is_private()), now, |id| Extensions::stored(profile, id));
        }
    }

    /// Tells extensions what pages have asked for, as long as one listens.
    fn look_at_requests(&self, now: Instant) {
        let (x, private) = (&self.house.extend, self.is_private());
        let wants = x.host.borrow().looks_at_requests();
        if x.watches.replace(wants) != wants {
            let (all, waker) = (self.shared.extensions.clone(), self.waker.clone());
            let watch: Watch = Arc::new(move |sight| {
                if all.saw(sight, private) {
                    waker();
                }
            });
            Blocker::of(self.shared.client.profile()).set_watch(wants.then_some(watch));
        }
        for sight in self.shared.extensions.take_seen(private) {
            x.host.borrow_mut().saw(&sight, now, millis());
        }
        for ask in self.shared.extensions.take_logins(private) {
            x.host.borrow_mut().asks_login(ask, now, millis());
        }
    }

    /// Has the blocker take the rules of an extension. There may be many, so another thread reads them.
    fn set_rules(&self, id: String, files: Vec<String>, rules: Vec<Json>) {
        static LAST: AtomicU64 = AtomicU64::new(1);
        let number = LAST.fetch_add(1, Ordering::Relaxed);
        let blocker = Blocker::of(self.shared.client.profile());
        let e = self.shared.extensions.in_use(self.is_private()).into_iter().find(|e| e.id == id);
        let Some(e) = e.filter(|_| !files.is_empty() || !rules.is_empty()) else {
            return blocker.set_added(Added { owner: id, number, table: None, sites: None });
        };
        let read = move || {
            let mut room = MAX_FILTER;
            let mut all = Vec::new();
            for rule in &rules {
                match Rule::parse_with_budget(rule, &mut room) {
                    Ok(rule) => all.push(rule),
                    Err(why) => {
                        eprintln!("leanium: cannot apply the rules of {}: {why}", e.manifest.name);
                        return;
                    }
                }
            }
            let mut left = 0;
            for file in files {
                let there = e.file(&file).and_then(|b| Json::parse_with_comments(&String::from_utf8(b).ok()?));
                for rule in there.as_ref().map(Json::items).unwrap_or_default() {
                    match Rule::parse_with_budget(rule, &mut room) {
                        Ok(rule) if all.len() < MAX_RULES => all.push(rule),
                        _ => left += 1,
                    }
                }
            }
            if left > 0 {
                eprintln!("leanium: {left} rules of the extension {} cannot be used", e.manifest.name);
            }
            let mut builder = Builder::default();
            builder.add(&list(&all));
            blocker.set_added(Added { owner: id, number, table: builder.build().map(Arc::new), sites: e.sites.clone() });
        };
        if let Err(e) = std::thread::Builder::new().name("extension rules".into()).spawn(read) {
            eprintln!("leanium: the rules of an extension cannot be read: {e}");
        }
    }

    /// The user has said whether an extension may have the rights that it has asked for.
    pub(super) fn give_rights(&mut self, more: &More, allowed: bool) {
        if allowed && !self.is_private() {
            self.write_rights(more.extension.clone(), more.wants.clone(), more.ask, true);
        } else {
            self.house.extend.host.borrow_mut().answered(more.ask, false);
        }
        (self.waker)();
    }

    /// The pages of extensions that are in this window but in no tab.
    pub(super) fn tell_host_of_panes(&self, all: Vec<crate::ext::host::Pane>) {
        self.house.extend.host.borrow_mut().set_panes(self.window, all);
    }

    /// A private window keeps nothing: what it changes is gone with the last one.
    fn keep_stored(&self, all: Vec<(String, String)>) {
        if self.is_private() {
            return;
        }
        let mut lost = false;
        let profile = self.home_profile();
        for (id, text) in all.into_iter().filter(|_| profile.path().is_some()) {
            if self.house.extend.host.borrow_mut().take_damaged(&id) && profile.set_aside_own(&id).is_err() {
                // Better nothing new than nothing old.
                self.house.extend.host.borrow_mut().still_damaged(&id);
                lost = true;
                continue;
            }
            lost |= profile.write_own(&id, text.as_bytes()).is_err();
        }
        if lost {
            eprintln!("leanium: what an extension has stored could not be written");
        }
    }

    /// The window is closed: nothing that an extension has stored is lost.
    pub(super) fn end_extensions(&mut self, last: bool) {
        self.end_cards(Instant::now());
        let x = &self.house.extend;
        let kept = x.host.borrow_mut().unwritten(Instant::now(), true);
        self.keep_stored(kept);
        x.host.borrow_mut().set_panes(self.window, Vec::new());
        x.host.borrow_mut().set_tabs(self.window, false, Vec::new(), Instant::now());
        if last {
            x.end();
        }
    }

    pub(super) fn extensions_at(&self) -> Option<Instant> {
        self.uses_extensions().then(|| self.house.extend.host.borrow().wake_at())?
    }

    fn hear_backgrounds(&mut self, now: Instant) {
        let x = &self.house.extend;
        let events = std::mem::take(&mut *x.inbox.lock().unwrap_or_else(|e| e.into_inner()));
        for (page, event) in events {
            if !x.pages.borrow().iter().any(|p| p.id == page) {
                continue;
            }
            match event {
                PageEvent::Update(_, Update::Extension(text)) => {
                    let Some(url) = self.shared.extensions.address_of(page) else { continue };
                    x.host.borrow_mut().hear(page, &url, &text, now, millis());
                }
                PageEvent::Update(_, Update::Clipboard(text)) => {
                    self.clipboard_for(page, PermissionAsk::WriteClipboard(text));
                }
                PageEvent::Update(_, Update::Permission(wish)) => {
                    let answer = self.clipboard_for(page, wish.ask);
                    if let Some(p) = x.pages.borrow().iter().find(|p| p.id == page) {
                        p.send(Command::Permission { number: wish.number, answer });
                    }
                }
                // Nobody sees it, so nobody can answer.
                PageEvent::Dialog(q) => {
                    if let Some(p) = x.pages.borrow().iter().find(|p| p.id == page) {
                        p.answer(q.number, Default::default());
                    }
                }
                PageEvent::Lost | PageEvent::NoPage(_) | PageEvent::Trouble(_) => {
                    x.pages.borrow_mut().retain(|p| p.id != page);
                    x.host.borrow_mut().gone(page);
                }
                _ => {}
            }
        }
    }

    /// A page of an extension that is out of sight wants to copy or to read what was copied. It has
    /// no clicks, but the user may have allowed that to the extension. It gets nothing else.
    pub(super) fn clipboard_for(&self, page: PageId, ask: PermissionAsk) -> Option<String> {
        let url = self.shared.extensions.address_of(page)?;
        let e = self.shared.extensions.in_use(self.is_private()).into_iter().find(|e| owner(&url) == Some(&e.id))?;
        let board = self.options.pasteboard.as_ref()?;
        match ask {
            PermissionAsk::WriteClipboard(_) | PermissionAsk::WriteRich(_) if e.has("clipboardWrite") => board.copy(&ask).then(String::new),
            PermissionAsk::ReadRich if e.has("clipboardRead") => board.read_item(),
            PermissionAsk::ReadClipboard if e.has("clipboardRead") => {
                let mut text = (board.text)();
                text.truncate(text.floor_char_boundary(MAX_PASTE));
                Some(text)
            }
            _ => None,
        }
    }

    /// Keys that the browser does not use itself may be those of an extension. True if they are.
    /// The second is the key by itself, if that is known.
    pub(super) fn extension_key(&mut self, key: &Key, (bare, place): Bare, mods: Mods, now: Instant) -> bool {
        if self.is_pane() || !(mods.ctrl || mods.alt || mods.meta) || !self.uses_extensions() || self.in_field() {
            return false;
        }
        let name = match key {
            Key::Text(t) => bare.as_deref().unwrap_or(t).to_lowercase(),
            Key::F(n) => format!("f{n}"),
            Key::Left => "left".into(),
            Key::Right => "right".into(),
            Key::Up => "up".into(),
            Key::Down => "down".into(),
            Key::Home => "home".into(),
            Key::End => "end".into(),
            Key::PageUp => "pageup".into(),
            Key::PageDown => "pagedown".into(),
            Key::Delete => "delete".into(),
            _ => return false,
        };
        let pressed = Keys { ctrl: mods.ctrl, alt: mods.alt, shift: mods.shift, meta: mods.meta, key: name, place };
        let found = self.house.extend.host.borrow().command(&pressed);
        let Some(((extension, name), tab)) = found.zip(self.tab().map(|t| t.number.number())) else { return false };
        self.tell_tabs(now);
        self.house.extend.host.borrow_mut().run_command(&extension, &name, tab, now);
        self.tend_extensions(now);
        true
    }

    /// A page of a tab has something of an extension.
    pub(super) fn hear_extension(&mut self, index: usize, from_loading: bool, text: &str, now: Instant) {
        if self.hear_size(text) {
            return;
        }
        let Some(t) = self.tabs.get(index) else { return };
        let page = match (&t.loading, &t.shown) {
            (Some(l), _) if from_loading => l.page.id,
            (_, Some(s)) => s.page.id,
            _ => return,
        };
        // Where the browser has loaded it from, whatever it calls itself since.
        let noted = self.shared.extensions.address_of(page);
        let Some(url) = noted.or_else(|| t.shown.as_ref().filter(|_| !from_loading).map(|s| s.info.url.clone())) else { return };
        self.tell_tabs(now);
        self.house.extend.host.borrow_mut().hear(page, &url, text, now, millis());
    }

    /// The same from a frame of it. The address is that of the document that the browser has
    /// loaded there, see `page::remote`.
    pub(super) fn hear_extension_in(&mut self, index: usize, from_loading: bool, said: &FrameSaid, now: Instant) {
        let Some(t) = self.tabs.get(index).filter(|_| self.shared.extensions.is_used()) else { return };
        let page = match (&t.loading, &t.shown) {
            (Some(l), _) if from_loading => l.page.id,
            (_, Some(s)) => s.page.id,
            _ => return,
        };
        self.tell_tabs(now);
        self.house.extend.host.borrow_mut().hear_in(page, said, now, millis());
    }

    fn place(&self, tab: u64) -> Option<usize> {
        self.tabs.iter().position(|t| t.number.number() == tab)
    }

    fn carry_out(&mut self, order: Order, now: Instant) {
        match order {
            Order::Ask { page, extension, wants, ask } => {
                let name = self.shared.extensions.in_use(self.is_private()).into_iter().find(|e| e.id == extension).map(|e| e.manifest.name.clone());
                let more = More { extension, wants, ask };
                if !name.is_some_and(|name| self.ask_for_rights(page, name, more, now)) {
                    self.house.extend.host.borrow_mut().answered(ask, false);
                }
            }
            Order::Give(id, remove, ask) => self.write_rights(id, remove, ask, false),
            Order::Scripts(id, all) => self.shared.extensions.set_added(&id, self.is_private(), all),
            Order::Inject(page, url, n, text) => {
                if let Some(s) = self.tabs.iter().filter_map(|t| t.shown.as_ref()).find(|s| s.page.id == page && s.info.url == url) {
                    s.page.send(Command::Extension(text));
                } else {
                    self.house.extend.host.borrow_mut().injection_lost(n, page);
                }
            }
            Order::Send(document, text) => {
                let (page, frame) = (top(document), frame_of(document));
                let command = if frame == 0 { Command::Extension(text) } else { Command::ExtensionIn { frame, text } };
                let shown = self.tabs.iter().filter_map(|t| t.shown.as_ref().map(|s| &s.page));
                let loading = self.tabs.iter().filter_map(|t| t.loading.as_ref().map(|l| &l.page));
                if let Some(p) = shown.chain(loading).find(|p| p.id == page) {
                    p.send(command);
                } else if let Some(p) = self.panes.page(page) {
                    p.send(command);
                } else if let Some(p) = self.house.extend.pages.borrow().iter().find(|p| p.id == page) {
                    p.send(command);
                }
            }
            Order::Start(id, url) => {
                let viewport = self.viewport_for(&url);
                let x = &self.house.extend;
                // It counts as visible, or its timers would be slow.
                let page = PageHandle::load(&self.shared, Navigation::to(url), TabStorage::default(), viewport, true, Vec::new(), &x.inbox, &self.waker);
                x.host.borrow_mut().begun(&id, page.id, now);
                x.pages.borrow_mut().push(page);
            }
            Order::StartBeside(id, url) => {
                let viewport = self.viewport_for(&url);
                let x = &self.house.extend;
                let page = PageHandle::load(&self.shared, Navigation::to(url), TabStorage::default(), viewport, true, Vec::new(), &x.inbox, &self.waker);
                if x.host.borrow_mut().begun_beside(&id, page.id) {
                    x.pages.borrow_mut().push(page);
                }
            }
            Order::Rules { extension, files, rules } => self.set_rules(extension, files, rules),
            Order::Notice(notice) => self.show_card(notice, now),
            Order::End(page) => {
                self.house.extend.pages.borrow_mut().retain(|p| p.id != page);
                self.house.extend.host.borrow_mut().gone(page);
            }
            Order::Open { url, front, ask } => {
                self.open_tab(&url, !front, now);
                let at = if front { self.active } else { self.tabs.len().saturating_sub(1) };
                let tab = self.tabs.get(at).map(|t| t.number.number());
                self.tell_tabs(now);
                self.house.extend.host.borrow_mut().opened(ask, tab, now);
            }
            Order::Popup { extension, url, tab } => self.open_popup(&extension, &url, tab, now),
            Order::Panel { extension, url, window, tab } if window == self.window => self.open_beside(&extension, &url, tab, now),
            Order::Panel { .. } => {}
            Order::Capture(snap) => {
                let to = self.house.extend.snaps.clone();
                self.capture_page(snap, &to, now);
            }
            Order::Dismiss(page) => self.dismiss_page(page),
            Order::Go(tab, url) => {
                if let Some(at) = self.place(tab) {
                    self.load(at, Navigation::to(url), Kind::New, now);
                }
            }
            Order::Front(tab) => {
                if let Some(at) = self.place(tab) {
                    self.select_tab(at, now);
                }
            }
            Order::Close(tab) => {
                if let Some(at) = self.place(tab) {
                    if self.tabs.len() == 1 {
                        // The window stays.
                        self.open_tab("about:newtab", false, now);
                    }
                    let at = self.place(tab).unwrap_or(at);
                    self.close_tab(at, now);
                }
            }
            Order::Reload(tab) => {
                if let Some(at) = self.place(tab) {
                    self.reload_tab(at, false, now);
                }
            }
        }
    }

    /// Only the user and the extension itself lead to its pages: others could have the user
    /// click there on what he does not see. Nobody leads to the one in the background.
    pub(super) fn is_kept_from_extension(&self, index: usize, from_loading: bool, to: &str) -> bool {
        let Some(host) = to.strip_prefix("https://").or_else(|| to.strip_prefix("http://")) else { return false };
        if !host.split(['/', '?', '#', ':']).next().is_some_and(|h| h.ends_with(ZONE)) {
            return false;
        }
        let from = self.tabs.get(index).and_then(|t| match (&t.loading, &t.shown) {
            (Some(l), _) if from_loading => Some(l.page.id),
            (_, Some(s)) => Some(s.page.id),
            _ => None,
        });
        let from = from.and_then(|p| self.shared.extensions.address_of(p));
        let is_background = to.split(['?', '#']).next().is_some_and(|t| t.ends_with(&format!("/{BACKGROUND}")));
        is_background || owner(to).is_none() || from.as_deref().and_then(owner) != owner(to)
    }

    // ----- the menu -----

    pub(super) fn extension_entries(&self, under: &Under) -> Vec<Item> {
        let Some(url) = self.shown().map(|s| s.info.url.clone()).filter(|_| self.shared.extensions.is_used() && !self.is_pane()) else { return Vec::new() };
        self.house.extend.host.borrow().menu(&url, under)
    }

    pub(super) fn choose_extension(&mut self, item: &Item, under: &Under, now: Instant) {
        let Some(tab) = self.tab().map(|t| t.number.number()) else { return };
        self.tell_tabs(now);
        self.house.extend.host.borrow_mut().choose(item, tab, under, now);
        self.tend_extensions(now);
    }

    // ----- the settings -----

    /// Takes a form of `about:settings`. False if it is about something else.
    pub(super) fn change_extensions(&mut self, index: usize, pairs: &[(String, String)], now: Instant) -> bool {
        let of = |name: &str| pairs.iter().find(|p| p.0 == name).map(|p| p.1.as_str()).unwrap_or_default();
        let (what, id) = (of("extension"), of("extension-id"));
        match what {
            "" => return false,
            "folder" => self.choose_file(Wanted::ExtensionFolder),
            "file" => self.choose_file(Wanted::Extension),
            "store" => self.fetch_extension(index, of("extension-from")),
            "popup" => {
                let item = Item { extension: id.to_owned(), id: None, label: String::new() };
                self.choose_extension(&item, &Under::default(), now);
            }
            "options" => {
                let all = self.shared.extensions.in_use(self.is_private());
                let page = all.iter().find(|e| e.id == id).and_then(|e| {
                    e.manifest.options.as_ref().map(|p| e.address(p))
                });
                match page {
                    Some(url) => self.open_tab(&url, false, now),
                    None => self.tell("It has no such page here".into()),
                }
            }
            _ => {
                if what == "remove" || what == "off" {
                    let kept = self.house.extend.host.borrow_mut().unwritten(now, true);
                    self.keep_stored(kept);
                }
                let more = match what {
                    // The button has always said what it is for.
                    "allow" => Some(of("extension-seen")).filter(|s| !s.is_empty()).unwrap_or("?"),
                    _ => of("extension-sites"),
                };
                let (what, id, more) = (what.to_owned(), id.to_owned(), more.to_owned());
                self.write_settings(index, move |list, profile| {
                    list.change(profile, &what, &id, &more).ok_or_else(|| "There is no such extension".into())
                });
            }
        }
        true
    }

    /// The user wants one from the store, and has named it.
    fn fetch_extension(&mut self, index: usize, from: &str) {
        let german = self.home_store().german;
        let tr = |en: &str, de: &str| if german { de.to_owned() } else { en.to_owned() };
        let Some(id) = market::id_in(from) else {
            return self.tell(tr("This is no address of an extension in the Chrome Web Store, and no ID", "Das ist keine Adresse einer Erweiterung im Chrome Web Store und keine ID"));
        };
        if self.shared.extensions.has(&id) {
            return self.tell(tr("This extension is already installed", "Diese Erweiterung ist schon installiert"));
        }
        self.tell(tr("Getting the extension\u{2026}", "Erweiterung wird geladen\u{2026}"));
        self.write_fetched(index, id);
    }

    /// Whether these files are extensions that the user has dropped on the settings. They are added
    /// then, and no page gets them.
    pub(super) fn takes_extensions(&mut self, paths: &[PathBuf], at: (f32, f32), now: Instant) -> bool {
        let is_one = |p: &PathBuf| {
            let packed = p.extension().is_some_and(|e| e.eq_ignore_ascii_case("zip") || e.eq_ignore_ascii_case("crx"));
            packed && p.is_file() || p.join("manifest.json").is_file()
        };
        let on_settings = self.shown().is_some_and(|s| s.info.url == "about:settings");
        if !on_settings || at.1 < self.top() || paths.is_empty() || paths.len() > MOST_DROPPED || !paths.iter().all(is_one) {
            return false;
        }
        self.files_left();
        self.home_store().open_at.set("extensions");
        for path in paths {
            self.add_extension(path, now);
        }
        true
    }

    /// The user has chosen a folder or a file.
    pub(super) fn add_extension(&mut self, path: &Path, _now: Instant) {
        let path = path.to_owned();
        self.write_settings(self.active, move |list, profile| list.add(profile, &path));
    }
}
