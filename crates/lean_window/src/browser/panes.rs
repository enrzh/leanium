//! Pages of extensions that are in no tab: the one below the button of an extension, and the one
//! beside the page of the tab, `sidePanel`.
//!
//! Each is a [`Browser`] of its own with one tab and without bars, in a part of the window. So its
//! page is laid out, painted, scrolled and typed into like any other. The window hands it what the
//! user does there, and draws what it shows. It asks the user nothing and opens nothing by itself:
//! tabs that come of it go to the window.
//!
//! SEAM: lists and menus of such a page end at its edge, and what a script asks there
//! (`alert`) is not told to someone who does not see it.

use std::sync::Arc;
use std::time::{Duration, Instant};

use lean_mem::PageVec;
use lean_paint::{DisplayList, Rect};
use lean_shell::security::{PermissionAsk, WantsPermission};
use lean_shell::session::{Command, Key, Mods};

use super::access::TabNumber;
use super::{Above, Browser, Zone};
use crate::colors;
use crate::ext::host::{Button, Item, Pane as Told, Under};
use crate::ext::installed::owner;
use crate::ext::json::Json;
use crate::page::{PageHandle, PageId};
use crate::tiles::{Frame, PxRect};
use crate::ui;

/// The least and the most that a page below a button has (CSS px), as in Chrome.
const LEAST: f32 = 25.0;
const MOST: (f32, f32) = (800.0, 600.0);
/// It is seen after this, whether or not it has said how large it is.
const APPEARS: Duration = Duration::from_millis(1000);
/// How wide the page beside the tab is, and which part of the window it has at most.
const BESIDE: (f32, f32) = (360.0, 0.5);
/// Height of the line above it, with its name and the cross.
const HEADER: f32 = 32.0;
/// Room for the cross.
const CROSS: f32 = 36.0;
/// What is left of the address before buttons of extensions go, and most of them.
const ADDRESS: f32 = 240.0;
const MOST_BUTTONS: usize = 8;
/// Longest file with the picture of a button.
const MOST_ICON: usize = 1 << 20;
/// Most tabs that come of such a page at once.
const STRAYS: usize = 20;

/// One of the two.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Which {
    /// Below the button.
    Popup,
    /// Beside the page.
    Beside,
}

/// Such a page.
pub(super) struct Pane {
    extension: String,
    name: String,
    /// The tab that it goes with.
    tab: Option<u64>,
    /// Its own one.
    own: TabNumber,
    pub(super) browser: Box<Browser>,
    since: Instant,
    /// It can be seen.
    seen: bool,
    /// It was asked how large it is.
    asked: bool,
    /// Where it is in the window (device px).
    area: PxRect,
    picture: Option<Above>,
    header: Option<(Above, (i32, f32, bool))>,
}

/// What a [`Browser`] knows of itself that is such a page.
struct Inside {
    extension: String,
    /// How large its page wants to be (CSS px).
    wants: Option<(f32, f32)>,
}

/// A button in the bar.
pub(super) struct Shown {
    pub(super) button: Button,
    icon: Option<ui::Icon>,
}

#[derive(Default)]
pub(super) struct State {
    inside: Option<Inside>,
    popup: Option<Pane>,
    beside: Option<Pane>,
    /// The one with the keyboard.
    pub(super) keys: Option<Which>,
    /// The one where a button is down, and the one under the pointer.
    held: Option<Which>,
    over: Option<Which>,
    /// So much of the window is for the page beside the tab (device px).
    room: i32,
    buttons: Vec<Shown>,
    /// What the host was told.
    told: Vec<Told>,
    /// They are not drawn for now, see `snaps`.
    hidden: bool,
}

impl State {
    fn is_empty(&self) -> bool {
        self.popup.is_none() && self.beside.is_none()
    }

    fn at(&self, which: Which) -> Option<&Pane> {
        match which {
            Which::Popup => self.popup.as_ref(),
            Which::Beside => self.beside.as_ref(),
        }
    }

    fn slot(&mut self, which: Which) -> &mut Option<Pane> {
        match which {
            Which::Popup => &mut self.popup,
            Which::Beside => &mut self.beside,
        }
    }

    fn all(&self) -> impl Iterator<Item = &Pane> {
        self.beside.iter().chain(&self.popup)
    }

    /// Both of them.
    pub(super) fn browsers(&mut self) -> impl Iterator<Item = &mut Browser> {
        self.beside.iter_mut().chain(&mut self.popup).map(|p| &mut *p.browser)
    }

    fn browser(&mut self, which: Option<Which>) -> Option<&mut Browser> {
        self.slot(which?).as_mut().map(|p| &mut *p.browser)
    }

    /// Nothing of them is in the window, as far as drawing goes.
    #[cfg_attr(not(feature = "gpu"), allow(dead_code))]
    pub(super) fn is_plain(&self) -> bool {
        self.is_empty()
    }

    pub(super) fn hide(&mut self, on: bool) {
        self.hidden = on;
    }

    pub(super) fn is_hidden(&self) -> bool {
        self.hidden
    }

    pub(super) fn needs_frame(&self) -> bool {
        self.all().any(|p| p.seen && (p.picture.is_none() || p.browser.needs_frame()))
    }

    pub(super) fn moving(&self) -> bool {
        self.all().any(|p| p.browser.moving())
    }

    pub(super) fn settled(&self) -> bool {
        self.all().all(|p| p.seen && p.browser.settled())
    }

    pub(super) fn wake_at(&self, now: Instant) -> Option<Instant> {
        let of = |p: &Pane| p.browser.next_wakeup(now).into_iter().chain((!p.seen).then(|| p.since + APPEARS)).min();
        self.all().filter_map(of).min()
    }

    /// The part of the window beside the page.
    pub(super) fn room(&self) -> i32 {
        self.room
    }

    /// The page with this number, if one of them has it.
    pub(super) fn page(&self, page: PageId) -> Option<&PageHandle> {
        self.all().flat_map(|p| p.browser.pages_here()).find(|p| p.id == page)
    }

    /// The window is closed.
    pub(super) fn close(&mut self) {
        (self.popup, self.beside, self.keys, self.held, self.over) = (None, None, None, None, None);
    }
}

/// How large a page below a button is for what it says of itself.
fn popup_size(wants: (f32, f32)) -> (f32, f32) {
    let one = |v: f32, most: f32| if v.is_finite() { v.clamp(LEAST, most) } else { LEAST };
    (one(wants.0, MOST.0), one(wants.1, MOST.1))
}

/// Where it is in a window of this size (CSS px): below the button that ends at `right`, inside of
/// the window, and never over the bars.
fn popup_place(size: (f32, f32), window: (f32, f32), top: f32, right: f32) -> Rect {
    let width = size.0.min((window.0 - 2.0).max(1.0));
    let height = size.1.min((window.1 - top - 2.0).max(1.0));
    let left = (right - width).min(window.0 - width - 1.0).max(1.0);
    Rect::new(left, top + 1.0, width, height)
}

/// How wide the page beside the tab is in a window (CSS px).
fn beside_width(window: f32) -> f32 {
    BESIDE.0.min(window * BESIDE.1).max(1.0)
}

/// How many buttons there is room for. `width` is without what is right of them.
fn fitting(width: f32, all: usize) -> usize {
    let room = ((width - 8.0 - ui::URL_X - ADDRESS) / ui::BUTTON).max(0.0) as usize;
    all.min(room).min(MOST_BUTTONS)
}

/// Whether keys are for the window although such a page has the keyboard.
fn is_for_window(key: &Key, mods: Mods) -> bool {
    match key {
        Key::Text(t) if mods.primary() && !mods.alt => {
            matches!(t.to_lowercase().as_str(), "l" | "n" | "t" | "w" | "," | "j" | "1" | "2" | "3" | "4" | "5" | "6" | "7" | "8" | "9")
        }
        Key::Tab => mods.ctrl,
        _ => false,
    }
}

impl Browser {
    /// Whether this is such a page and no window.
    pub(super) fn is_pane(&self) -> bool {
        self.panes.inside.is_some()
    }

    /// The pages of its tabs.
    fn pages_here(&self) -> impl Iterator<Item = &PageHandle> {
        self.tabs.iter().flat_map(|t| t.shown.iter().map(|s| &s.page).chain(t.loading.iter().map(|l| &l.page)))
    }

    // ----- they come and go -----

    fn new_pane(&self, extension: &str, url: &str, tab: Option<u64>, area: PxRect, now: Instant) -> Option<Pane> {
        let e = self.shared.extensions.in_use(self.is_private()).into_iter().find(|e| e.id == extension)?;
        let mut b = Browser::raw(self.house.clone(), self.window, true);
        b.panes.inside = Some(Inside { extension: extension.to_owned(), wants: None });
        b.toolbar.colors = colors::of(b.dark);
        (b.in_front, b.covered) = (self.in_front, self.covered);
        b.set_size((area.w.max(1) as u32, area.h.max(1) as u32), self.scale);
        b.open_tab(url, false, now);
        b.read_aloud(self.is_read());
        let own = b.tab()?.number;
        Some(Pane {
            extension: extension.to_owned(),
            name: e.manifest.name.clone(),
            tab,
            own,
            browser: Box::new(b),
            since: now,
            seen: false,
            asked: false,
            area,
            picture: None,
            header: None,
        })
    }

    /// The page of a button opens over the tab in front, and gets the keyboard.
    pub(super) fn open_popup(&mut self, extension: &str, url: &str, tab: u64, now: Instant) {
        self.dismiss(Which::Popup);
        if self.tab().is_none_or(|t| t.number.number() != tab) || self.fullscreen().is_some() {
            return;
        }
        let area = PxRect::new(0, self.toolbar_px(), (LEAST * self.scale) as i32, (LEAST * self.scale) as i32);
        self.panes.popup = self.new_pane(extension, url, Some(tab), area, now);
        self.leave_bars();
        self.panes.keys = self.panes.popup.is_some().then_some(Which::Popup);
        self.tell_panes();
    }

    /// A page opens beside those of the tabs, or only beside one.
    pub(super) fn open_beside(&mut self, extension: &str, url: &str, tab: Option<u64>, now: Instant) {
        let is_there = |p: &Pane| p.extension == extension && p.tab == tab && p.browser.tab().is_some_and(|t| t.url() == url);
        if self.panes.beside.as_ref().is_some_and(is_there) || tab.is_some() && tab != self.tab().map(|t| t.number.number()) {
            return;
        }
        self.dismiss(Which::Beside);
        let area = self.beside_area();
        self.panes.beside = self.new_pane(extension, url, tab, area, now);
        self.tell_panes();
        self.place_beside(now);
        self.dirty = true;
    }

    /// One of them goes.
    pub(super) fn dismiss(&mut self, which: Which) {
        if self.panes.slot(which).take().is_none() {
            return;
        }
        for of in [&mut self.panes.keys, &mut self.panes.held, &mut self.panes.over] {
            of.take_if(|w| *w == which);
        }
        self.dirty = true;
        self.tell_panes();
        // The page of the tab gets its room back with the next update.
        (self.waker)();
    }

    /// The one with this page goes.
    pub(super) fn dismiss_page(&mut self, page: PageId) {
        for which in [Which::Popup, Which::Beside] {
            if self.panes.at(which).is_some_and(|p| p.browser.pages_here().any(|p| p.id == page)) {
                self.dismiss(which);
            }
        }
    }

    /// Tells the host which there are, if that has changed.
    fn tell_panes(&mut self) {
        let mut all = Vec::new();
        for which in [Which::Popup, Which::Beside] {
            let Some((pane, t)) = self.panes.at(which).and_then(|p| Some((p, p.browser.tab()?))) else { continue };
            let url = t.shown.as_ref().map_or_else(|| t.url(), |s| s.info.url.as_str());
            for page in t.pages().into_iter().filter(|p| *p != 0) {
                all.push(Told { window: self.window, page, extension: pane.extension.clone(), url: url.to_owned(), is_beside: which == Which::Beside });
            }
        }
        if all != self.panes.told {
            self.panes.told.clone_from(&all);
            self.tell_host_of_panes(all);
        }
    }

    /// Does what is due in them. Costs nothing if there is none.
    pub(super) fn tend_panes(&mut self, now: Instant) {
        if self.panes.is_empty() {
            if self.panes.room != 0 {
                self.place_beside(now);
            }
            return;
        }
        let front = self.tab().map(|t| t.number.number());
        if self.panes.popup.as_ref().is_some_and(|p| p.tab != front) || self.fullscreen().is_some() {
            self.dismiss(Which::Popup);
        }
        if self.panes.beside.as_ref().is_some_and(|p| p.tab.is_some() && p.tab != front) {
            self.dismiss(Which::Beside);
        }
        let there = self.shared.extensions.in_use(self.is_private());
        for which in [Which::Popup, Which::Beside] {
            if self.panes.at(which).is_some_and(|p| !there.iter().any(|e| e.id == p.extension)) {
                self.dismiss(which);
            }
            let Some(mut pane) = self.panes.slot(which).take() else { continue };
            pane.browser.update(now);
            if pane.browser.take_reading().is_some() {
                self.read_again(now);
            }
            let stays = self.settle_pane(which, &mut pane, now);
            *self.panes.slot(which) = Some(pane);
            if !stays {
                self.dismiss(which);
            }
        }
        self.tell_panes();
        self.place_beside(now);
    }

    /// Takes what a page has left for the window, and gives it its size. False if it has to go.
    fn settle_pane(&mut self, which: Which, pane: &mut Pane, now: Instant) -> bool {
        // Tabs that it has opened are those of the window.
        for _ in 0..STRAYS {
            let Some(stray) = pane.browser.tabs.iter().map(|t| t.number).find(|n| *n != pane.own) else { break };
            self.take_tab_of(&mut pane.browser, stray, now);
        }
        if std::mem::take(&mut pane.browser.listing) {
            self.listing = !self.downloads.is_empty();
            (self.dirty, self.toolbar_dirty) = (true, true);
        }
        // Nothing but a page of the extension is seen there.
        let Some(t) = pane.browser.tab().filter(|t| t.number == pane.own) else { return false };
        if t.shown.as_ref().is_some_and(|s| owner(&s.info.url) != Some(pane.extension.as_str())) {
            return false;
        }
        let is_shown = t.shown.is_some();
        let late = now.saturating_duration_since(pane.since) >= APPEARS;
        if which == Which::Popup {
            if is_shown && !std::mem::replace(&mut pane.asked, is_shown) {
                let words = Json::Object(vec![("do".into(), Json::Text("measure".into())), ("x".into(), Json::Text(pane.extension.clone()))]);
                if let Some(s) = pane.browser.shown() {
                    s.page.send(Command::Extension(words.write()));
                }
            }
            let said = pane.browser.panes.inside.as_ref().and_then(|i| i.wants);
            // One that says nothing is as large as its contents were in the least room.
            let size = said.or_else(|| pane.browser.shown().filter(|_| late).map(|s| s.info.content));
            let window = (self.size.0 as f32 / self.scale, self.size.1 as f32 / self.scale);
            let place = popup_place(popup_size(size.unwrap_or((LEAST, LEAST))), window, self.top(), self.right_of_button(&pane.extension));
            let px = |v: f32| (v * self.scale).round() as i32;
            let area = PxRect::new(px(place.x), px(place.y), px(place.width).max(1), px(place.height).max(1));
            self.put_pane(pane, area, now);
            pane.seen |= late && is_shown || said.is_some() && pane.browser.complete() && pane.browser.shown().is_some_and(|s| s.info.viewport == pane.browser.viewport());
        } else {
            let area = self.beside_area();
            self.put_pane(pane, area, now);
            // Its place is there from the beginning.
            pane.seen = true;
        }
        true
    }

    fn put_pane(&mut self, pane: &mut Pane, area: PxRect, now: Instant) {
        if pane.area != area {
            pane.area = area;
            self.dirty = true;
        }
        pane.browser.resize((area.w as u32, area.h as u32), self.scale, now);
    }

    /// Where the page beside the tab is, below its line.
    fn beside_area(&self) -> PxRect {
        let px = |v: f32| (v * self.scale).round() as i32;
        let width = px(beside_width(self.size.0 as f32 / self.scale));
        let top = self.toolbar_px() + px(HEADER);
        // One line is the edge.
        PxRect::new(self.size.0 as i32 - width + 1, top, (width - 1).max(1), (self.size.1 as i32 - top).max(1))
    }

    /// The page of the tab has the rest of the window.
    fn place_beside(&mut self, now: Instant) {
        let is_there = self.panes.beside.is_some() && self.fullscreen().is_none();
        let room = if is_there { self.size.0 as i32 - self.beside_area().x + 1 } else { 0 };
        if room != self.panes.room {
            self.panes.room = room;
            self.set_size(self.size, self.scale);
            self.lay_out_again(now);
        }
    }

    /// The page of an extension says how large it is. True if these words were that: they are for
    /// nobody else.
    pub(super) fn hear_size(&mut self, words: &str) -> bool {
        let Some(inside) = self.panes.inside.as_mut().filter(|_| words.len() < 200) else { return false };
        let Some(m) = Json::parse(words).filter(|m| m.get("do").and_then(Json::text) == Some("size")) else { return false };
        let of = |name: &str| m.get(name).and_then(Json::number).map(|n| n as f32).filter(|n| n.is_finite());
        inside.wants = of("w").zip(of("h")).or(inside.wants);
        true
    }

    /// Whether a page may not go there itself, but in a tab.
    pub(super) fn leaves_pane(&self, to: &str) -> bool {
        self.panes.inside.as_ref().is_some_and(|i| owner(to) != Some(i.extension.as_str()))
    }

    /// What a page wants here: it can copy, and read what was copied if the extension may do that.
    /// All else needs a question, for which there is no room.
    pub(super) fn heed_wish_of_pane(&mut self, index: usize, from_loading: bool, wish: WantsPermission, now: Instant) {
        let WantsPermission { number, ask, .. } = wish;
        let t = self.tabs.get(index);
        let page = t.and_then(|t| if from_loading { t.loading.as_ref().map(|l| l.page.id) } else { t.shown.as_ref().map(|s| s.page.id) });
        let copied = match &ask {
            PermissionAsk::WriteClipboard(_) | PermissionAsk::WriteRich(_) if !from_loading => self.copy_for(index, &ask, now),
            _ => false,
        };
        let answer = if copied { Some(String::new()) } else { page.and_then(|page| self.clipboard_for(page, ask)) };
        self.answer_wish(index, from_loading, number, answer);
    }

    /// Whether the user has just used the page with this number here. Asked once for each time.
    pub(super) fn pane_was_used(&mut self, page: PageId, now: Instant) -> bool {
        let of = |b: &Browser| b.shown().is_some_and(|s| s.page.id == page);
        self.panes.browsers().find(|b| of(b)).is_some_and(|b| {
            let index = b.active;
            b.just_used(index, now)
        })
    }

    // ----- the buttons -----

    /// The buttons follow what the extensions say.
    pub(super) fn tend_buttons(&mut self, all: Vec<Button>) {
        if all.iter().eq(self.panes.buttons.iter().map(|s| &s.button)) {
            return;
        }
        let there = if all.is_empty() { Vec::new() } else { self.shared.extensions.in_use(self.is_private()) };
        let mut before = std::mem::take(&mut self.panes.buttons);
        for button in all {
            let same = before.iter().position(|b| b.button.extension == button.extension && b.button.icon == button.icon);
            let icon = match same {
                Some(at) => before.swap_remove(at).icon,
                None => {
                    let e = there.iter().find(|e| e.id == button.extension);
                    let file = e.zip(button.icon.as_ref()).and_then(|(e, name)| e.file(name));
                    file.filter(|f| f.len() <= MOST_ICON).map(|f| ui::Icon::File(Arc::from(f)))
                }
            };
            self.panes.buttons.push(Shown { button, icon });
        }
        self.toolbar_dirty = true;
    }

    /// How many of them there is room for, from the first one.
    fn buttons_seen(&self) -> usize {
        fitting(self.size.0 as f32 / self.scale - self.downloads_room(), self.panes.buttons.len())
    }

    fn downloads_room(&self) -> f32 {
        (usize::from(!self.downloads.is_empty()) + usize::from(self.staged.visible)) as f32 * ui::BUTTON
    }

    /// What is right of the address (CSS px): these buttons and that for downloads.
    pub(super) fn right_room(&self) -> f32 {
        self.downloads_room() + self.buttons_seen() as f32 * ui::BUTTON
    }

    /// For the bar.
    pub(super) fn buttons_state(&self) -> Vec<ui::ExtensionButton> {
        let of = |s: &Shown| ui::ExtensionButton { icon: s.icon.clone(), title: s.button.title.clone(), badge: s.button.badge.clone() };
        self.panes.buttons.iter().take(self.buttons_seen()).map(of).collect()
    }

    /// The button in the bar with this place, where it is, and whether its page is open.
    pub(super) fn buttons_read(&self) -> Vec<(String, Rect, bool, bool)> {
        let width = self.size.0 as f32 / self.scale;
        let of = |(i, s): (usize, &Shown)| {
            let badge = if s.button.badge.is_empty() { String::new() } else { format!(", {}", s.button.badge) };
            let is_open = self.panes.all().any(|p| p.extension == s.button.extension);
            (format!("{}{badge}", s.button.title), ui::extension_place(width, self.right_room(), i), s.button.opens, is_open)
        };
        self.panes.buttons.iter().take(self.buttons_seen()).enumerate().map(of).collect()
    }

    /// The button at a point of the bar.
    pub(super) fn button_at(&self, x: f32, y: f32) -> Option<Zone> {
        let width = self.size.0 as f32 / self.scale;
        let hit = |i: &usize| {
            let r = ui::extension_place(width, self.right_room(), *i);
            (r.x..r.right()).contains(&x) && (r.y..r.bottom()).contains(&y)
        };
        (0..self.buttons_seen()).find(hit).map(Zone::Extension)
    }

    fn right_of_button(&self, extension: &str) -> f32 {
        let width = self.size.0 as f32 / self.scale;
        let at = self.panes.buttons.iter().take(self.buttons_seen()).position(|s| s.button.extension == extension);
        at.map_or(width - 8.0, |i| ui::extension_place(width, self.right_room(), i).right())
    }

    /// The user has clicked a button.
    pub(super) fn press_button(&mut self, index: usize, now: Instant) {
        let Some(extension) = self.panes.buttons.get(index).map(|s| s.button.extension.clone()) else { return };
        self.choose_extension(&Item { extension, id: None, label: String::new() }, &Under::default(), now);
    }

    // ----- input -----

    /// The one at a point of the window.
    fn pane_at(&self, x: f32, y: f32) -> Option<Which> {
        let (px, py) = ((x * self.scale) as i32, (y * self.scale) as i32);
        let popup = self.panes.popup.as_ref().filter(|p| p.seen && x >= 0.0);
        if popup.is_some_and(|p| (p.area.x - 1..=p.area.x + p.area.w).contains(&px) && (p.area.y - 1..=p.area.y + p.area.h).contains(&py)) {
            return Some(Which::Popup);
        }
        let beside = self.panes.room > 0 && px >= self.size.0 as i32 - self.panes.room && px < self.size.0 as i32 && y >= self.top();
        beside.then_some(Which::Beside)
    }

    /// A point of the window in one of them.
    fn in_pane(&self, which: Which, (x, y): (f32, f32)) -> (f32, f32) {
        let area = self.panes.at(which).map_or(PxRect::default(), |p| p.area);
        (x - area.x as f32 / self.scale, y - area.y as f32 / self.scale)
    }

    /// The pointer has moved. True if that is for one of them.
    pub(super) fn point_at_panes(&mut self) -> bool {
        let (x, y) = self.pointer;
        if self.panes.is_empty() {
            return false;
        }
        let busy = self.dragging.is_going() || self.row.is_held() || self.marks.is_held() || self.pressed.is_some() || self.selecting || self.bars.is_dragging();
        let above = self.has_menu() || self.list_hit().is_some();
        let which = self.panes.held.or_else(|| if busy || above { None } else { self.pane_at(x, y) });
        let before = std::mem::replace(&mut self.panes.over, which);
        if before != which {
            if let Some(b) = self.panes.browser(before) {
                b.pointer_left();
            }
        }
        let Some(which) = which else { return false };
        if before != Some(which) {
            self.hover_at = None;
            self.leave_page();
            self.toolbar_dirty |= self.hover.take().is_some();
        }
        let (x, y) = self.in_pane(which, (x, y));
        if let Some(b) = self.panes.browser(Some(which)) {
            b.pointer_moved(x, y);
        }
        true
    }

    /// The one under the pointer.
    pub(super) fn pane_over(&mut self) -> Option<&mut Browser> {
        let over = self.panes.over;
        self.panes.browser(over)
    }

    /// The shape of the pointer there.
    pub(super) fn pane_cursor(&self) -> Option<super::Cursor> {
        Some(self.panes.at(self.panes.over?)?.browser.cursor())
    }

    pub(super) fn is_over_pane(&self) -> bool {
        self.panes.over.is_some()
    }

    // A window list owns its pixels even where a pane is underneath. Run
    // the same dismissal and keyboard cleanup without dispatching to it.
    pub(super) fn focus_pane_for_press(&mut self, at: Option<Which>) {
        if at != Some(Which::Popup) {
            self.dismiss(Which::Popup);
        }
        self.panes.keys = at;
    }

    /// A button goes down at the pointer. Returns the pane and whether all is done.
    fn go_to_pane(&mut self) -> (Option<Which>, bool) {
        if self.panes.is_empty() {
            return (None, false);
        }
        let (x, y) = self.pointer;
        let at = self.pane_at(x, y);
        // Pressing the popup's own button closes it without reopening it.
        let own = at != Some(Which::Popup) && self.panes.popup.as_ref().is_some_and(|p| {
            matches!(self.zone_at(x, y), Some(Zone::Extension(i)) if self.panes.buttons.get(i).is_some_and(|b| b.button.extension == p.extension))
        });
        self.focus_pane_for_press(at);
        if own {
            return (None, true);
        }
        if at.is_none() {
            return (None, false);
        }
        self.leave_bars();
        if at == Some(Which::Beside) && self.panes.beside.as_ref().is_some_and(|p| y * self.scale < p.area.y as f32) {
            if x >= self.size.0 as f32 / self.scale - CROSS {
                self.dismiss(Which::Beside);
            }
            return (None, true);
        }
        (at, false)
    }

    /// The primary button went down. True if that was for one of them.
    pub(super) fn press_panes(&mut self, mods: Mods, now: Instant) -> bool {
        let (which, done) = self.go_to_pane();
        let Some(which) = which else { return done };
        self.panes.held = Some(which);
        let (x, y) = self.in_pane(which, self.pointer);
        if let Some(b) = self.panes.browser(Some(which)) {
            b.pointer_moved(x, y);
            b.pointer_pressed(mods, now);
        }
        true
    }

    /// The same for another button: what is done with it there.
    pub(super) fn press_pane_with(&mut self, press: impl FnOnce(&mut Browser)) -> bool {
        let (which, done) = self.go_to_pane();
        let Some(which) = which else { return done };
        self.panes.held = Some(which);
        let (x, y) = self.in_pane(which, self.pointer);
        if let Some(b) = self.panes.browser(Some(which)) {
            b.pointer_moved(x, y);
            press(b);
        }
        true
    }

    /// A button went up. True if it went down in one of them.
    pub(super) fn release_in_pane(&mut self, release: impl FnOnce(&mut Browser)) -> bool {
        let Some(which) = self.panes.held.take() else { return false };
        if let Some(b) = self.panes.browser(Some(which)) {
            release(b);
        }
        if self.has_menu() || self.list_hit().is_some() {
            self.point_at_panes();
        }
        true
    }

    /// The one with the keyboard.
    pub(super) fn pane_with_keys(&mut self) -> Option<&mut Browser> {
        if self.in_field() {
            return None;
        }
        let keys = self.panes.keys;
        self.panes.browser(keys)
    }

    /// A key for one of them. `None` if the window goes on with it.
    pub(super) fn pane_key(&mut self, key: &Key, mods: Mods, again: bool, now: Instant) -> Option<bool> {
        let which = self.panes.keys.filter(|_| !self.in_field())?;
        let Some(b) = self.panes.browser(Some(which)) else {
            self.panes.keys = None;
            return None;
        };
        if is_for_window(key, mods) {
            if which == Which::Popup {
                self.dismiss(which);
                // It closes what is in front.
                return matches!(key, Key::Text(t) if t.eq_ignore_ascii_case("w")).then_some(true);
            }
            return None;
        }
        let open = b.has_menu() || b.asked().is_some() || b.composing.is_some() || b.shown().is_some_and(|s| s.live.popup.is_some());
        if *key == Key::Escape && !open {
            if which == Which::Popup {
                self.dismiss(which);
                return Some(true);
            }
            // Its page hears of it, and the keyboard goes back to that of the tab.
            self.panes.keys = None;
        }
        if let Some(b) = self.panes.browser(Some(which)) {
            if again {
                b.key_again(key, mods, now);
            } else {
                b.key(key, mods, now);
            }
        }
        Some(true)
    }

    /// Where the caret is in the one with the keyboard.
    pub(super) fn pane_caret(&self) -> Option<Rect> {
        let which = self.panes.keys.filter(|_| !self.in_field())?;
        let p = self.panes.at(which)?;
        let r = p.browser.caret();
        Some(Rect::new(r.x + p.area.x as f32 / self.scale, r.y + p.area.y as f32 / self.scale, r.width, r.height))
    }

    pub(super) fn pane_takes_text(&self) -> Option<bool> {
        let which = self.panes.keys.filter(|_| !self.in_field())?;
        Some(self.panes.at(which)?.browser.takes_text())
    }

    // ----- how they look -----

    /// Brings their pictures up to date.
    pub(super) fn draw_panes(&mut self, now: Instant) {
        for which in [Which::Beside, Which::Popup] {
            let Some(mut p) = self.panes.slot(which).take() else { continue };
            if p.seen {
                self.draw_pane(which, &mut p, now);
            }
            *self.panes.slot(which) = Some(p);
        }
    }

    fn draw_pane(&self, which: Which, p: &mut Pane, now: Instant) {
        if p.picture.is_none() || p.browser.needs_frame() || p.browser.moving() {
            // A line of one pixel is around it.
            let (w, h) = p.browser.size;
            let (wide, high) = (w as usize + 2, h as usize + 2);
            let mut pixels = PageVec::new();
            pixels.resize(wide * high, colors::pixel(self.toolbar.colors.edge));
            if let Some(inner) = pixels.get_mut(wide + 1..) {
                p.browser.draw_on(inner, wide, 0, now);
            }
            p.picture = Some(Above::new((0, 0), pixels, wide as u32));
        }
        if let Some(picture) = &mut p.picture {
            picture.at = (p.area.x - 1, p.area.y - 1);
        }
        let key = (self.panes.room, self.scale, self.dark);
        if which == Which::Beside && self.panes.room > 0 && p.header.as_ref().is_none_or(|h| h.1 != key) {
            let (c, width) = (self.toolbar.colors, self.panes.room as f32 / self.scale);
            let mut l = DisplayList::new();
            l.fill_rect(Rect::new(0.0, 0.0, width, HEADER), c.surface);
            l.fill_rect(Rect::new(0.0, 0.0, 1.0, HEADER), c.edge);
            l.push_clip_rect(Rect::new(0.0, 0.0, (width - CROSS).max(0.0), HEADER));
            self.toolbar.text(&mut l, &p.name, ui::TEXT, 12.0, HEADER / 2.0, c.ink);
            l.pop_clip();
            self.toolbar.centered(&mut l, "×", 18.0, Rect::new(width - CROSS, 0.0, CROSS, HEADER), c.ink);
            let (pixels, size) = self.toolbar.picture(&l, width, HEADER, self.scale);
            p.header = Some((Above::new((self.size.0 as i32 - self.panes.room, 0), pixels, size.0), key));
        }
        if let Some((header, _)) = &mut p.header {
            header.at = (self.size.0 as i32 - self.panes.room, self.toolbar_px());
        }
    }

    /// Puts them over the page, but not over the bars.
    pub(super) fn paint_panes(&self, f: &mut Frame) {
        let whole = self.below_bars();
        if self.panes.room > 0 {
            let beside = PxRect::new(self.size.0 as i32 - self.panes.room, whole.y, self.panes.room, whole.h);
            f.fill(beside, whole, colors::pixel(self.toolbar.colors.blank));
            for picture in self.panes.beside.iter().flat_map(|p| p.picture.iter().chain(p.header.iter().map(|h| &h.0))) {
                picture.draw(f, beside);
            }
        }
        if let Some(picture) = self.panes.popup.as_ref().and_then(|p| p.picture.as_ref()) {
            picture.draw(f, whole);
        }
    }

    /// All of the window that is not bars (device px).
    pub(super) fn below_bars(&self) -> PxRect {
        PxRect { w: self.size.0 as i32, ..self.page_area() }
    }

    // ----- for someone who does not see them -----

    /// Those in sight: which it is, whose, where (CSS px), and what the page in it is.
    pub(super) fn panes_read(&self) -> Vec<(Which, String, Rect, &Browser, PxRect)> {
        let by = self.scale;
        let of = |which: Which| {
            let p = self.panes.at(which).filter(|p| p.seen)?;
            let mut r = Rect::new(p.area.x as f32 / by, p.area.y as f32 / by, p.area.w as f32 / by, p.area.h as f32 / by);
            if which == Which::Beside {
                (r.y, r.height) = (r.y - HEADER, r.height + HEADER);
            }
            Some((which, p.name.clone(), r, &*p.browser, p.area))
        };
        [Which::Beside, Which::Popup].into_iter().filter_map(of).collect()
    }

    /// Where the cross of the one beside the page is.
    pub(super) fn cross_of_beside(&self) -> Rect {
        Rect::new(self.size.0 as f32 / self.scale - CROSS, self.top(), CROSS, HEADER)
    }

    /// Somebody does something there, and with that it may get the keyboard.
    pub(super) fn read_pane(&mut self, which: Which, keys: bool) -> Option<&mut Browser> {
        if keys && self.panes.at(which).is_some() {
            self.leave_bars();
            self.panes.keys = Some(which);
        }
        self.panes.browser(Some(which))
    }

    /// What a script of the tests asks: the address, the place (CSS px) and the title of each.
    pub fn panes(&self) -> Vec<(String, Rect, String)> {
        let of = |(_, _, r, b, _): (Which, String, Rect, &Browser, PxRect)| (b.url().to_owned(), r, b.title().to_owned());
        self.panes_read().into_iter().map(of).collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_popup_is_as_large_as_it_says_up_to_the_limits() {
        assert_eq!(popup_size((300.0, 200.0)), (300.0, 200.0));
        assert_eq!(popup_size((1.0, 9000.0)), (25.0, 600.0));
        assert_eq!(popup_size((f32::INFINITY, f32::NAN)), (25.0, 25.0));
        // Below its button, whose right end it has.
        let r = popup_place((300.0, 200.0), (1000.0, 700.0), 74.0, 960.0);
        assert_eq!((r.x, r.y, r.width, r.height), (660.0, 75.0, 300.0, 200.0));
        // It stays in a small window, and off the bars.
        let r = popup_place((800.0, 600.0), (400.0, 300.0), 74.0, 390.0);
        assert!(r.x >= 0.0 && r.right() <= 400.0 && r.y >= 74.0 && r.bottom() <= 300.0);
        let r = popup_place((100.0, 100.0), (20.0, 20.0), 74.0, 0.0);
        assert!(r.width >= 1.0 && r.height >= 1.0);
    }

    #[test]
    fn the_address_keeps_its_room() {
        assert_eq!(fitting(1000.0, 3), 3);
        assert_eq!(fitting(1000.0, 100), MOST_BUTTONS);
        assert_eq!(fitting(300.0, 3), 0);
        assert_eq!((beside_width(1400.0), beside_width(500.0)), (360.0, 250.0));
    }

    #[test]
    fn keys_of_the_window_stay_its_own() {
        let main = if cfg!(target_os = "macos") { Mods { meta: true, ..Mods::default() } } else { Mods { ctrl: true, ..Mods::default() } };
        let of = |t: &str| Key::Text(t.into());
        assert!(is_for_window(&of("t"), main) && is_for_window(&of("W"), main));
        assert!(!is_for_window(&of("t"), Mods::default()) && !is_for_window(&of("c"), main) && !is_for_window(&of("a"), main));
    }
}

#[cfg(test)]
impl Browser {
    // Attach an inline page for synchronous input tests. A host update would
    // remove it because no extension is registered.
    pub(super) fn attach_test_pane(&mut self, mut page: Browser, popup: Option<PxRect>) {
        let now = Instant::now();
        let area = popup.unwrap_or_else(|| self.beside_area());
        let which = if popup.is_some() { Which::Popup } else { Which::Beside };
        page.panes.inside = Some(Inside { extension: "test".into(), wants: None });
        page.set_size((area.w as u32, area.h as u32), self.scale);
        *self.panes.slot(which) = Some(Pane {
            extension: "test".into(),
            name: "Test".into(),
            tab: popup.map(|_| self.tab().unwrap().number.number()),
            own: page.tab().unwrap().number,
            browser: Box::new(page),
            since: now,
            seen: true,
            asked: false,
            area,
            picture: None,
            header: None,
        });
        if which == Which::Popup {
            self.leave_bars();
            self.panes.keys = Some(which);
        } else {
            self.place_beside(now);
        }
    }
}
