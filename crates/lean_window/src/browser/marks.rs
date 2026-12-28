//! Bookmarks in the window: the star beside the address, the bar below it, which is off until the
//! user wants it, and what the list in `about:bookmarks` lets him do. The menus are in
//! `menu/marks.rs`. All windows show the same, also private ones; see `Shared::home`.

use std::time::Instant;

use lean_paint::Rect;
use lean_shell::session::Navigation;
use lean_style::Url;

use super::menu::brief;
use super::{Browser, Kind};
use crate::bookmarks::{Bookmark, Spot, Stand};
use crate::input::Key;
use crate::settings::{EDIT_BOOKMARK, FORM};
use crate::ui::{self, Marked, Zone};
use crate::urlbar::encode_query;

/// Most entries of the bar, whatever room there is.
const MOST: usize = 100;
/// The most width of one (CSS px), and of the button for the rest.
const WIDEST: f32 = 160.0;
const MORE: f32 = 28.0;
/// Between two of them.
const GAP: f32 = 2.0;
/// One is dragged once the pointer has gone so far with it,
const LOOSE: f32 = 6.0;
/// and stays where it was if it is let go of so far from the bar.
const AWAY: f32 = 40.0;

/// What an entry of the bar leads to.
#[derive(Clone, Debug, PartialEq)]
pub(super) enum Leads {
    Page(String),
    Folder(String),
}

impl Leads {
    fn spot(&self) -> Spot<'_> {
        match self {
            Leads::Page(url) => Spot::Page(url),
            Leads::Folder(name) => Spot::Folder(name),
        }
    }
}

/// The button is down on an entry.
struct Held {
    /// Where that is by now.
    index: usize,
    from: f32,
    /// It goes with the pointer.
    loose: bool,
    /// Its page is to be opened behind this one.
    behind: bool,
}

#[derive(Default)]
pub(super) struct State {
    /// The bar is there.
    pub(super) on: bool,
    /// The bookmarks and the width that it was made for.
    made: Option<(u64, f32)>,
    /// What is in it, and what each leads to; the button for the rest comes last.
    pub(super) shown: Vec<Marked>,
    pub(super) leads: Vec<Leads>,
    held: Option<Held>,
}

impl State {
    /// The button is down on one of them.
    pub(super) fn is_held(&self) -> bool {
        self.held.is_some()
    }

    /// Moves the entry at `from` to where the pointer has it among the others, and returns its
    /// new place.
    fn carry(&mut self, from: usize, x: f32) -> usize {
        let count = self.leads.len().min(self.shown.len());
        if from >= count {
            return from;
        }
        let mut left = self.shown[0].area.x;
        let mut to = 0;
        // As they would stand without it, so that it does not matter where it is now.
        for m in self.shown[..count].iter().enumerate().filter(|(i, _)| *i != from).map(|(_, m)| m) {
            to += usize::from(left + m.area.width / 2.0 < x);
            left += m.area.width + GAP;
        }
        if to != from {
            let mut left = self.shown[0].area.x;
            let (mark, lead) = (self.shown.remove(from), self.leads.remove(from));
            self.shown.insert(to, mark);
            self.leads.insert(to, lead);
            for (i, m) in self.shown[..count].iter_mut().enumerate() {
                (m.area.x, m.zone) = (left, Zone::Mark(i));
                left += m.area.width + GAP;
            }
        }
        to
    }
}

/// What a bookmark is called.
pub(super) fn name_of(b: &Bookmark) -> String {
    let name = brief(&b.title);
    if name.is_empty() { brief(b.url.split_once("://").map_or(&b.url, |(_, rest)| rest)) } else { name }
}

impl Browser {
    /// The native window can be full screen before a page asks to fill it.
    pub fn set_window_fullscreen(&mut self, full: bool, now: Instant) {
        if self.window_full != full {
            self.window_full = full;
            self.revealed = false;
            self.tend_toolbar(now);
        }
    }

    /// The system menu may cover the top edge before the pointer reaches us.
    pub fn reveal_toolbar(&mut self, on: bool, now: Instant) {
        if self.window_full && self.auto_hide && self.revealed != on {
            self.revealed = on;
            self.tend_toolbar(now);
        }
    }

    pub(super) fn toggle_toolbar(&mut self, now: Instant) {
        self.auto_hide = !self.auto_hide;
        self.revealed = false;
        self.tend_toolbar(now);
    }

    pub(super) fn tend_toolbar(&mut self, now: Instant) {
        // Keep the origin and exit control visible in page full screen.
        let hide = self.window_full
            && self.auto_hide
            && !self.revealed
            && self.full.is_none()
            && !self.focused
            && self.find.is_none()
            && self.bar_question().is_none()
            && !self.has_menu();
        if self.toolbar_hidden != hide {
            self.toolbar_hidden = hide;
            self.hover = None;
            self.set_size(self.size, self.scale);
            self.lay_out_again(now);
        }
    }

    /// Where the page begins, below the bars (CSS px).
    pub fn top(&self) -> f32 {
        if self.is_pane() || self.toolbar_hidden {
            return 0.0;
        }
        ui::HEIGHT + if self.marks.on { ui::MARKS } else { 0.0 }
    }

    /// Follows what this window or another one has changed.
    pub(super) fn tend_marks(&mut self, now: Instant) {
        let (on, revision, zoom) = {
            let store = self.home_store();
            (
                store.settings.bookmark_bar,
                store.bookmarks.revision(),
                store.settings.default_zoom,
            )
        };
        if self.default_zoom != zoom {
            self.default_zoom = zoom;
            self.follow_zoom(now);
        }
        let width = self.size.0 as f32 / self.scale;
        if self.marks.on != on {
            self.marks = State { on, ..State::default() };
            self.set_size(self.size, self.scale);
            self.lay_out_again(now);
        }
        if self.marks.made == Some((revision, width)) {
            return;
        }
        (self.marks.shown, self.marks.leads) = if on { self.stand_in_row(width) } else { Default::default() };
        (self.marks.made, self.marks.held) = (Some((revision, width)), None);
        self.toolbar_dirty = true;
    }

    /// What there is room for in the bar.
    fn stand_in_row(&self, width: f32) -> (Vec<Marked>, Vec<Leads>) {
        let (mut shown, mut leads, mut x) = (Vec::new(), Vec::new(), 8.0);
        let store = self.home_store();
        let all = store.bookmarks.bar();
        for stand in &all {
            let (label, to) = match stand {
                Stand::Page(b) => (name_of(b), Leads::Page(b.url.clone())),
                Stand::Folder(name) => (format!("{} \u{25be}", brief(name)), Leads::Folder((*name).to_owned())),
            };
            let wide = (self.toolbar.width_of(&label) + 16.0).min(WIDEST);
            let rest = if shown.len() + 1 < all.len() { MORE } else { 0.0 };
            if x + wide + rest > width - 8.0 || shown.len() >= MOST {
                break;
            }
            shown.push(Marked { label, area: Rect::new(x, ui::HEIGHT + 2.0, wide, ui::MARKS - 5.0), zone: Zone::Mark(shown.len()) });
            leads.push(to);
            x += wide + GAP;
        }
        if shown.len() < all.len() {
            let area = Rect::new((width - 8.0 - MORE).max(0.0), ui::HEIGHT + 2.0, MORE, ui::MARKS - 5.0);
            shown.push(Marked { label: "\u{bb}".into(), area, zone: Zone::MoreMarks });
        }
        (shown, leads)
    }

    /// What of the bar is at a point.
    pub(super) fn mark_at(&self, x: f32, y: f32) -> Option<Zone> {
        let hit = |m: &&Marked| (m.area.x..m.area.right()).contains(&x) && (m.area.y..m.area.bottom()).contains(&y);
        self.marks.shown.iter().find(hit).map(|m| m.zone)
    }

    /// The one under the pointer.
    pub(super) fn hovered_mark(&self) -> Option<usize> {
        match self.mark_at(self.pointer.0, self.pointer.1)? {
            Zone::Mark(i) => Some(i),
            _ => None,
        }
    }

    /// Whether a point is in the bar.
    pub(super) fn in_marks(&self, y: f32) -> bool {
        self.marks.on && self.fullscreen().is_none() && (ui::HEIGHT..self.top()).contains(&y)
    }

    /// The pages of the bar are opened here, or behind this one; folders have a menu.
    pub(super) fn press_mark(&mut self, index: usize, behind: bool, now: Instant) {
        match self.marks.leads.get(index).cloned() {
            Some(Leads::Page(url)) if behind => self.open_tab(&url, true, now),
            Some(Leads::Page(url)) => self.navigate(&url, now),
            Some(Leads::Folder(name)) => {
                let x = self.marks.shown.get(index).map_or(0.0, |m| m.area.x);
                self.open_folder_menu(&name, x);
            }
            None => {}
        }
    }

    // ----- another order -----

    /// The button went down on an entry. What that leads to comes when it goes up.
    pub(super) fn hold_mark(&mut self, index: usize, behind: bool) {
        self.marks.held = Some(Held { index, from: self.pointer.0, loose: false, behind });
    }

    /// The pointer has moved; true if an entry goes with it.
    pub(super) fn carry_mark(&mut self) -> bool {
        let x = self.pointer.0;
        let Some(held) = &mut self.marks.held else { return false };
        held.loose |= (x - held.from).abs() > LOOSE;
        if !held.loose {
            return false;
        }
        let from = held.index;
        let to = self.marks.carry(from, x);
        if let Some(held) = self.marks.held.as_mut().filter(|_| to != from) {
            held.index = to;
            (self.hover, self.toolbar_dirty) = (Some(Zone::Mark(to)), true);
        }
        true
    }

    /// They stand as before.
    fn undo_marks(&mut self) {
        self.marks.held = None;
        self.marks.made = None;
        self.dirty = true;
    }

    /// Escape has an entry stay where it was. Returns whether the key was for that.
    pub(super) fn mark_key(&mut self, key: &Key) -> bool {
        let stays = *key == Key::Escape && self.marks.held.as_ref().is_some_and(|h| h.loose);
        if stays {
            self.undo_marks();
        }
        stays
    }

    /// The button went up. Returns whether it was down on an entry.
    pub(super) fn let_go_of_mark(&mut self, now: Instant) -> bool {
        let Some(held) = self.marks.held.take() else { return false };
        if !held.loose {
            if self.hovered_mark() == Some(held.index) {
                self.press_mark(held.index, held.behind, now);
            }
            return true;
        }
        let near = (ui::HEIGHT - AWAY..self.top() + AWAY).contains(&self.pointer.1);
        let kept = {
            let leads = &self.marks.leads;
            let mut store = self.home_store();
            // Another window may have changed them just now.
            let same = self.marks.made.is_some_and(|m| m.0 == store.bookmarks.revision());
            let hidden = store.bookmarks.bar().get(leads.len()).map(|s| match s {
                Stand::Page(b) => Leads::Page(b.url.clone()),
                Stand::Folder(name) => Leads::Folder((*name).to_owned()),
            });
            let next = leads.get(held.index + 1).or(hidden.as_ref()).map(Leads::spot);
            let what = leads.get(held.index).filter(|_| near && same).map(Leads::spot);
            let done = what.is_some_and(|what| store.bookmarks.put_before(what, next));
            done.then(|| store.keep_bookmarks(self.home_profile()))
        };
        // Also if nothing has changed.
        self.undo_marks();
        if kept == Some(false) {
            self.tell("Moved until this window closes".into());
        }
        if kept.is_some() {
            (self.waker)();
        }
        true
    }

    // ----- the star -----

    /// The page in front, if it can be a bookmark and there is a star for it.
    fn starred(&self) -> Option<&str> {
        let free = !self.focused && self.find.is_none() && self.bar_question().is_none();
        let url = self.shown().filter(|s| free && !s.info.failed)?.info.url.as_str();
        ["http://", "https://"].iter().any(|s| url.starts_with(s)).then_some(url)
    }

    /// Whether the page in front is a bookmark, if it can be one.
    pub(super) fn star(&self) -> Option<bool> {
        self.starred().map(|url| self.home_store().bookmarks.contains(url))
    }

    /// How much of the address field the star takes.
    pub(super) fn star_room(&self) -> f32 {
        let width = self.size.0 as f32 / self.scale - self.right_room();
        if self.starred().is_some() { ui::star_room(width) } else { 0.0 }
    }

    /// A page that is no bookmark becomes one. For one that is there is a menu.
    pub(super) fn press_star(&mut self) {
        if self.starred().is_some() {
            self.bookmark_page();
        }
    }

    pub(super) fn bookmark_tabs(&mut self) {
        let (added, folder, kept, german) = {
            let mut store = self.home_store();
            let german = store.german;
            let marks = &mut store.bookmarks;
            let folder = marks.fresh_folder(if german { "Offene Tabs" } else { "Open tabs" });
            let before = marks.len();
            for tab in &self.tabs {
                marks.add_to_folder(tab.url(), &tab.title(), &folder);
            }
            let added = marks.len() - before;
            (
                added,
                folder,
                added == 0 || store.keep_bookmarks(self.home_profile()),
                german,
            )
        };
        let note = match (german, kept) {
            (true, false) => " (nur vorübergehend)",
            (false, false) => " (temporary)",
            _ => "",
        };
        self.tell(format!("{folder}: {added}{note}"));
        (self.waker)();
    }

    // ----- changes -----

    /// Shows the bar in all windows, or no more.
    pub(super) fn show_marks(&mut self, on: bool) {
        let kept = {
            let mut store = self.home_store();
            store.settings.bookmark_bar = on;
            store.keep_settings(self.home_profile())
        };
        if !kept {
            self.tell("Set until this window closes".into());
        }
        (self.waker)();
    }

    pub(super) fn drop_mark(&mut self, url: &str) {
        let kept = {
            let mut store = self.home_store();
            store.bookmarks.remove(url).then(|| store.keep_bookmarks(self.home_profile()))
        };
        if let Some(kept) = kept {
            self.tell(if kept { "Bookmark removed" } else { "Bookmark removed (until this window closes)" }.into());
            (self.waker)();
        }
    }

    /// Shows the page where the user changes a bookmark.
    pub(super) fn edit_mark(&mut self, url: &str, now: Instant) {
        self.open_tab(&format!("{EDIT_BOOKMARK}{}", encode_query(url)), false, now);
    }

    /// Takes the links and the form of `about:bookmarks`, as `from_settings` does. Returns
    /// whether it was that.
    pub(super) fn from_marks(&mut self, index: usize, from_loading: bool, to: &Navigation, now: Instant) -> bool {
        if from_loading || to.touched.is_none() || !to.url.starts_with(FORM) {
            return false;
        }
        let ours = self.tabs.get(index).is_some_and(|t| {
            let shown = t.shown.as_ref().is_some_and(|s| s.info.url == "about:bookmarks" || s.info.url.starts_with(EDIT_BOOKMARK));
            shown && t.history.current().is_some_and(|e| e.initiator.is_none())
        });
        let Some(url) = Url::parse(&to.url).ok().filter(|_| ours) else { return false };
        let pairs: Vec<(String, String)> = url.query_pairs().take(8).map(|(k, v)| (k.into_owned(), v.trim().to_owned())).collect();
        let of = |key: &str| pairs.iter().find(|p| p.0 == key).map(|p| p.1.as_str());
        if let Some(on) = of("bookmark-bar") {
            self.show_marks(on == "on");
            self.reload_tab(index, false, now);
        } else if let Some(url) = of("remove-bookmark") {
            self.drop_mark(url);
            self.reload_tab(index, false, now);
        } else if let Some(url) = of("edit-bookmark") {
            self.load(index, Navigation::to(format!("{EDIT_BOOKMARK}{}", encode_query(url))), Kind::New, now);
        } else if let Some(was) = of("change-bookmark") {
            let new = |key| of(key).unwrap_or("");
            let kept = {
                let mut store = self.home_store();
                let done = store.bookmarks.change(was, new("url"), new("title"), new("folder"));
                done.then(|| store.keep_bookmarks(self.home_profile()))
            };
            match kept {
                Some(kept) => {
                    self.tell(if kept { "Bookmark saved" } else { "Bookmark changed until this window closes" }.into());
                    (self.waker)();
                    self.load(index, Navigation::to("about:bookmarks"), Kind::Replace, now);
                }
                // What was typed stays there.
                None => self.tell("That is no web address, or another bookmark has it".into()),
            }
        } else {
            self.load(index, Navigation::to("about:bookmarks"), Kind::Replace, now);
        }
        true
    }
}

#[test]
fn the_toolbar_returns_at_the_edge_and_outside_full_screen() {
    let now = Instant::now();
    let mut b = Browser::new(
        Default::default(),
        (600, 400),
        1.0,
        std::sync::Arc::new(|| {}),
    );
    b.focused = false;
    b.toggle_toolbar(now);
    assert_eq!(b.top(), ui::HEIGHT);
    b.set_window_fullscreen(true, now);
    assert_eq!(b.page_area().y, 0);
    b.pointer_moved(40.0, 1.0);
    assert_eq!(b.top(), ui::HEIGHT);
    b.pointer_moved(40.0, 300.0);
    assert_eq!(b.top(), 0.0);
    b.set_window_fullscreen(false, now);
    assert_eq!(b.top(), ui::HEIGHT);
}
