//! The tab strip, the toolbar and the debug panel, drawn by the engine.
//!
//! Lengths are CSS px. The result is kept as pixels and drawn again only when
//! something on it changes.

use std::sync::Arc;

use lean_mem::PageVec;
use lean_ipc::icon::SIDE;
use lean_paint::{
    render, BoxShadow, Color, CornerRadii, DisplayList, FontContext, FontFamily, FontRequest, GenericFamily,
    ImageId, ImageStore, Point, Rect, Sampling,
};
use lean_shell::session::{Found, FullscreenName};

use crate::browser::Answer;
use crate::colors::{self, Colors, NOTICE, ON_NOTICE, PANEL};
use crate::downloads::{Act, Row};
use crate::tiles::{new_id, to_argb, Image};
use crate::urlbar::LineEdit;

mod cards;
#[cfg(any(test, feature = "rune-ui"))]
mod chrome;
#[cfg(feature = "rune-ui")]
mod rune;
pub(crate) use cards::{card_height, card_part, card_rect, CardPart, CardView, CARD};

/// Height of the tab strip.
pub const TABS: f32 = 34.0;
/// Height of the toolbar below it.
const TOOLBAR: f32 = 40.0;
/// Height of both.
pub const HEIGHT: f32 = TABS + TOOLBAR;

/// Height of the bookmark bar, which is below them if the user wants it.
pub const MARKS: f32 = 28.0;

/// Height of an entry in the list of a `<select>`.
pub const ROW: f32 = 26.0;

pub(crate) const TEXT: f32 = 13.0;
pub(crate) const TAB_MIN: f32 = 88.0;
const TAB_MAX: f32 = 220.0;
const NEW_TAB: f32 = 34.0;
/// The width of a pinned tab, and from which on others have a sign of sound that can be clicked.
const PINNED: f32 = 36.0;
const SIGNED: f32 = 84.0;
/// Width of a button of the toolbar.
pub(crate) const BUTTON: f32 = 32.0;
pub(crate) const URL_X: f32 = 8.0 + 4.0 * BUTTON + 8.0;

/// Says so in words, at the end of the address.
const PRIVATELY: &str = "Private";

const ESCAPE: &str = "fills the screen. Press Esc to leave.";

/// Something that can be clicked.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Zone {
    /// The sign of sound of a tab: silences it, or no more.
    Sound(usize),
    /// The group heading at its first tab.
    Group(usize),
    /// A tab.
    Tab(usize),
    /// The cross on a tab.
    CloseTab(usize),
    /// The plus after the last tab.
    NewTab,
    /// Searches this profile’s open tabs.
    SearchTabs,
    /// Back.
    Back,
    /// Forward.
    Forward,
    /// Reload, or stop while loading.
    Reload,
    /// Permissions of the current origin.
    Site,
    /// The address field.
    UrlBar,
    /// Opens the list of downloads.
    Downloads,
    /// Controls playback in any tab.
    Media,
    /// The star at the end of the address: the page is a bookmark, or becomes one.
    Star,
    /// A page or a folder in the bookmark bar.
    Mark(usize),
    /// The rest of them, for which there is no room.
    MoreMarks,
    /// The button of an extension, right of the address.
    Extension(usize),
}

/// The button of an extension.
#[derive(Clone)]
pub struct ExtensionButton {
    /// Its picture; without one there is a letter.
    pub icon: Option<Icon>,
    /// What it is called.
    pub title: String,
    /// A few letters on it.
    pub badge: String,
}

/// Whether a tab is heard.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Sound {
    /// Nothing plays.
    #[default]
    None,
    /// It is heard.
    On,
    /// The user has silenced it.
    Muted,
    /// It sees the user.
    Camera,
    /// It hears him.
    Microphone,
    /// Both.
    Both,
    /// It sees what the user shares of the screen, and maybe more.
    Screen,
}

/// The tabs in the row.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct TabRow {
    /// How many.
    pub tabs: usize,
    /// How many of them are pinned; those come first.
    pub pinned: usize,
}

impl From<usize> for TabRow {
    fn from(tabs: usize) -> TabRow {
        TabRow { tabs, pinned: 0 }
    }
}

/// Something in the bookmark bar.
pub struct Marked {
    /// What is written there.
    pub label: String,
    /// Where it is in the window.
    pub area: Rect,
    /// What it is.
    pub zone: Zone,
}

/// The picture of a tab.
#[derive(Clone)]
pub enum Icon {
    /// A file, which is decoded here: of a page in this process.
    File(Arc<[u8]>),
    /// [`lean_ipc::icon::Icon`], for one in a process of its own.
    Pixels(Arc<[u8]>),
}

impl Icon {
    /// Whether it is the same one, not one that looks like it.
    fn is(&self, other: &Icon) -> bool {
        match (self, other) {
            (Icon::File(a), Icon::File(b)) | (Icon::Pixels(a), Icon::Pixels(b)) => Arc::ptr_eq(a, b),
            _ => false,
        }
    }
}

/// Extra information for each visible slot of the tab strip.
#[derive(Clone, Copy, Default)]
pub struct Decoration {
    /// This slot folds a group.
    pub header: bool,
    /// Group colour, if any.
    pub color: Option<u8>,
    /// Part of the selection.
    pub selected: bool,
}

/// Menu names and colours of tab groups.
pub(crate) const GROUP_COLORS: &[(&str, &str, [u8; 3])] = &[
    ("Grey", "Grau", [95, 99, 104]),
    ("Blue", "Blau", [25, 99, 195]),
    ("Red", "Rot", [191, 44, 35]),
    ("Yellow", "Gelb", [166, 112, 0]),
    ("Green", "Grün", [21, 117, 55]),
    ("Pink", "Rosa", [187, 39, 114]),
    ("Purple", "Lila", [127, 54, 194]),
    ("Cyan", "Türkis", [0, 115, 135]),
    ("Orange", "Orange", [184, 75, 0]),
];

/// What the toolbar shows.
pub struct State<'a> {
    /// Where the tabs begin and end.
    pub ends: Ends,
    /// Tab titles.
    pub tabs: &'a [String],
    /// Selection and grouping in the same order.
    pub decorations: &'a [Decoration],
    /// How many of them are pinned; those come first.
    pub pinned: usize,
    /// Whether each is heard.
    pub sounds: &'a [Sound],
    /// Their pictures, as image files.
    pub icons: &'a [Option<Icon>],
    /// Index of the active tab.
    pub active: usize,
    /// There is a page to go back to.
    pub back: bool,
    /// There is a page to go forward to.
    pub forward: bool,
    /// The active tab is loading.
    pub loading: bool,
    /// The address field.
    pub edit: &'a LineEdit,
    /// It has the keyboard focus.
    pub focused: bool,
    /// What the pointer is over.
    pub hover: Option<Zone>,
    /// There are downloads to list.
    pub downloads: bool,
    /// There are media sessions to control.
    pub media: bool,
    /// The user looks for text in the page: this is in place of the address.
    pub find: Option<FindState<'a>>,
    /// The host of the document that fills the screen. That is all there is
    /// to see then, and the way out.
    pub full: Option<&'a FullscreenName>,
    /// The size of the page in percent, for a moment after it has changed.
    pub zoom: Option<u32>,
    /// On-device translation action in the address field.
    pub translation: Option<&'a str>,
    /// How many files of the page the blocker has refused, and whether it is off for the site.
    pub refused: Option<(u32, bool)>,
    /// The question to the user, beside the address.
    pub asks: Option<&'a Asks>,
    /// The window keeps nothing.
    pub private: bool,
    /// Whether the page is a bookmark, if it can be one.
    pub star: Option<bool>,
    /// The bookmark bar, if there is one.
    pub marks: Option<&'a [Marked]>,
    /// The buttons of extensions for which there is room.
    pub extensions: &'a [ExtensionButton],
}

/// A question to the user.
pub enum Asks {
    /// Whether to save a password.
    Password(AskState),
    /// Save this submitted address, in the language of the window.
    Address(String, bool),
    /// Whether a page may do something.
    Permission(WishState),
}

/// Room that a question leaves for the end of an origin, or else it is said in fewer words.
const LEAST_SITE: f32 = 100.0;

/// Where a question begins, right of the address. `width` is without what is right of both.
pub(crate) fn question_x(width: f32) -> f32 {
    let field = (width - 8.0 - URL_X).max(0.0);
    URL_X + (field * 0.3).min(220.0) + 6.0
}

/// The part of an address that says who it belongs to.
fn site_of(address: &str) -> &str {
    let host = address.find("://").map_or(0, |i| i + 3);
    let end = address[host..].find(['/', '?', '#']).map_or(address.len(), |i| host + i);
    &address[..end]
}

/// What there is to say about a password that was sent.
pub struct AskState {
    /// It is to replace the one that there is with this name.
    pub update: bool,
    /// The user name, in one line.
    pub name: String,
    /// The origin it was sent from.
    pub origin: String,
    /// The page there is now has another one, so that this one has to be said.
    pub elsewhere: bool,
}

/// The question whether a page may do something.
pub struct WishState {
    /// Whether to label the answers in German.
    pub german: bool,
    /// Its origin.
    pub origin: String,
    /// The rest of the sentence.
    pub wants: String,
    /// The same where there is little room.
    pub short: String,
}

pub(crate) fn address_labels(german: bool) -> (&'static str, &'static str) {
    if german { ("Ja", "Nein") } else { ("Yes", "No") }
}

pub(crate) fn address_room(width: f32) -> f32 {
    (wish_answers(width)[0].2 - question_x(width) - 18.0).max(0.0)
}

impl WishState {
    pub(crate) fn answers(&self, width: f32) -> [(bool, &'static str, f32, f32); 2] {
        let mut answers = wish_answers(width);
        if self.german {
            answers[0].1 = "Erlauben";
            answers[1].1 = "Blockieren";
        }
        answers
    }
}

/// The answers to that, from where to where they are.
pub(crate) fn wish_answers(width: f32) -> [(bool, &'static str, f32, f32); 2] {
    let end = width - 12.0;
    [(true, "Allow", end - 130.0, end - 68.0), (false, "Block", end - 62.0, end)]
}

/// The answer at a place in the address field: whether the page may. `width` is without what
/// is right of the field.
pub(crate) fn wish_answer_at(width: f32, x: f32) -> Option<bool> {
    wish_answers(width).into_iter().find(|a| (a.2..a.3).contains(&x)).map(|a| a.0)
}

/// The search in the page.
#[derive(Clone, Copy)]
pub struct FindState<'a> {
    /// What the user looks for.
    pub edit: &'a LineEdit,
    /// The keyboard is there.
    pub focused: bool,
    /// How it stands.
    pub found: Found,
}

/// What there is to say about a search.
pub(crate) fn standing(f: &FindState) -> String {
    let more = if f.found.more { "+" } else { "" };
    match (f.found.at, f.found.count) {
        _ if f.edit.text().is_empty() => String::new(),
        // Only the first part of a very long page is searched.
        (_, 0) if f.found.more => "Not found in the first part".into(),
        (_, 0) => "Not found".into(),
        (Some(at), n) => format!("{} of {n}{more}", at + 1),
        (None, 1) if !f.found.more => "1 match".into(),
        (None, n) => format!("{n}{more} matches"),
    }
}

/// The answers to the question whether to save a password, from `width` to the left: what
/// each does, its label, and where it begins and ends.
pub(crate) fn answers(width: f32, update: bool) -> [(Answer, &'static str, f32, f32); 3] {
    let end = width - 12.0;
    let (never, wide) = if width - URL_X > 620.0 { ("Never for this site", 140.0) } else { ("Never", 60.0) };
    let (b, a) = (end - wide - 6.0, end - wide - 6.0 - 74.0 - 6.0);
    [
        (Answer::Save, if update { "Update" } else { "Save" }, a - 64.0, a),
        (Answer::NotNow, "Not now", b - 74.0, b),
        (Answer::Never, never, end - wide, end),
    ]
}

/// The middle of the button with this label, for scripts: of the question whether to save a
/// password, which may be to `update` one, or of the other one.
pub(crate) fn answer_place(width: f32, update: Option<bool>, label: &str) -> Option<(f32, f32)> {
    let named = |all: &[(&str, f32, f32)]| all.iter().find(|a| a.0 == label).map(|a| ((a.1 + a.2) / 2.0, (TABS + HEIGHT) / 2.0));
    match update {
        Some(update) => named(&answers(width, update).map(|a| (a.1, a.2, a.3))),
        None => named(&wish_answers(width).map(|a| (a.1, a.2, a.3))),
    }
}

/// The answer at a point of the question. `width` is without what is right of it.
pub(crate) fn answer_at(width: f32, x: f32) -> Option<Answer> {
    answers(width, false).into_iter().find(|a| (a.2..a.3).contains(&x)).map(|a| a.0)
}

/// Whether the button that ends the search is at a point. `width` is without
/// what is right of the field.
pub(crate) fn on_end_of_find(width: f32, x: f32, y: f32) -> bool {
    (TABS..HEIGHT).contains(&y) && (width - 8.0 - 28.0..width - 8.0).contains(&x)
}

/// Room for what the blocker says at the end of the address field.
pub(crate) const REFUSALS: f32 = 104.0;

/// Whether a place in the address field is there. `width` is without what is right of the field.
pub(crate) fn on_refusals(width: f32, x: f32) -> bool {
    width - 8.0 - URL_X > 2.0 * REFUSALS && (width - 8.0 - REFUSALS..width - 8.0).contains(&x)
}

/// Room for the star at the end of the address field, and the least width of a field with one.
const STAR: (f32, f32) = (28.0, 160.0);

/// How much of the address field the star takes. `width` is without what is right of the field.
pub(crate) fn star_room(width: f32) -> f32 {
    if width - 8.0 - URL_X > STAR.1 { STAR.0 } else { 0.0 }
}

/// Where the tabs begin, and how much of the strip is left behind the last thing in it.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Ends {
    /// From the left end of the window.
    pub left: f32,
    /// From the right one.
    pub right: f32,
    /// Horizontal offset of the tabs in CSS pixels.
    pub scroll: f32,
}

/// So much of the strip is always free, to move the window with, if that has no other bar.
const FREE: f32 = 60.0;

impl Default for Ends {
    /// Those of a strip under the bar of the system.
    fn default() -> Ends {
        Ends {
            left: 4.0,
            right: 4.0,
            scroll: 0.0,
        }
    }
}

impl Ends {
    /// Those of a strip that is the bar of the window, whose buttons take so much of it at the
    /// left or at the right.
    pub fn beside(left: f32, right: f32) -> Ends {
        Ends {
            left: left.max(4.0),
            right: right.max(0.0) + FREE,
            scroll: 0.0,
        }
    }

    fn limit(self, width: f32) -> f32 {
        (width - self.right - 2.0 * NEW_TAB).max(self.left)
    }

    fn buttons(self, width: f32, row: TabRow) -> f32 {
        self.tab(width, row, row.tabs).0.min(self.limit(width))
    }

    pub(crate) fn shift(&mut self, width: f32, row: TabRow, delta: f32, reveal: Option<usize>) {
        let right = self.limit(width);
        let max = (self.tab(width, row, row.tabs).0 + self.scroll - right).max(0.0);
        let by = reveal.map_or(delta, |i| {
            let (x, w) = self.tab(width, row, i);
            (x + w - right).max(0.0).min(x - self.left)
        });
        self.scroll = (self.scroll + by).clamp(0.0, max);
    }

    /// The width of a pinned one, and of another.
    fn tab_widths(self, width: f32, row: TabRow) -> (f32, f32) {
        let room = self.limit(width) - self.left;
        let pinned = row.pinned.min(row.tabs);
        let small = PINNED;
        let rest = room - small * pinned as f32;
        (
            small,
            (rest / (row.tabs - pinned).max(1) as f32).clamp(TAB_MIN, TAB_MAX),
        )
    }

    /// Where a tab begins, and how wide it is. The one after the last is where the row ends.
    fn tab(self, width: f32, row: TabRow, index: usize) -> (f32, f32) {
        let (small, wide) = self.tab_widths(width, row);
        let pinned = row.pinned.min(row.tabs);
        if index < pinned {
            (self.left - self.scroll + index as f32 * small, small)
        } else {
            (
                self.left - self.scroll + pinned as f32 * small + (index - pinned) as f32 * wide,
                wide,
            )
        }
    }

    /// The tab at `x`, which may be one that is not there. `None` before the first one.
    fn index_at(self, width: f32, row: TabRow, x: f32) -> Option<usize> {
        let (small, wide) = self.tab_widths(width, row);
        let pinned = row.pinned.min(row.tabs);
        let from = x - self.left + self.scroll;
        let among = (from - pinned as f32 * small) / wide;
        (from >= 0.0).then(|| if among < 0.0 { ((from / small) as usize).min(pinned.saturating_sub(1)) } else { pinned.saturating_add(among as usize) })
    }
}

/// The place in the row of tabs at `x`: the nearest one if there is none.
pub(crate) fn tab_at(width: f32, ends: Ends, row: TabRow, x: f32) -> usize {
    ends.index_at(width, row, x).unwrap_or(0).min(row.tabs.saturating_sub(1))
}

/// The place in the row for a tab that is dropped at `x`: beside the others behind the last.
pub(crate) fn gap_at(width: f32, ends: Ends, row: TabRow, x: f32) -> usize {
    ends.index_at(width, row, x).unwrap_or(0).min(row.tabs)
}

/// What lies at a point of a toolbar `width` wide with `tabs` tabs.
pub fn zone_at(width: f32, ends: Ends, row: impl Into<TabRow>, x: f32, y: f32) -> Option<Zone> {
    let row = row.into();
    if y < 0.0 || x < 0.0 {
        return None;
    }
    if y < TABS {
        if x < ends.left {
            return None;
        }
        let buttons = ends.buttons(width, row);
        if x >= buttons {
            return if x < buttons + NEW_TAB {
                Some(Zone::NewTab)
            } else {
                (x < buttons + 2.0 * NEW_TAB).then_some(Zone::SearchTabs)
            };
        }
        let i = ends.index_at(width, row, x)?;
        if i < row.tabs {
            let (from, w) = ends.tab(width, row, i);
            let close = w >= 60.0 && x - from >= w - 24.0;
            return Some(if close {
                Zone::CloseTab(i)
            } else {
                Zone::Tab(i)
            });
        }
        return None;
    }
    if y >= HEIGHT {
        return None;
    }
    match (x - 8.0) / BUTTON {
        b if b < 0.0 => None,
        b if b < 1.0 => Some(Zone::Back),
        b if b < 2.0 => Some(Zone::Forward),
        b if b < 3.0 => Some(Zone::Reload),
        b if b < 4.0 => Some(Zone::Site),
        _ => (x >= URL_X && x < width - 8.0).then_some(Zone::UrlBar),
    }
}

/// Where a part of the bars is, for those who do not see it. `width` is that of the window,
/// and `downloads` whether the button for them is there.
pub fn place_of(zone: Zone, width: f32, ends: Ends, row: impl Into<TabRow>, downloads: bool) -> Rect {
    let row = row.into();
    let tab = |i| ends.tab(width, row, i);
    let button = |i: f32| Rect::new(8.0 + i * BUTTON + 1.0, TABS + 5.0, 30.0, 30.0);
    match zone {
        Zone::Tab(i) | Zone::Group(i) => Rect::new(tab(i).0, 5.0, tab(i).1, TABS - 5.0),
        Zone::Sound(i) => {
            let (x, w) = tab(i);
            Rect::new(x + w - 42.0, 11.0, if w >= SIGNED { 18.0 } else { 0.0 }, 18.0)
        }
        Zone::CloseTab(i) => Rect::new(tab(i).0 + tab(i).1 - 24.0, 11.0, 18.0, 18.0),
        Zone::SearchTabs => Rect::new(ends.buttons(width, row) + NEW_TAB + 3.0, 5.0, 26.0, 26.0),
        Zone::NewTab => Rect::new(ends.buttons(width, row) + 3.0, 5.0, 26.0, 26.0),
        Zone::Back => button(0.0),
        Zone::Forward => button(1.0),
        Zone::Reload => button(2.0),
        Zone::Site => button(3.0),
        Zone::UrlBar => {
            let end = width - 8.0 - if downloads { BUTTON } else { 0.0 };
            Rect::new(URL_X, TABS + 5.0, (end - URL_X).max(0.0), 30.0)
        }
        Zone::Media => extension_place(width, if downloads { 2.0 * BUTTON } else { BUTTON }, 0),
        Zone::Downloads => Rect::new(width - 3.0 - BUTTON, TABS + 5.0, 30.0, 30.0),
        Zone::Star => {
            let end = width - if downloads { BUTTON } else { 0.0 };
            Rect::new(end - 8.0 - STAR.0, TABS + 5.0, star_room(end), 30.0)
        }
        Zone::Mark(_) | Zone::MoreMarks => Rect::new(0.0, HEIGHT, width, MARKS),
        // See `extension_place`, which knows how many there are.
        Zone::Extension(_) => Rect::new(width - 8.0, TABS + 5.0, 0.0, 30.0),
    }
}

/// Where the button of an extension is. `right` is the room of all buttons right of the address,
/// with that for downloads.
pub(crate) fn extension_place(width: f32, right: f32, index: usize) -> Rect {
    Rect::new(width - 8.0 - right + index as f32 * BUTTON + 5.0, TABS + 5.0, 30.0, 30.0)
}

/// Whether the button for the downloads is at a point.
pub(crate) fn on_downloads(width: f32, x: f32, y: f32) -> bool {
    (TABS..HEIGHT).contains(&y) && (width - 4.0 - BUTTON..width - 4.0).contains(&x)
}

/// Entries of the list of downloads in sight.
pub(crate) const LISTED: usize = 8;
const LIST_WIDTH: f32 = 380.0;
pub(crate) const LIST_ROW: f32 = 46.0;
const LIST_BUTTON: f32 = 76.0;

/// Something in the list of downloads that can be clicked.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ListPart {
    Act(usize, Act),
    Folder,
}

/// The size of the list of downloads.
pub(crate) fn list_size(rows: usize, available: f32) -> (f32, f32) {
    (available.min(LIST_WIDTH), rows.min(LISTED) as f32 * LIST_ROW + 32.0)
}

pub(crate) fn act_rect(row: usize, act: usize, acts: &[Act], panel: f32) -> Rect {
    let width = |a: &Act| {
        if *a == Act::Reveal {
            112.0
        } else {
            LIST_BUTTON
        }
    };
    let left = panel - 8.0 - acts.iter().skip(act).map(width).sum::<f32>();
    Rect::new(
        left,
        row as f32 * LIST_ROW + 10.0,
        acts.get(act).map_or(0.0, width) - 4.0,
        26.0,
    )
}

/// All that lies over a page looks alike: menus, lists of choices, suggestions, downloads, cards.
const PANEL_RADIUS: f32 = 10.0;
/// Buttons and the marked entry on them.
const PART_RADIUS: f32 = 6.0;
/// From the edge of a list to the marked entry, and to the text.
const MARK: f32 = 4.0;
pub(crate) const INSET: f32 = 12.0;
/// How far the shadow of a panel reaches at most.
pub(crate) const SHADE: f32 = 20.0;
const SHADE_DOWN: f32 = 4.0;

/// Only the ends of the outer scanlines can be transparent. Keep their
/// extents from the actual paint, including a possible fallback per list.
#[derive(Default)]
pub(crate) struct PanelClip {
    size: (u32, u32),
    scale: f32,
    edges: [Vec<std::ops::Range<usize>>; 2],
}

impl PanelClip {
    pub(crate) fn record(&mut self, pixels: &[u32], size: (u32, u32), scale: f32) {
        self.size = size;
        self.scale = scale;
        for (side, edges) in self.edges.iter_mut().enumerate() {
            edges.clear();
            let mut rows = pixels.chunks_exact(size.0.max(1) as usize);
            while let Some(row) = if side == 0 { rows.next() } else { rows.next_back() } {
                let painted = |p: &u32| p >> 24 != 0;
                let start = row.iter().position(painted).unwrap_or(row.len());
                let end = row.iter().rposition(painted).map_or(0, |i| i + 1);
                if start == 0 && end == row.len() {
                    break;
                }
                edges.push(start..end);
            }
        }
    }

    pub(crate) fn contains(&self, (w, h): (f32, f32), x: f32, y: f32) -> bool {
        if !(0.0..w).contains(&x) || !(0.0..h).contains(&y) {
            return false;
        }
        let px = |v: f32| (v * self.scale).ceil() as u32;
        if self.size != (px(w), px(h)) || self.scale == 0.0 {
            return true;
        }
        let col = (x * self.scale) as usize;
        let row = (y * self.scale) as usize;
        self.painted(col, row)
    }

    pub(crate) fn contains_pixel(&self, (w, h): (f32, f32), scale: f32, x: f32, y: f32) -> bool {
        let size = ((w * scale).ceil() as u32, (h * scale).ceil() as u32);
        if !(0.0..size.0 as f32).contains(&x) || !(0.0..size.1 as f32).contains(&y) {
            return false;
        }
        self.size != size || self.scale != scale || self.painted(x as usize, y as usize)
    }

    fn painted(&self, col: usize, row: usize) -> bool {
        let bottom = (self.size.1 as usize).saturating_sub(row + 1);
        self.edges[0].get(row).or_else(|| self.edges[1].get(bottom)).is_none_or(|r| r.contains(&col))
    }
}

/// What is at a point of the list.
pub(crate) fn list_part(clip: &PanelClip, rows: &[Row], x: f32, y: f32, width: f32) -> Option<ListPart> {
    let size = list_size(rows.len(), width);
    if !clip.contains(size, x, y) {
        return None;
    }
    let row = (y / LIST_ROW) as usize;
    let Some(r) = rows.get(row).filter(|_| row < LISTED) else {
        return (x < 120.0).then_some(ListPart::Folder);
    };
    let hit = |i: &usize| {
        let b = act_rect(row, *i, &r.acts, size.0);
        (b.x..b.right()).contains(&x) && (b.y..b.bottom()).contains(&y)
    };
    let i = (0..r.acts.len()).find(hit)?;
    Some(ListPart::Act(row, r.acts[i]))
}

/// Draws the toolbar and keeps its pixels.
pub struct Toolbar {
    #[cfg(feature = "rune-ui")]
    rune: Option<rune::Hosts>,
    /// The colours of all that is drawn here.
    pub(crate) colors: &'static Colors,
    fonts: FontContext,
    images: ImageStore,
    /// The tab pictures that are in the store.
    icons: Vec<(Icon, ImageId)>,
    request: FontRequest,
    pixels: PageVec<u32>,
    size: (u32, u32),
    /// Names what is drawn.
    id: u64,
    /// How far the address is scrolled to the left.
    shift: f32,
}

impl Default for Toolbar {
    fn default() -> Self {
        Self::new()
    }
}

fn fit_label(value: &str, room: f32, fits: impl Fn(&str) -> bool) -> String {
    if value.is_empty() || room <= 0.0 {
        return String::new();
    }
    if value.len() <= 4096 && fits(value) {
        return value.to_owned();
    }
    // Measure the suffix together with the prefix. Never split a grapheme
    // or send an unbounded label through repeated layout passes.
    let starts: Vec<_> = lean_paint::graphemes(value)
        .map(|(i, _)| i)
        .take_while(|&i| i <= 4096)
        .collect();
    let label = |i| format!("{}…", &value[..i]);
    let count = starts.partition_point(|&i| fits(&label(i)));
    if count == 0 { String::new() } else { label(starts[count - 1]) }
}

impl Toolbar {
    pub(crate) fn suggestion_label(&self, value: &str, width: f32, _scale: f32) -> String {
        let room = width - 2.0 * INSET;
        #[cfg(feature = "rune-ui")]
        if self.rune.is_some() {
            return rune::fitted_title(value, room, _scale, false);
        }
        fit_label(value, room, |s| self.width_of(s).ceil() <= room)
    }

    /// Nothing is drawn yet.
    pub fn new() -> Self {
        Toolbar {
            #[cfg(feature = "rune-ui")]
            rune: None,
            colors: colors::of(false),
            fonts: FontContext::new(),
            images: ImageStore::new(1 << 20),
            icons: Vec::new(),
            request: FontRequest::new([FontFamily::Generic(GenericFamily::SystemUi)]),
            pixels: PageVec::new(),
            size: (0, 0),
            id: 0,
            shift: 0.0,
        }
    }

    #[cfg(feature = "rune-ui")]
    pub(crate) fn for_window() -> Self {
        Self { rune: Some(Default::default()), ..Self::new() }
    }

    /// The pixels drawn last.
    pub fn pixels(&self) -> Image<'_> {
        Image { pixels: &self.pixels, width: self.size.0, id: self.id }
    }

    /// Their size.
    pub fn size(&self) -> (u32, u32) {
        self.size
    }

    pub(crate) fn width_of(&self, text: &str) -> f32 {
        self.fonts
            .shape(text, &self.request, TEXT)
            .iter()
            .map(|r| r.advance)
            .sum()
    }

    pub(crate) fn text(
        &self,
        list: &mut DisplayList,
        text: &str,
        size: f32,
        x: f32,
        middle: f32,
        color: Color,
    ) {
        let m = self.fonts.primary_metrics(&self.request, size);
        let baseline = (middle + (m.ascent - m.descent) / 2.0).round();
        let mut pen = x;
        for run in self.fonts.shape(text, &self.request, size) {
            list.shaped_run(&run, Point::new(pen, baseline), color, None);
            pen += run.advance;
        }
    }

    pub(crate) fn centered(&self, list: &mut DisplayList, text: &str, size: f32, r: Rect, color: Color) {
        let w: f32 = self
            .fonts
            .shape(text, &self.request, size)
            .iter()
            .map(|r| r.advance)
            .sum();
        self.text(
            list,
            text,
            size,
            r.x + (r.width - w) / 2.0,
            r.y + r.height / 2.0,
            color,
        );
    }

    /// Who fills the screen: always the page, which may cover its frames, and
    /// the outermost frame of somebody else, which may cover those in it. Both
    /// keep their ends if there is little room. The one that has asked is named
    /// too if there is enough.
    fn who(&self, name: &FullscreenName, room: f32) -> String {
        let Some(frame) = &name.frame else { return self.end_of(&name.page, room) };
        if name.asker != name.page && name.asker != *frame {
            let all = format!("{}, with frames of {frame} and {}", name.page, name.asker);
            if self.width_of(&all) <= room {
                return all;
            }
        }
        let of = |page: &str, frame: &str| format!("{page}, with a frame of {frame}");
        let all = of(&name.page, frame);
        if self.width_of(&all) <= room {
            return all;
        }
        let half = (room - self.width_of(&of("", ""))) / 2.0;
        // What one does not need is for the other.
        let (a, b) = (self.width_of(&name.page), self.width_of(frame));
        let page = self.end_of(&name.page, half.max(2.0 * half - b));
        of(&page, &self.end_of(frame, half.max(2.0 * half - a)))
    }

    /// Adds new tab pictures to the store and drops those of no tab.
    fn keep_icons(&mut self, used: &[Option<Icon>]) {
        let images = &self.images;
        self.icons.retain(|(icon, id)| {
            let kept = used.iter().flatten().any(|u| u.is(icon));
            if !kept {
                images.remove(*id);
            }
            kept
        });
        for icon in used.iter().flatten() {
            if !self.icons.iter().any(|(i, _)| i.is(icon)) {
                let added = match icon {
                    Icon::File(bytes) => self.images.add(bytes.clone()),
                    Icon::Pixels(pixels) => self.images.add_premultiplied(SIDE, SIDE, pixels.to_vec()),
                };
                if let Ok(id) = added {
                    self.icons.push((icon.clone(), id));
                }
            }
        }
    }

    /// Draws everything for a window `width` device pixels wide.
    pub fn draw(&mut self, s: &State, width: u32, scale: f32) {
        let c = self.colors;
        let used: Vec<Option<Icon>> = s.icons.iter().cloned().chain(s.extensions.iter().map(|e| e.icon.clone())).collect();
        self.keep_icons(&used);
        let w = width as f32 / scale;
        let mut l = DisplayList::new();
        let high = HEIGHT + if s.marks.is_some() { MARKS } else { 0.0 };
        if let Some(name) = s.full {
            l.fill_rect(Rect::new(0.0, 0.0, w, high), NOTICE);
            let name = self.who(name, w - 32.0);
            self.centered(&mut l, &name, TEXT, Rect::new(0.0, 12.0, w, 22.0), ON_NOTICE);
            self.centered(&mut l, ESCAPE, TEXT, Rect::new(0.0, 38.0, w, 22.0), ON_NOTICE);
            return self.keep(&l, width, high, scale);
        }
        let (strip, ink, hover) = if s.private { (c.private, c.on_private, c.private_hover) } else { (c.strip, c.ink, c.hover) };
        #[cfg(feature = "rune-ui")]
        let layer = self.rune_bar(s, width, scale).or_else(|| {
            self.report_fallback("toolbar");
            None
        });
        #[cfg(not(feature = "rune-ui"))]
        let layer: Option<ImageId> = None;
        if let Some(id) = layer {
            l.image(id, Rect::new(0.0, 0.0, w, HEIGHT), None, Sampling::default());
        } else {
            l.fill_rect(Rect::new(0.0, 0.0, w, TABS), strip);
            l.fill_rect(Rect::new(0.0, TABS, w, TOOLBAR), c.surface);
        }
        if let Some(marks) = s.marks {
            self.marks(&mut l, marks, s.hover, w);
        }

        let row = TabRow { tabs: s.tabs.len(), pinned: s.pinned };
        let end = s.ends.limit(w);
        l.push_clip_rect(Rect::new(s.ends.left, 0.0, end - s.ends.left, TABS));
        for (i, title) in s.tabs.iter().enumerate() {
            let (from, tw) = s.ends.tab(w, row, i);
            if from + tw <= s.ends.left || from >= end {
                continue;
            }
            let r = Rect::new(from, 5.0, tw, TABS - 5.0);
            let over = matches!(s.hover, Some(Zone::Tab(h) | Zone::Sound(h) | Zone::CloseTab(h)) if h == i);
            let radii = CornerRadii {
                bottom_left: (0.0, 0.0),
                bottom_right: (0.0, 0.0),
                ..CornerRadii::uniform(8.0f32.min(tw / 2.0))
            };
            let decoration = s.decorations.get(i).copied().unwrap_or_default();
            let color = decoration.color.map(|n| {
                let [r, g, b] = GROUP_COLORS[usize::from(n) % GROUP_COLORS.len()].2;
                Color::rgb(r, g, b)
            });
            if decoration.header {
                let badge = Rect::new(r.x + 3.0, r.y + 2.0, (tw - 6.0).max(0.0), r.height - 4.0);
                l.fill_rounded_rect(badge, CornerRadii::uniform(7.0), color.unwrap_or(c.accent));
                l.push_clip_rect(badge);
                self.text(
                    &mut l,
                    title,
                    12.0,
                    r.x + 8.0,
                    r.y + r.height / 2.0,
                    Color::WHITE,
                );
                l.pop_clip();
                continue;
            }
            if layer.is_none() && i == s.active {
                l.fill_rounded_rect(r, radii, c.surface);
            } else if layer.is_none() && (over || decoration.selected) {
                l.fill_rounded_rect(r, radii, hover);
            }
            if decoration.selected {
                l.fill_rect(
                    Rect::new(from + 4.0, 3.0, (tw - 8.0).max(0.0), 3.0),
                    c.accent,
                );
            }
            if let Some(color) = color {
                l.fill_rect(Rect::new(from, TABS - 3.0, tw, 3.0), color);
            }
            let ink = if i == s.active { c.ink } else { ink };
            let close = tw >= 60.0;
            let sound = s.sounds.get(i).copied().unwrap_or_default();
            let signed = sound != Sound::None && tw >= SIGNED;
            let room = tw - if signed { 54.0 } else if close { 36.0 } else { 14.0 };
            l.push_clip_rect(Rect::new(r.x + 10.0, r.y, room.max(0.0), r.height));
            let mut left = r.x + 10.0;
            let icon = s.icons.get(i).and_then(Option::as_ref);
            if let Some((_, id)) = icon.and_then(|icon| self.icons.iter().find(|(i, _)| i.is(icon))) {
                let at = Rect::new(left, r.y + (r.height - 16.0) / 2.0, 16.0, 16.0);
                l.image(*id, at, None, Sampling::default());
                left += 22.0;
            }
            if layer.is_none() && i < s.pinned && icon.is_none() {
                // There is room for a letter.
                let first: String = title.chars().take(1).collect();
                self.text(&mut l, &first, 12.0, left + 3.0, r.y + r.height / 2.0, ink);
            } else if layer.is_none() && i >= s.pinned {
                self.text(&mut l, title, 12.0, left, r.y + r.height / 2.0, ink);
            }
            l.pop_clip();
            if signed {
                let at = place_of(Zone::Sound(i), w, s.ends, row, s.downloads);
                if s.hover == Some(Zone::Sound(i)) {
                    l.fill_rounded_rect(at, CornerRadii::uniform(9.0), if i == s.active { c.hover } else { hover });
                }
                self.note(&mut l, at, sound, ink);
            } else if sound != Sound::None {
                self.note(&mut l, Rect::new((r.right() - 13.0).max(r.x), r.y + 1.0, 12.0, 12.0), sound, ink);
            }
            if layer.is_none() && close {
                let cross = Rect::new(r.x + tw - 24.0, r.y + 6.0, 18.0, 18.0);
                if s.hover == Some(Zone::CloseTab(i)) {
                    l.fill_rounded_rect(cross, CornerRadii::uniform(9.0), if i == s.active { c.hover } else { hover });
                }
                self.centered(&mut l, "×", 15.0, cross, ink);
            }
        }
        l.pop_clip();
        if layer.is_none() {
            self.navigation(&mut l, s, w, row, ink, hover);
        }

        let mut end = w - 8.0;
        if s.downloads {
            end -= BUTTON;
            let r = Rect::new(end + 5.0, TABS + 5.0, 30.0, 30.0);
            if s.hover == Some(Zone::Downloads) {
                l.fill_rounded_rect(r, CornerRadii::uniform(15.0), c.hover);
            }
            self.centered(&mut l, "↓", 18.0, r, c.ink);
        }
        if s.media {
            end -= BUTTON;
            let r = place_of(Zone::Media, w, s.ends, row, s.downloads);
            if s.hover == Some(Zone::Media) {
                l.fill_rounded_rect(r, CornerRadii::uniform(15.0), c.hover);
            }
            self.centered(&mut l, "♫", 18.0, r, c.ink);
        }
        let right = w - 8.0 - end + s.extensions.len() as f32 * BUTTON;
        end = w - 8.0 - right;
        for (i, e) in s.extensions.iter().enumerate() {
            let r = extension_place(w, right, i);
            if s.hover == Some(Zone::Extension(i)) {
                l.fill_rounded_rect(r, CornerRadii::uniform(15.0), c.hover);
            }
            let drawn = e.icon.as_ref().and_then(|icon| self.icons.iter().find(|(i, _)| i.is(icon)));
            if let Some((_, id)) = drawn {
                l.image(*id, Rect::new(r.x + 6.0, r.y + 6.0, 18.0, 18.0), None, Sampling::default());
            } else {
                let first: String = e.title.trim_start().chars().take(1).flat_map(char::to_uppercase).collect();
                self.centered(&mut l, &first, 14.0, r, c.ink);
            }
            let badge: String = e.badge.chars().take(4).collect();
            if !badge.is_empty() {
                let wide = (badge.chars().count() as f32 * 5.5 + 6.0).min(30.0);
                let at = Rect::new(r.right() - wide, r.bottom() - 12.0, wide, 12.0);
                l.fill_rounded_rect(at, CornerRadii::uniform(4.0), c.accent);
                l.push_clip_rect(at);
                self.centered(&mut l, &badge, 9.0, at, c.on_accent);
                l.pop_clip();
            }
        }
        let field = Rect::new(URL_X, TABS + 5.0, (end - URL_X).max(0.0), 30.0);
        if let Some(asks) = s.asks {
            // Where the user is stays in sight, whatever the question is about.
            let from = question_x(end + 8.0).min(field.right());
            let place = Rect::new(field.x, field.y, (from - 6.0 - field.x).max(0.0), field.height);
            l.fill_rounded_rect(place, CornerRadii::uniform(15.0), c.field);
            let shown = self.end_of(site_of(s.edit.text()), (place.width - 28.0).max(0.0));
            self.text(&mut l, &shown, TEXT, place.x + 14.0, place.y + 15.0, c.ink);
            let rest = Rect::new(from, field.y, field.right() - from, field.height);
            match asks {
                Asks::Password(asks) => self.question(&mut l, asks, rest),
                Asks::Address(text, german) => {
                    let width = rest.right() + 8.0;
                    let room = address_room(width);
                    let labels = address_labels(*german);
                    self.text(&mut l, &self.start_of(text, room), TEXT, rest.x + 8.0, rest.y + 15.0, self.colors.ink);
                    for (yes, _, from, to) in wish_answers(width) {
                        if yes && room < 100.0 { continue; }
                        let r = Rect::new(from, rest.y + 4.0, to - from, 22.0);
                        l.fill_rounded_rect(r, CornerRadii::uniform(11.0), self.colors.field);
                        self.centered(&mut l, if yes { labels.0 } else { labels.1 }, 12.0, r, self.colors.ink);
                    }
                }
                Asks::Permission(wish) => self.wish(&mut l, wish, rest),
            }
            l.fill_rect(Rect::new(0.0, high - 1.0, w, 1.0), c.strip);
            return self.keep(&l, width, high, scale);
        }
        let (edit, focused) = s.find.map_or((s.edit, s.focused), |f| (f.edit, f.focused));
        if layer.is_none() && focused {
            l.fill_rounded_rect(field, CornerRadii::uniform(15.0), c.accent);
            let inner = Rect::new(
                field.x + 2.0,
                field.y + 2.0,
                (field.width - 4.0).max(0.0),
                26.0,
            );
            l.fill_rounded_rect(inner, CornerRadii::uniform(13.0), c.surface);
        } else if layer.is_none() {
            l.fill_rounded_rect(field, CornerRadii::uniform(15.0), c.field);
        }
        let text = edit.text();
        let star = s.star.filter(|_| s.find.is_none() && !focused && field.width > STAR.1);
        let right = field.right() - if star.is_some() { STAR.0 } else { 0.0 };
        let mut room = (right - field.x - 28.0).max(0.0);
        if let Some(kept) = star {
            let r = Rect::new(right + 1.0, field.y + 2.0, 26.0, 26.0);
            if s.hover == Some(Zone::Star) {
                l.fill_rounded_rect(r, CornerRadii::uniform(13.0), c.hover);
            }
            self.centered(&mut l, if kept { "★" } else { "☆" }, 15.0, r, if kept { c.link } else { c.ink });
        }
        if let Some(f) = &s.find {
            let end = Rect::new(field.right() - 28.0, field.y, 28.0, field.height);
            self.centered(&mut l, "×", 15.0, end, c.ink);
            let says = standing(f);
            let wide = self.width_of(&says);
            self.text(&mut l, &says, TEXT, end.x - wide - 4.0, field.y + 15.0, c.faint);
            room = (room - wide - 28.0).max(0.0);
        } else {
            room = self.address_details(s, right, |says, x, color| {
                self.text(&mut l, says, TEXT, x, field.y + 15.0, color);
            });
        }
        let caret = self.width_of(&text[..edit.caret()]);
        self.shift = if focused {
            // After replacing a long selection the old scroll offset can
            // otherwise put the entire new value left of the visible field.
            let extent = if edit.caret() == text.len() { caret } else { self.width_of(text) };
            self.shift.clamp(caret - room, caret).min(extent - room).max(0.0)
        } else {
            0.0
        };
        let x = field.x + 14.0 - self.shift;
        l.push_clip_rect(Rect::new(field.x + 13.0, field.y, room + 2.0, field.height));
        if focused && !edit.selection().is_empty() {
            let sel = edit.selection();
            let (from, to) = (
                self.width_of(&text[..sel.start]),
                self.width_of(&text[..sel.end]),
            );
            l.fill_rect(
                Rect::new(x + from, field.y + 6.0, to - from, 18.0),
                c.selected,
            );
        }
        if text.is_empty() {
            self.text(
                &mut l,
                if s.find.is_some() { "Find in page" } else { "Search or type an address" },
                TEXT,
                x,
                field.y + 15.0,
                c.faint,
            );
        } else if layer.is_none() || focused || s.find.is_some() {
            self.text(&mut l, text, TEXT, x, field.y + 15.0, c.ink);
        }
        if focused {
            l.fill_rect(Rect::new(x + caret, field.y + 6.0, 1.0, 18.0), c.ink);
        }
        l.pop_clip();
        l.fill_rect(Rect::new(0.0, high - 1.0, w, 1.0), c.strip);
        self.keep(&l, width, high, scale);
        if let Some(id) = layer {
            self.images.remove(id);
        }
    }

    // Both renderers must leave the same room for the editor and status labels.
    fn address_details(&self, s: &State, right: f32, mut paint: impl FnMut(&str, f32, Color)) -> f32 {
        let c = self.colors;
        let focused = s.focused;
        let mut room = (right - URL_X - 28.0).max(0.0);
        let zoom = s.zoom.map(|percent| (format!("{percent} %"), c.link));
        // The count stands at the end, where `on_refusals` looks for it.
        let refused = s.refused.filter(|_| zoom.is_none() && !focused && right - URL_X > 2.0 * REFUSALS);
        if let Some((count, is_off)) = refused {
            let says = if is_off { "Blocker off".to_owned() } else { format!("{count} blocked") };
            let wide = self.width_of(&says);
            paint(&says, right - wide - 14.0, c.faint);
            room = (room - REFUSALS).max(0.0);
        }
        if let Some(label) = s.translation.filter(|_| zoom.is_none() && !focused && right - URL_X > 3.0 * REFUSALS) {
            let wide = self.width_of(label);
            paint(label, URL_X + 14.0 + room - wide, c.link);
            room = (room - REFUSALS).max(0.0);
        }
        for (says, color) in s.private.then(|| (PRIVATELY.to_owned(), c.private_word)).into_iter().chain(zoom) {
            let wide = self.width_of(&says);
            paint(&says, URL_X + 14.0 + room - wide, color);
            room = (room - wide - 14.0).max(0.0);
        }
        room
    }

    fn navigation(&self, l: &mut DisplayList, s: &State, w: f32, row: TabRow, ink: Color, hover: Color) {
        let c = self.colors;
        let search = place_of(Zone::SearchTabs, w, s.ends, row, s.downloads);
        if s.hover == Some(Zone::SearchTabs) {
            l.fill_rounded_rect(search, CornerRadii::uniform(13.0), hover);
        }
        self.centered(l, "⌄", 18.0, search, ink);
        let plus = place_of(Zone::NewTab, w, s.ends, row, s.downloads);
        if s.hover == Some(Zone::NewTab) {
            l.fill_rounded_rect(plus, CornerRadii::uniform(13.0), hover);
        }
        self.centered(l, "+", 18.0, plus, ink);

        let buttons = [
            ("←", s.back, Zone::Back),
            ("→", s.forward, Zone::Forward),
            (if s.loading { "×" } else { "↻" }, true, Zone::Reload),
            ("ⓘ", true, Zone::Site),
        ];
        for (i, (icon, on, zone)) in buttons.into_iter().enumerate() {
            let r = Rect::new(8.0 + i as f32 * BUTTON + 1.0, TABS + 5.0, 30.0, 30.0);
            if on && s.hover == Some(zone) {
                l.fill_rounded_rect(r, CornerRadii::uniform(15.0), c.hover);
            }
            self.centered(l, icon, 18.0, r, if on { c.ink } else { c.faint });
        }
    }

    /// The sign of sound, with a line through it if it is silenced.
    fn note(&self, l: &mut DisplayList, at: Rect, sound: Sound, ink: Color) {
        if matches!(sound, Sound::Camera | Sound::Microphone | Sound::Both | Sound::Screen) {
            let red = Color::rgb(0xd9, 0x30, 0x25);
            // Of the size of the sign.
            let part = |x: f32, y: f32, w: f32, h: f32| Rect::new(at.x + x * at.width, at.y + y * at.height, w * at.width, h * at.height);
            if sound == Sound::Screen {
                l.fill_rounded_rect(part(0.05, 0.18, 0.9, 0.52), CornerRadii::uniform(at.width * 0.08), red);
                return l.fill_rect(part(0.3, 0.78, 0.4, 0.09), red);
            }
            let (seen, heard) = (sound != Sound::Microphone, sound != Sound::Camera);
            if seen {
                let (left, wide) = if heard { (0.0, 0.42) } else { (0.12, 0.52) };
                l.fill_rounded_rect(part(left, 0.3, wide, 0.4), CornerRadii::uniform(at.width * 0.08), red);
                l.fill_rect(part(left + wide + 0.04, 0.38, 0.14, 0.24), red);
            }
            if heard {
                let left = if seen { 0.72 } else { 0.38 };
                l.fill_rounded_rect(part(left, 0.15, 0.24, 0.45), CornerRadii::uniform(at.width * 0.12), red);
                l.fill_rect(part(left + 0.08, 0.6, 0.08, 0.2), red);
                l.fill_rect(part(left, 0.78, 0.24, 0.08), red);
            }
            return;
        }
        self.centered(l, "\u{266a}", at.height * 0.75, at, ink);
        if sound == Sound::Muted {
            l.fill_rect(Rect::new(at.x + 1.0, at.y + at.height / 2.0 - 1.0, at.width - 2.0, 2.0), ink);
        }
    }

    /// The bookmark bar.
    fn marks(&self, l: &mut DisplayList, marks: &[Marked], hover: Option<Zone>, w: f32) {
        let c = self.colors;
        l.fill_rect(Rect::new(0.0, HEIGHT, w, MARKS), c.surface);
        for m in marks {
            if hover == Some(m.zone) {
                l.fill_rounded_rect(m.area, CornerRadii::uniform(6.0), c.hover);
            }
            l.push_clip_rect(Rect::new(m.area.x + 7.0, m.area.y, (m.area.width - 14.0).max(0.0), m.area.height));
            self.text(l, &m.label, 12.0, m.area.x + 8.0, m.area.y + m.area.height / 2.0, c.ink);
            l.pop_clip();
        }
    }

    /// The question of a page. Neither answer stands out.
    fn wish(&self, l: &mut DisplayList, wish: &WishState, field: Rect) {
        let c = self.colors;
        l.fill_rounded_rect(field, CornerRadii::uniform(15.0), c.accent);
        let inner = Rect::new(field.x + 2.0, field.y + 2.0, (field.width - 4.0).max(0.0), 26.0);
        l.fill_rounded_rect(inner, CornerRadii::uniform(13.0), c.surface);
        let answers = wish.answers(field.right() + 8.0);
        let room = (answers[0].2 - 8.0 - field.x - 14.0).max(0.0);
        // Without its end an origin says nothing, and neither does half a question.
        let wants = if room < self.width_of(&wish.wants) + LEAST_SITE { &wish.short } else { &wish.wants };
        let origin = self.end_of(&wish.origin, room - self.width_of(wants));
        l.push_clip_rect(Rect::new(field.x + 13.0, field.y, room, field.height));
        self.text(l, &format!("{origin}{wants}"), TEXT, field.x + 14.0, field.y + 15.0, c.ink);
        l.pop_clip();
        for (_, label, from, to) in answers {
            let r = Rect::new(from, field.y + 4.0, to - from, 22.0);
            l.fill_rounded_rect(r, CornerRadii::uniform(11.0), c.field);
            self.centered(l, label, 12.0, r, c.ink);
        }
    }

    /// Whether to save a password.
    fn question(&self, l: &mut DisplayList, asks: &AskState, field: Rect) {
        let c = self.colors;
        l.fill_rounded_rect(field, CornerRadii::uniform(15.0), c.accent);
        let inner = Rect::new(field.x + 1.0, field.y + 1.0, (field.width - 2.0).max(0.0), 28.0);
        l.fill_rounded_rect(inner, CornerRadii::uniform(14.0), c.surface);
        let buttons = answers(field.right() + 8.0, asks.update);
        let (x, room) = (field.x + 14.0, buttons[0].2 - 8.0 - field.x - 14.0);
        let says = self.asks_for(asks, room);
        l.push_clip_rect(Rect::new(x, field.y, room.max(0.0), field.height));
        self.text(l, &says, TEXT, x, field.y + 15.0, c.ink);
        l.pop_clip();
        for (i, (_, label, from, to)) in buttons.into_iter().enumerate() {
            let r = Rect::new(from, field.y + 4.0, to - from, 22.0);
            l.fill_rounded_rect(r, CornerRadii::uniform(11.0), if i == 0 { c.accent } else { c.field });
            self.centered(l, label, 12.0, r, if i == 0 { c.on_accent } else { c.ink });
        }
    }

    /// The sentence of that question: whose password it is, and for which site. The name is
    /// always there, as another one may be replaced, and what is cut off is marked.
    fn asks_for(&self, asks: &AskState, room: f32) -> String {
        let long = if asks.update { "Update the password of " } else { "Save the password of " };
        let name = self.start_of(&asks.name, (room * 0.5).clamp(0.0, 200.0));
        // Without the scheme if that is the usual one.
        let origin = asks.origin.strip_prefix("https://").unwrap_or(&asks.origin);
        let whole = self.width_of(origin);
        let least = if asks.elsewhere { whole } else { whole.min(LEAST_SITE) };
        // The buttons say the rest.
        for head in [long, ""] {
            let head = format!("{head}{name} for ");
            let left = room - self.width_of(&head) - self.width_of("?");
            if left >= least {
                return format!("{head}{}?", self.end_of(origin, left));
            }
        }
        if asks.elsewhere {
            // It comes before the name, of which there is a letter or two at least.
            let rest = room - self.width_of(" for ?");
            let name = self.start_of(&asks.name, (rest - whole).max(rest * 0.25));
            return format!("{name} for {}?", self.end_of(origin, rest - self.width_of(&name)));
        }
        // It is the one in the address beside it.
        format!("{}?", self.start_of(&asks.name, room - self.width_of("?")))
    }

    /// The start of a text, as much as there is room for.
    fn start_of(&self, text: &str, room: f32) -> String {
        if self.width_of(text) <= room {
            return text.to_owned();
        }
        let mut ends = text.char_indices().rev().map(|(i, _)| format!("{}…", &text[..i]));
        ends.find(|t| self.width_of(t) <= room).unwrap_or_default()
    }

    /// The end of a host, as much as there is room for: that is what says who
    /// it belongs to.
    pub(crate) fn end_of(&self, host: &str, room: f32) -> String {
        if self.width_of(host) <= room {
            return host.to_owned();
        }
        let mut starts = host.char_indices().map(|(i, _)| format!("…{}", &host[i..])).skip(1);
        starts.find(|t| self.width_of(t) <= room).unwrap_or_default()
    }

    /// A sentence in lines that are no wider than `room`. Nothing of it is left out.
    pub(crate) fn wrapped(&self, text: &str, room: f32) -> Vec<String> {
        let mut lines = vec![String::new()];
        for word in text.split(' ') {
            let line = lines.last().map_or("", String::as_str);
            let longer = if line.is_empty() { word.to_owned() } else { format!("{line} {word}") };
            if self.width_of(&longer) <= room {
                lines.pop();
                lines.push(longer);
                continue;
            }
            if !line.is_empty() {
                lines.push(String::new());
            }
            // One that is too long by itself.
            for c in word.chars() {
                let line = lines.last().map_or("", String::as_str);
                let longer = format!("{line}{c}");
                if line.is_empty() || self.width_of(&longer) <= room {
                    lines.pop();
                    lines.push(longer);
                } else {
                    lines.push(c.to_string());
                }
            }
        }
        lines
    }

    fn keep(&mut self, l: &DisplayList, width: u32, high: f32, scale: f32) {
        let height = (high * scale).round() as u32;
        if let Ok(p) = render(l, &self.images, &self.fonts, width, height, scale, self.colors.surface) {
            self.pixels = to_argb(p.data());
            self.size = (width, height);
            self.id = new_id();
        }
    }

    /// The text offset of the address field at a horizontal position.
    pub fn offset_at(&self, edit: &LineEdit, x: f32) -> usize {
        let x = x - URL_X - 14.0 + self.shift;
        let text = edit.text();
        let mut best = (x.abs(), 0);
        for (i, cluster) in lean_paint::graphemes(text) {
            let end = i + cluster.len();
            let d = (self.width_of(&text[..end]) - x).abs();
            if d < best.0 {
                best = (d, end);
            }
        }
        best.1
    }

    /// The ground of what lies over a page.
    fn plate(&self, l: &mut DisplayList, width: f32, height: f32) {
        let c = self.colors;
        l.fill_rounded_rect(Rect::new(0.0, 0.0, width, height), CornerRadii::uniform(PANEL_RADIUS), c.line);
        l.fill_rounded_rect(Rect::new(1.0, 1.0, width - 2.0, height - 2.0), CornerRadii::uniform(PANEL_RADIUS - 1.0), c.surface);
    }

    /// The shadow of a panel of this size in device pixels, [`SHADE`] larger on each side. It is
    /// a picture of its own, below the panel: a click on it is one on the page.
    pub(crate) fn shade(&self, (w, h): (u32, u32), scale: f32) -> (PageVec<u32>, (u32, u32)) {
        let (width, height) = (w as f32 / scale, h as f32 / scale);
        let mut l = DisplayList::new();
        l.box_shadow(BoxShadow {
            rect: Rect::new(SHADE, SHADE, width, height),
            radii: CornerRadii::uniform(PANEL_RADIUS),
            offset: Point::new(0.0, SHADE_DOWN),
            blur: SHADE - SHADE_DOWN,
            spread: 0.0,
            color: self.colors.shade,
        });
        self.picture(&l, width + 2.0 * SHADE, height + 2.0 * SHADE, scale)
    }

    /// Draws `rows` entries of a list, from `marked.1` on; the entry
    /// `marked.0` is highlighted. Returns the pixels and their size.
    pub fn list(
        &self,
        options: &[(String, bool)],
        marked: (usize, usize),
        rows: usize,
        width: f32,
        scale: f32,
    ) -> (PageVec<u32>, (u32, u32)) {
        #[cfg(feature = "rune-ui")]
        if let Some(result) = self.rune_list(options, marked, rows, width, scale) {
            return result;
        }
        let height = rows as f32 * ROW;
        let c = self.colors;
        let mut l = DisplayList::new();
        self.plate(&mut l, width, height);
        l.push_clip_rect(Rect::new(MARK, 0.0, (width - 2.0 * MARK).max(0.0), height));
        for (i, (label, usable)) in options.iter().enumerate().skip(marked.1).take(rows) {
            let y = (i - marked.1) as f32 * ROW;
            let on = i == marked.0 && *usable;
            if on {
                let plate = Rect::new(MARK, y + 1.0, (width - 2.0 * MARK).max(0.0), ROW - 2.0);
                l.fill_rounded_rect(plate, CornerRadii::uniform(PART_RADIUS), c.accent);
            }
            let color = if on { c.on_accent } else if *usable { c.ink } else { c.faint };
            self.text(&mut l, label, TEXT, INSET, y + ROW / 2.0, color);
        }
        l.pop_clip();
        let (w, h) = ((width * scale).ceil() as u32, (height * scale).ceil() as u32);
        match render(&l, &self.images, &self.fonts, w, h, scale, Color::TRANSPARENT) {
            Ok(p) => (to_argb(p.data()), (w, h)),
            Err(_) => (PageVec::new(), (0, 0)),
        }
    }

    /// Draws the list of downloads. Returns the pixels and their size.
    pub(crate) fn downloads(
        &self,
        rows: &[Row],
        german: bool,
        scale: f32,
    ) -> (PageVec<u32>, (u32, u32)) {
        let c = self.colors;
        #[cfg(feature = "rune-ui")]
        if let Some(result) = self.rune_downloads(rows, german, scale) {
            return result;
        }
        let (width, height) = list_size(rows.len(), self.size.0 as f32 / scale);
        let mut l = DisplayList::new();
        self.plate(&mut l, width, height);
        for (i, r) in rows.iter().take(LISTED).enumerate() {
            let y = i as f32 * LIST_ROW;
            let room = act_rect(i, 0, &r.acts, width).x - 16.0;
            l.push_clip_rect(Rect::new(12.0, y, room, LIST_ROW));
            self.text(&mut l, &r.name, TEXT, 12.0, y + 15.0, c.ink);
            self.text(&mut l, r.status(german), 11.0, 12.0, y + 31.0, c.faint);
            l.pop_clip();
            if let Some(part) = r.part {
                l.fill_rect(Rect::new(12.0, y + 40.0, room, 3.0), c.field);
                l.fill_rect(Rect::new(12.0, y + 40.0, room * part, 3.0), c.accent);
            }
            for (k, act) in r.acts.iter().enumerate() {
                let b = act_rect(i, k, &r.acts, width);
                l.fill_rounded_rect(b, CornerRadii::uniform(PART_RADIUS), c.field);
                self.centered(&mut l, act.localized(german), 12.0, b, c.ink);
            }
        }
        self.text(&mut l, if german { "Ordner öffnen" } else { "Open folder" }, TEXT, 12.0, height - 16.0, c.link);
        let (w, h) = ((width * scale).ceil() as u32, (height * scale).ceil() as u32);
        match render(&l, &self.images, &self.fonts, w, h, scale, Color::TRANSPARENT) {
            Ok(p) => (to_argb(p.data()), (w, h)),
            Err(_) => (PageVec::new(), (0, 0)),
        }
    }

    /// The pixels of a list that is `width` by `height` CSS px.
    pub(crate) fn picture(&self, l: &DisplayList, width: f32, height: f32, scale: f32) -> (PageVec<u32>, (u32, u32)) {
        let (w, h) = ((width * scale).ceil() as u32, (height * scale).ceil() as u32);
        match render(l, &self.images, &self.fonts, w, h, scale, Color::TRANSPARENT) {
            Ok(p) => (to_argb(p.data()), (w, h)),
            Err(_) => (PageVec::new(), (0, 0)),
        }
    }

    /// Draws lines of text on a dark panel. Returns the pixels and their size.
    pub fn panel(&self, lines: &[String], scale: f32) -> (PageVec<u32>, (u32, u32)) {
        let width = lines.iter().map(|l| self.width_of(l)).fold(0.0, f32::max) + 20.0;
        let height = lines.len() as f32 * 17.0 + 12.0;
        #[cfg(feature = "rune-ui")]
        if let Some(result) = self.rune_notice(lines, (width, height), scale) {
            return result;
        }
        let mut l = DisplayList::new();
        l.fill_rounded_rect(
            Rect::new(0.0, 0.0, width, height),
            CornerRadii::uniform(6.0),
            PANEL,
        );
        for (i, line) in lines.iter().enumerate() {
            self.text(
                &mut l,
                line,
                TEXT,
                10.0,
                6.0 + 17.0 * i as f32 + 8.5,
                ON_NOTICE,
            );
        }
        let px = |v: f32| (v * scale).ceil().max(1.0) as u32;
        let size = (px(width), px(height));
        match render(
            &l,
            &self.images,
            &self.fonts,
            size.0,
            size.1,
            scale,
            Color::TRANSPARENT,
        ) {
            Ok(p) => (to_argb(p.data()), size),
            Err(_) => (PageVec::new(), (0, 0)),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn zones() {
        let at = |x, y| zone_at(1000.0, Ends::default(), 2, x, y);
        assert_eq!(at(20.0, 10.0), Some(Zone::Tab(0)));
        assert_eq!(at(4.0 + TAB_MAX - 10.0, 10.0), Some(Zone::CloseTab(0)));
        assert_eq!(at(4.0 + TAB_MAX + 30.0, 10.0), Some(Zone::Tab(1)));
        assert_eq!(at(4.0 + 2.0 * TAB_MAX + 10.0, 10.0), Some(Zone::NewTab));
        assert_eq!(at(900.0, 10.0), None);
        assert_eq!(at(20.0, 50.0), Some(Zone::Back));
        assert_eq!(at(60.0, 50.0), Some(Zone::Forward));
        assert_eq!(at(90.0, 50.0), Some(Zone::Reload));
        assert_eq!(at(120.0, 50.0), Some(Zone::Site));
        assert_eq!(at(500.0, 50.0), Some(Zone::UrlBar));
        assert_eq!(at(500.0, HEIGHT), None);
        // Even a crowded strip keeps the cross.
        assert_eq!(zone_at(400.0, Ends::default(), 10, 4.0 + 35.0, 10.0), Some(Zone::Tab(0)));
        assert_eq!(zone_at(400.0, Ends::default(), 10, TAB_MIN, 10.0), Some(Zone::CloseTab(0)));
    }

    #[test]
    fn pinned_tabs_are_small_and_come_first() {
        let row = TabRow { tabs: 4, pinned: 2 };
        let at = |x| zone_at(1000.0, Ends::default(), row, x, 10.0);
        assert_eq!((at(4.5), at(4.0 + PINNED - 1.0), at(4.0 + PINNED + 1.0)), (Some(Zone::Tab(0)), Some(Zone::Tab(0)), Some(Zone::Tab(1))));
        let first = 4.0 + 2.0 * PINNED;
        assert_eq!((at(first + 5.0), at(first + TAB_MAX - 5.0)), (Some(Zone::Tab(2)), Some(Zone::CloseTab(2))));
        for width in [1000.0, 300.0, 120.0] {
            let place = |zone| place_of(zone, width, Ends::default(), row, false);
            for i in 0..4 {
                let r = place(Zone::Tab(i));
                assert_eq!(tab_at(width, Ends::default(), row, r.x + r.width / 2.0), i, "{width}");
            }
            assert!(place(Zone::NewTab).right() <= width);
            assert_eq!(
                gap_at(
                    width,
                    Ends::default(),
                    row,
                    place(Zone::Tab(3)).right() + 1.0
                ),
                4
            );
        }
        let sign = place_of(Zone::Sound(2), 1000.0, Ends::default(), row, false);
        assert!(sign.width > 0.0 && sign.right() <= place_of(Zone::CloseTab(2), 1000.0, Ends::default(), row, false).x);
        assert_eq!(place_of(Zone::Sound(0), 1000.0, Ends::default(), row, false).width, 0.0);
    }

    #[test]
    fn tabs_stand_beside_the_buttons_of_the_window() {
        for (ends, width) in [(Ends::beside(78.0, 0.0), 1000.0), (Ends::beside(0.0, 78.0), 1000.0), (Ends::beside(78.0, 0.0), 300.0)] {
            for tabs in [1, 2, 9, 40, 100] {
                let at = |x| zone_at(width, ends, tabs, x, 10.0);
                assert_eq!(at(ends.left - 1.0), None, "that is for the buttons");
                assert_eq!(at(ends.left + 0.5), Some(Zone::Tab(0)));
                // What is drawn is what is clicked, and there is always something to move the window with.
                let plus = place_of(Zone::NewTab, width, ends, tabs, false);
                assert_eq!(at(plus.x + 13.0), Some(Zone::NewTab), "{tabs}");
                assert!(plus.right() <= width - ends.right && at(width - ends.right + 1.0).is_none(), "{tabs} in {width}");
                assert!(width - ends.right + 1.0 < width - 50.0);
                let mut moved = ends;
                moved.shift(width, tabs.into(), 0.0, Some(tabs - 1));
                let last = place_of(Zone::Tab(tabs - 1), width, moved, tabs, false);
                assert!(last.width >= 88.0 && last.right() <= moved.limit(width) + 0.01);
                assert_eq!(
                    zone_at(width, moved, tabs, last.x + 8.0, 10.0),
                    Some(Zone::Tab(tabs - 1))
                );
                assert_eq!(at(plus.x + NEW_TAB + 10.0), Some(Zone::SearchTabs));
            }
        }
        // The bar below does not move.
        assert_eq!(zone_at(1000.0, Ends::beside(78.0, 0.0), 2, 20.0, 50.0), Some(Zone::Back));
        assert_eq!(Ends::beside(0.0, 0.0).left, Ends::default().left);
    }

    #[test]
    fn a_search_says_if_there_may_be_more() {
        let mut edit = LineEdit::default();
        edit.insert("x");
        for (count, more, at, says) in [
            (0, false, None, "Not found"),
            (0, true, None, "Not found in the first part"),
            (1, false, None, "1 match"),
            (1, true, None, "1+ matches"),
            (1, true, Some(0), "1 of 1+"),
            (2, false, None, "2 matches"),
        ] {
            assert_eq!(standing(&FindState { edit: &edit, focused: true, found: Found { count, more, at } }), says);
        }
    }

    #[test]
    fn the_question_names_the_account_and_the_site() {
        let t = Toolbar::new();
        let asks = |name: &str, update| AskState { update, name: name.into(), origin: "https://a.test".into(), elsewhere: false };
        assert_eq!(t.asks_for(&asks("me", false), 600.0), "Save the password of me for a.test?");
        assert_eq!(t.asks_for(&asks("(no name)", true), 600.0), "Update the password of (no name) for a.test?");
        let there = |name: &str| AskState { origin: "https://login.example.com".into(), elsewhere: true, ..asks(name, false) };
        assert_eq!(t.asks_for(&there("anna"), 600.0), "Save the password of anna for login.example.com?");
        assert_eq!(t.asks_for(&there("anna"), 240.0), "anna for login.example.com?");
        assert!(t.asks_for(&there("anna"), 94.0).ends_with(".com?"));
        let long = "x".repeat(60);
        for room in [60.0, 94.0, 200.0, 300.0, 600.0] {
            for name in ["me", long.as_str()] {
                let says = t.asks_for(&asks(name, true), room);
                assert!(says.contains(if name == "me" { "me" } else { "x…" }) && says.ends_with('?'), "{room}: {says}");
                assert!(room < 200.0 || says.ends_with("a.test?"), "{room}: {says}");
                assert!(t.width_of(&says) <= room + 1.0, "{room}: {says}");
            }
        }
    }

    #[test]
    fn a_long_host_shows_its_end() {
        let t = Toolbar::new();
        assert_eq!(t.end_of("a.test", 300.0), "a.test");
        let long = format!("www.bank.test.{}.evil.example:8443", "x".repeat(200));
        let shown = t.end_of(&long, 300.0);
        assert!(shown.starts_with('…') && shown.ends_with(".evil.example:8443"), "{shown}");
        assert!(!shown.contains("bank") && t.width_of(&shown) <= 300.0);
        assert_eq!(t.end_of(&long, 0.0), "");
    }

    #[test]
    fn the_page_is_named_before_its_frame() {
        let t = Toolbar::new();
        let of = |page: &str, frame: &str| FullscreenName { page: page.into(), frame: Some(frame.into()), asker: frame.into() };
        assert_eq!(t.who(&FullscreenName { page: "a.test".into(), frame: None, asker: "a.test".into() }, 400.0), "a.test");
        assert_eq!(t.who(&of("a.test", "b.test"), 400.0), "a.test, with a frame of b.test");
        let three = FullscreenName { asker: "c.test".into(), ..of("a.test", "b.test") };
        assert_eq!(t.who(&three, 500.0), "a.test, with frames of b.test and c.test");
        assert_eq!(t.who(&three, t.width_of("a.test, with frames of b.test and c.test") - 1.0), "a.test, with a frame of b.test");
        let long = |end: &str| format!("bank.test.{}.{end}", "x".repeat(200));
        for (name, page, frame) in [
            (of(&long("evil.example"), "bank.test"), ".evil.example", "bank.test"),
            (of("evil.example", &long("b.test")), "evil.example", ".b.test"),
            (of(&long("evil.example"), &long("b.test")), ".evil.example", ".b.test"),
        ] {
            let shown = t.who(&name, 500.0);
            let (a, b) = shown.split_once(", with a frame of ").unwrap();
            assert!(a.ends_with(page) && b.ends_with(frame) && t.width_of(&shown) <= 501.0, "{shown}");
        }
    }

    #[test]
    fn drawing_and_caret_positions() {
        let mut t = Toolbar::new();
        let mut edit = LineEdit::default();
        edit.set("example.org");
        let state = State {
            ends: Ends::default(),
            tabs: &["One".into(), "Two".into()],
            decorations: &[],
            icons: &[None, None],
            active: 1,
            back: true,
            forward: false,
            loading: false,
            edit: &edit,
            focused: true,
            hover: None,
            downloads: true,
            media: false,
            find: None,
            full: None,
            translation: None,
            zoom: None,
            refused: Some((3, false)),
            asks: None,
            private: false,
            star: None,
            marks: None,
            pinned: 0,
            sounds: &[],
            extensions: &[],
        };
        t.draw(&state, 1600, 2.0);
        let (pixels, size) = (t.pixels().pixels, t.size());
        assert_eq!(size, (1600, 148));
        assert_eq!(pixels.len(), 1600 * 148);
        assert!(pixels.contains(&0xff1a_73e8), "focus ring");
        assert_eq!(t.offset_at(&edit, 0.0), 0);
        assert_eq!(t.offset_at(&edit, 700.0), edit.text().len());
        let x = URL_X + 14.0 + t.width_of("exam") + 1.0;
        assert_eq!(t.offset_at(&edit, x), 4);

        let dark = 0xff3e_2b5c;
        assert!(!pixels.contains(&dark));
        let state = State { focused: false, ..state };
        t.draw(&state, 1600, 2.0);
        let ordinary = t.pixels().pixels.to_vec();
        let state = State { private: true, ..state };
        t.draw(&state, 1600, 2.0);
        let private = t.pixels().pixels;
        let state = State { private: false, ..state };
        assert!(private[..1600].contains(&dark), "the row of the tabs");
        assert!(private[1600 * 78..1600 * 138] != ordinary[1600 * 78..1600 * 138], "a word beside the address");

        let wish = WishState { german: false, origin: "https://a.test".into(), wants: " wants to read the clipboard".into(), short: ": read clipboard?".into() };
        let wish = Asks::Permission(wish);
        t.draw(&State { focused: false, asks: Some(&wish), ..state }, 1600, 2.0);
        assert!(t.pixels().pixels.contains(&0xff1a_73e8), "outline");
        // However narrow the window is, all of a question can be read.
        let wants = crate::permissions::wants_to_change("Documents-of-a-very-long-name", true);
        for room in [60.0, 150.0, 400.0] {
            let lines = t.wrapped(wants.trim_start(), room);
            assert!(lines.iter().all(|l| t.width_of(l) <= room), "{lines:?}");
            assert_eq!(lines.concat().replace(' ', ""), wants.replace(' ', ""));
        }
        let at = |x| wish_answer_at(800.0 - BUTTON, x);
        assert_eq!([at(640.0), at(720.0), at(300.0)], [Some(true), Some(false), None]);
        for sounds in [Sound::On, Sound::Muted, Sound::Camera, Sound::Microphone, Sound::Both, Sound::Screen].map(|s| [s, Sound::None]) {
            let before = t.pixels().pixels.to_vec();
            t.draw(&State { sounds: &sounds, ..state }, 1600, 2.0);
            assert!(t.pixels().pixels != before, "{sounds:?}");
        }
        // The star, and the bar below.
        t.draw(&State { focused: false, ..state }, 1600, 2.0);
        let without = t.pixels().pixels.to_vec();
        t.draw(&State { focused: false, star: Some(false), ..state }, 1600, 2.0);
        assert!(t.pixels().pixels != without);
        let marks = [Marked { label: "News".into(), area: Rect::new(8.0, HEIGHT + 2.0, 60.0, 24.0), zone: Zone::Mark(0) }];
        t.draw(&State { focused: false, marks: Some(&marks), ..state }, 1600, 2.0);
        assert_eq!(t.size(), (1600, 204));
        assert!(t.pixels().pixels[1600 * 150..1600 * 200].iter().any(|p| *p != 0xffff_ffff), "its label");
        // The same in the other look, of which nothing is left in the first one.
        t.colors = colors::of(true);
        t.draw(&State { focused: false, asks: None, ..state }, 1600, 2.0);
        let (night, seen) = (colors::of(true), t.pixels().pixels);
        let has = |pixels: &[u32], c| pixels.contains(&colors::pixel(c));
        for (what, c) in [("strip", night.strip), ("bar", night.surface), ("field", night.field)] {
            assert!(has(seen, c), "{what}");
        }
        assert!(!has(seen, colors::of(false).strip) && !has(seen, colors::of(false).field));
        let (list, _) = t.list(&[("One".into(), true), ("Two".into(), false)], (0, 0), 2, 100.0, 1.0);
        assert!(has(&list, night.accent) && has(&list, night.surface) && !has(&list, Color::WHITE));
        assert_eq!(["https://a.test:8/b?c", "https://a.test", "about:newtab", ""].map(site_of), ["https://a.test:8", "https://a.test", "about:newtab", ""]);
    }
}
