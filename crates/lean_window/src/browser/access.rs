//! What is in the window, for someone who does not see it: the bars, questions, lists and
//! menus, and below them what the page in front says of itself ([`lean_ipc::access`]).
//!
//! Nothing of this is made until [`Browser::read_aloud`] says that somebody asks. Then the
//! page in front is told to send its tree, and [`Browser::take_reading`] has the whole each
//! time something is different, a few times a second at most. What somebody does with a part
//! comes to [`Browser::reader_wants`], which does what a click there would do, with the same
//! precautions.
#[cfg(target_os = "macos")]
mod runs;
#[cfg(target_os = "macos")]
mod attributes;

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use lean_ipc::access::{state, Live, Node, Role, Touch, Tree};
use lean_paint::Rect;
use lean_shell::session::{AgentAction, Command};

use super::{panes, vault, zoom, Browser};
use crate::input::Mods;
use crate::page::PageId;
use crate::ui::{self, Zone};

/// The least time between two trees.
const GAP: Duration = Duration::from_millis(120);
/// Most tabs, and most entries of a list, that are told.
const MOST: usize = 500;
/// Most letters of a text of the window.
const LETTERS: usize = 2000;
/// Longest text that somebody can write into a field at once, in bytes.
const MOST_ENTERED: usize = 1 << 20;

// The numbers of what is in the window. Those of the page are [`PAGE`] with the page's own.
const WINDOW: u64 = 1;
const STRIP: u64 = 2;
const NEW_TAB: u64 = 3;
const BAR: u64 = 4;
const BACK: u64 = 5;
const FORWARD: u64 = 6;
const RELOAD: u64 = 7;
const ADDRESS: u64 = 8;
const DOWNLOADS: u64 = 9;
const END_FIND: u64 = 10;
const STANDING: u64 = 11;
const FULL: u64 = 12;
const NOTE: u64 = 13;
const REFUSALS: u64 = 14;
const STAR: u64 = 15;
const MARKS: u64 = 16;
const MORE_MARKS: u64 = 17;
const SITE: u64 = 18;
const SEARCH_TABS: u64 = 19;
const QUESTION: u64 = 20;
const ANSWERS: u64 = 21;
// Password prompts use three consecutive answer IDs.
const MEDIA: u64 = ANSWERS + 3;
const DIALOG: u64 = 30;
const MESSAGE: u64 = 31;
const FIELD: u64 = 32;
const STOP: u64 = 33;
const CANCEL: u64 = 34;
const OK: u64 = 35;
const FOLDER: u64 = 36;
const LIST: u64 = 40;
const BESIDE: u64 = 50;
const END_BESIDE: u64 = 51;
const POPUP: u64 = 52;
const TRY_AGAIN: u64 = 53;
/// One for each entry of the bookmark bar, which has not so many.
const MARK: u64 = 0x1000;
/// One for each button of an extension.
const EXTENSION: u64 = 0x2000;
/// Eight for each notification, by its own number.
const CARDS: u64 = 0x3000;
const ROWS: u64 = 0x1_0000;
const ACTS: u64 = 0x2_0000;
// Four for each tab, by its own number: its place may be that of another one by the time that
// somebody presses it.
const TABS: u64 = 0x3_0000;
const PAGE: u64 = 1 << 32;
// The same for the pages that are in no tab.
const IN_POPUP: u64 = 2 << 32;
const IN_BESIDE: u64 = 3 << 32;

/// Which of those has a number, and the number in it as a window of its own has it.
fn in_pane(id: u64) -> Option<(panes::Which, u64)> {
    let which = match id & !0xffff_ffff {
        IN_POPUP => panes::Which::Popup,
        IN_BESIDE => panes::Which::Beside,
        _ => return None,
    };
    Some((which, PAGE | id & 0xffff_ffff))
}

/// A number for each tab that there ever was.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(super) struct TabNumber(u64);

/// From one on: extensions take a zero for no tab.
impl Default for TabNumber {
    fn default() -> TabNumber {
        static LAST: AtomicU64 = AtomicU64::new(1);
        TabNumber(LAST.fetch_add(1, Ordering::Relaxed))
    }
}

impl TabNumber {
    /// The number itself, for extensions.
    pub(super) fn number(&self) -> u64 {
        self.0
    }

    /// The number of its button, followed by its cross, sound and optional group heading.
    /// Below [`PAGE`].
    fn part(&self) -> u64 {
        TABS + 4 * (self.0 % 0x3800_0000)
    }
}

/// The list that is open in the window. There is one at most that counts.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum List {
    Menu,
    Popup,
    Suggestions,
    Logins,
    Downloads,
}

/// The tree of a page and where the page is.
#[derive(Clone, Debug)]
struct Below {
    page: PageId,
    /// Counts the trees.
    number: u64,
    tree: Arc<Tree>,
    /// How far it is scrolled (CSS px of the page), and device pixels for each of them.
    scroll: (f32, f32),
    density: f32,
    /// What is not seen of its window at the left and the top, as it is magnified.
    aside: (f32, f32),
}

/// A page that is in no tab.
#[derive(Clone, Debug)]
struct Aside {
    /// What its numbers begin with, and the number of the part that it is in.
    base: u64,
    part: u64,
    below: Below,
    /// Where it is in the window (device px).
    area: [f32; 4],
}

/// All that is in the window at a moment.
#[derive(Clone, Debug)]
pub struct Reading {
    /// The parts of the window, places in CSS px of it, each after the one that it is in.
    /// The numbers in [`Node::id`] are the own ones.
    parts: Vec<Node>,
    page: Option<Below>,
    panes: Vec<Aside>,
    /// The number of the one with the keyboard.
    focus: u64,
    /// Device pixels for each CSS px of the window, and above the page.
    scale: f32,
    top: f32,
}

impl PartialEq for Reading {
    fn eq(&self, other: &Reading) -> bool {
        let of = |b: &Below| (b.page, b.number, b.scroll, b.density, b.aside);
        let below = |r: &Reading| r.page.as_ref().map(of);
        let panes = self.panes.iter().map(|p| (p.base, p.area, of(&p.below))).eq(other.panes.iter().map(|p| (p.base, p.area, of(&p.below))));
        panes && self.focus == other.focus && self.scale == other.scale && self.top == other.top && below(self) == below(other) && self.parts == other.parts
    }
}

#[derive(Default)]
pub(super) struct State {
    on: bool,
    serial: u64,
    snapshot: Option<Snapshot>,
    /// The page that has been told.
    told: Option<PageId>,
    /// What it has said last, and how often it did.
    tree: Option<(PageId, Arc<Tree>)>,
    count: u64,
    last: Option<Reading>,
    /// `last` is not taken yet.
    is_new: bool,
    /// Not before this.
    next: Option<Instant>,
    /// It has to be looked at again then.
    due: bool,
}

/// A closed vocabulary of inert widgets. No markup, URLs or labels from the caller.
pub struct SamplePage {
    url: String,
}

impl SamplePage {
    /// All names of widgets.
    pub const KEYS: [&str; 9] = ["colour", "animal", "shape", "flag", "mark", "button", "locked", "protected", "contact"];

    /// Build a small scriptless document. Only the order and subset are variable.
    pub fn new(keys: &[&str]) -> Option<Self> {
        if !(1..=Self::KEYS.len()).contains(&keys.len()) { return None; }
        let mut html = String::from("<!doctype html><meta charset=utf-8><title>Leanium local</title><main style='padding:32px;min-height:2400px'><h1>Local sample</h1>");
        for (i, key) in keys.iter().copied().enumerate() {
            if keys[..i].contains(&key) { return None; }
            let attrs = match key {
                "colour" | "shape" | "animal" => "type=text autocomplete=off",
                "mark" | "flag" => "type=checkbox",
                "button" => "type=button value=Apply",
                "locked" => "type=button disabled value=Locked",
                "protected" => "type=password autocomplete=off",
                "contact" => "type=email autocomplete=off",
                _ => return None,
            };
            html.push_str(&format!("<p><label>{key} <input {attrs} data-sample={key} aria-label={key}></label></p>"));
        }
        html.push_str("</main>");
        use base64::Engine;
        Some(Self { url: format!("data:text/html;base64,{}", base64::engine::general_purpose::STANDARD.encode(html)) })
    }

    /// The generated document only.
    pub fn url(&self) -> &str { &self.url }
}

// A blocked reference has no node ID, even if an action guesses its slot.
fn sample_blocked(node: &Node) -> Option<bool> {
    let allowed = match (node.name.as_str(), node.role) {
        ("colour" | "shape" | "animal", Role::TextField) => node.is(state::WRITABLE),
        ("flag" | "mark", Role::CheckBox) | ("button", Role::Button) => true,
        ("locked", Role::Button) | ("protected", Role::PasswordField) | ("contact", Role::TextField) => false,
        _ => return None,
    };
    Some(!allowed || node.is(state::DISABLED))
}

/// References point to fixed node IDs in a single published tree.
struct Snapshot {
    tree: std::sync::Weak<Tree>,
    nodes: Vec<Option<u32>>,
    valid: Arc<std::sync::Mutex<bool>>,
}

impl Drop for Snapshot {
    fn drop(&mut self) {
        // A timeout or page change cannot overtake a committed acknowledgement.
        *self.valid.lock().unwrap_or_else(|e| e.into_inner()) = false;
    }
}

fn within(r: Rect) -> [f32; 4] {
    [r.x, r.y, r.width, r.height]
}

/// Collects the parts of the window.
#[derive(Default)]
pub(super) struct Parts(Vec<Node>);

impl Parts {
    /// Adds a part to another one, and returns its place for those in it.
    pub(super) fn add(&mut self, parent: u32, id: u64, role: Role, name: &str, area: Rect) -> u32 {
        let name = match name.char_indices().nth(LETTERS) {
            Some((end, _)) => &name[..end],
            None => name,
        };
        self.0.push(Node { id: id as u32, parent, role, name: name.to_owned(), area: within(area), ..Node::default() });
        self.0.len() as u32 - 1
    }

    pub(super) fn set(&mut self, on: bool, bits: u32) {
        if let Some(n) = self.0.last_mut().filter(|_| on) {
            n.states |= bits;
        }
    }

    pub(super) fn say(&mut self, value: &str) {
        if let Some(n) = self.0.last_mut() {
            n.value = value.chars().take(LETTERS).collect();
        }
    }

    fn field(&mut self, edit: &crate::urlbar::LineEdit) {
        self.say(edit.text());
        if let Some(n) = self.0.last_mut().filter(|n| n.value == edit.text()) {
            n.states |= state::TEXT;
            n.selection = Some(edit.access_selection());
        }
    }

    fn button(&mut self, parent: u32, id: u64, name: &str, area: Rect, usable: bool) {
        self.add(parent, id, Role::Button, name, area);
        self.set(true, if usable { state::PRESSABLE } else { state::DISABLED });
    }
}

impl Browser {
    /// Somebody reads the window, or nobody does any more.
    pub fn read_aloud(&mut self, on: bool) {
        if self.access.on == on {
            return;
        }
        let told = self.access.told;
        // It is looked at with the next update, which is at once.
        self.access = State { on, serial: self.access.serial, next: on.then(Instant::now), due: on, ..State::default() };
        if let Some(s) = self.tabs.iter().filter_map(|t| t.shown.as_ref()).find(|s| !on && Some(s.page.id) == told) {
            s.page.send(Command::Access(false));
        }
        self.panes.browsers().for_each(|b| b.read_aloud(on));
    }

    pub(super) fn is_read(&self) -> bool {
        self.access.on
    }

    /// Something that is told has changed beside the page.
    pub(super) fn read_again(&mut self, now: Instant) {
        if self.access.on {
            self.access.due = true;
            self.access.next.get_or_insert(now);
        }
    }

    /// The window as it is now, if that is another reading than the last one that was taken.
    pub fn take_reading(&mut self) -> Option<Reading> {
        std::mem::take(&mut self.access.is_new).then(|| self.access.last.clone()).flatten()
    }

    /// The last reading.
    pub fn reading(&self) -> Option<&Reading> {
        self.access.last.as_ref()
    }

    /// Cancel any outstanding local driver reference, including queued presses.
    pub fn invalidate_agent(&mut self) {
        self.access.snapshot = None;
    }

    fn agent_page(&self) -> Result<Option<&Below>, &'static str> {
        if self.is_private() {
            return Err("agent-snapshot is unavailable in private windows");
        }
        if !self.options.local_only || self.shared.client.profile().mode() != lean_net::ProfileMode::Ephemeral {
            return Err("agent-snapshot needs --local-only and an ephemeral profile");
        }
        if !self.is_read() {
            return Err("use read-aloud on before agent-snapshot");
        }
        let Some(page) = self.reading().and_then(|r| r.page.as_ref()) else { return Ok(None) };
        if self.loading() || !self.is_page_read() || Some(page.page) != self.access.told || page.number != self.access.count {
            return Ok(None);
        }
        Ok(Some(page))
    }

    /// Capture opaque references and metadata only. Names may contain field values.
    pub fn agent_controls(&mut self) -> Result<Option<(u64, Vec<(Role, bool)>)>, &'static str> {
        self.invalidate_agent();
        let Some(page) = self.agent_page()? else { return Ok(None) };
        let (nodes, controls) = page.tree.nodes.iter()
            .filter(|n| matches!(n.role, Role::Button | Role::Link | Role::CheckBox) && n.states & state::WRITABLE == 0)
            .take(200)
            .map(|n| (Some(n.id), (n.role, n.is(state::DISABLED))))
            .unzip();
        let snapshot = Snapshot { tree: Arc::downgrade(&page.tree), nodes, valid: Arc::new(std::sync::Mutex::new(true)) };
        self.access.serial = self.access.serial.checked_add(1).ok_or("snapshot limit reached")?;
        self.access.snapshot = Some(snapshot);
        Ok(Some((self.access.serial, controls)))
    }

    /// Sample metadata is available only for the exact generated document.
    pub fn sample_snapshot(&mut self, sample: &SamplePage) -> Result<Option<serde_json::Value>, &'static str> {
        self.invalidate_agent();
        let Some(page) = self.agent_page()? else { return Ok(None) };
        if self.url() != sample.url() { return Err("unavailable"); }
        let serial = self.access.serial.checked_add(1).ok_or("snapshot limit")?;
        let mut nodes = Vec::new();
        let mut controls = Vec::new();
        for n in &page.tree.nodes {
            let Some(blocked) = sample_blocked(n) else { continue };
            let key = n.name.as_str();
            nodes.push((!blocked).then_some(n.id));
            controls.push(serde_json::json!({"key": key, "ref": format!("{serial}:{}", nodes.len()),
                "blocked": blocked, "focused": page.tree.focus == Some(n.id),
                "checked": n.role == Role::CheckBox && n.is(state::CHECKED),
                "filled": !blocked && n.role == Role::TextField && !n.value.is_empty()}));
        }
        self.access.snapshot = Some(Snapshot { tree: Arc::downgrade(&page.tree), nodes, valid: Arc::new(std::sync::Mutex::new(true)) });
        self.access.serial = serial;
        Ok(Some(serde_json::Value::Array(controls)))
    }

    /// Recheck document identity on each operation, including after a tab change.
    pub fn sample_action(&self, sample: &SamplePage, serial: u64, slot: usize, action: AgentAction)
        -> Result<std::sync::mpsc::Receiver<bool>, &'static str> {
        if self.url() != sample.url() { return Err("unavailable"); }
        self.dispatch_agent(serial, slot, action)
    }

    /// The local page rechecks the exact tree. True means accepted for dispatch,
    /// even if the click handler is still running or waiting for a dialog.
    pub fn agent_press(&self, serial: u64, slot: usize) -> Result<std::sync::mpsc::Receiver<bool>, &'static str> {
        self.dispatch_agent(serial, slot, AgentAction::Press)
    }

    fn dispatch_agent(&self, serial: u64, slot: usize, action: AgentAction) -> Result<std::sync::mpsc::Receiver<bool>, &'static str> {
        let stale = "missing or stale agent reference";
        let page = self.agent_page()?.ok_or(stale)?;
        if self.shared.page_processes {
            return Err("agent-press requires an in-process page");
        }
        let snapshot = self.access.snapshot.as_ref().filter(|s| self.access.serial == serial
            && s.tree.ptr_eq(&Arc::downgrade(&page.tree))).ok_or(stale)?;
        if !*snapshot.valid.lock().unwrap_or_else(|e| e.into_inner()) {
            return Err(stale);
        }
        let node = snapshot.nodes.get(slot.checked_sub(1).ok_or(stale)?).copied().flatten().ok_or(stale)?;
        let control = page.tree.nodes.iter().find(|n| n.id == node).ok_or(stale)?;
        if control.is(state::DISABLED) {
            return Err("disabled agent control");
        }
        let shown = self.shown().filter(|s| s.page.id == page.page).ok_or(stale)?;
        Ok(shown.page.agent_action(action, node, snapshot.tree.clone(), Arc::downgrade(&snapshot.valid)))
    }

    /// The page in front has said what is in it.
    pub(super) fn heed_tree(&mut self, page: PageId, tree: Arc<Tree>) {
        if self.access.told == Some(page) {
            self.invalidate_agent();
            self.access.count += 1;
            self.access.tree = Some((page, tree));
        }
    }

    /// When the window is to be looked at again.
    pub(super) fn reading_at(&self) -> Option<Instant> {
        self.access.next.filter(|_| self.access.due)
    }

    /// Looks whether something is different, if somebody wants to know.
    pub(super) fn tend_reading(&mut self, now: Instant) {
        if !self.access.on {
            return;
        }
        let front = self.shown().map(|s| s.page.id);
        if front != self.access.told {
            self.access.told = front;
            self.access.tree = None;
            if let Some(s) = self.shown() {
                s.page.send(Command::Access(true));
            }
        }
        if self.access.next.is_some_and(|t| now < t) {
            self.access.due = true;
            return;
        }
        (self.access.due, self.access.next) = (false, Some(now + GAP));
        let reading = self.read_window();
        if self.access.last.as_ref() != Some(&reading) {
            (self.access.last, self.access.is_new) = (Some(reading), true);
        }
    }

    /// The list in front of all else.
    fn open_list(&self) -> Option<List> {
        if self.download_origin().is_some() {
            return Some(List::Downloads);
        }
        if self.has_menu() {
            return Some(List::Menu);
        }
        if self.suggestion_rows().is_some() {
            return Some(List::Suggestions);
        }
        if self.popup_rect().is_some() {
            return Some(List::Popup);
        }
        self.password_offer().map(|_| List::Logins)
    }

    fn read_window(&self) -> Reading {
        let (w, h) = (self.size.0 as f32 / self.scale, self.size.1 as f32 / self.scale);
        let mut p = Parts::default();
        p.add(0, WINDOW, Role::Group, "Leanium", Rect::new(0.0, 0.0, w, h));
        let mut focus = match self.fullscreen() {
            Some(_) => {
                p.button(0, FULL, "Leave full screen", Rect::new(0.0, 0.0, w, self.top()), true);
                None
            }
            None => self.read_bars(&mut p, w),
        };
        let crash = self.crash_notice();
        if let Some(n) = &crash {
            let alert = p.add(0, NOTE, Role::Alert, n.title, n.area);
            if let Some(node) = p.0.last_mut() {
                node.live = Live::Assertive;
            }
            p.button(alert, TRY_AGAIN, n.label, n.button, true);
            p.set(true, state::FOCUSABLE);
        } else if let Some(note) = self.tab().filter(|t| t.waits()).map(super::Tab::note) {
            p.button(0, NOTE, note, Rect::new(0.0, self.top(), w, (h - self.top()).max(0.0)), true);
        }
        let vault = self.read_vault(&mut p);
        focus = focus.or(vault);
        if let Some(at) = self.read_dialog(&mut p) {
            focus = focus.or(Some(at));
        }
        if let Some(at) = self.open_list().and_then(|list| self.read_list(&mut p, list, w)) {
            focus = Some(at);
        }
        for card in self.cards_read() {
            let id = CARDS + card.number % 0x200 * 8;
            let group = p.add(0, id, Role::Alert, &card.name, card.area);
            for (i, (name, area)) in (1..8).zip(card.parts) {
                p.button(group, id + i, &name, area, true);
            }
        }
        let mut asides = Vec::new();
        for (which, name, area, b, place) in self.panes_read() {
            let (id, base) = match which {
                panes::Which::Popup => (POPUP, IN_POPUP),
                panes::Which::Beside => (BESIDE, IN_BESIDE),
            };
            let part = p.add(0, id, if which == panes::Which::Popup { Role::Dialog } else { Role::Complementary }, &name, area);
            if which == panes::Which::Beside {
                p.button(part, END_BESIDE, &format!("Close {name}"), self.cross_of_beside(), true);
            }
            let last = b.access.last.as_ref();
            if self.panes.keys == Some(which) && !self.in_field() && focus.is_none() {
                focus = Some(last.map(|r| r.focus).filter(|f| f & PAGE != 0).map_or(id, |f| base | f & 0xffff_ffff));
            }
            if let Some(below) = last.and_then(|r| r.page.clone()) {
                asides.push(Aside { base, part: id, below, area: [place.x as f32, place.y as f32, place.w as f32, place.h as f32] });
            }
        }
        let look = self.look();
        // What is below the list of passwords is empty.
        let page = self.shown().filter(|_| vault.is_none()).and_then(|s| {
            let (page, tree) = self.access.tree.as_ref().filter(|t| t.0 == s.page.id && !t.1.nodes.is_empty())?;
            Some(Below { page: *page, number: self.access.count, tree: tree.clone(), scroll: s.scroll.offset(), density: zoom::density(s) * look.scale, aside: (look.left, look.top) })
        });
        let in_page = page.as_ref().and_then(|b| b.tree.focus.or(b.tree.nodes.first().map(|n| n.id)));
        let focus = focus.or(crash.map(|_| TRY_AGAIN)).or(in_page.map(|id| PAGE | u64::from(id))).unwrap_or(WINDOW);
        Reading { parts: p.0, page, panes: asides, focus, scale: self.scale, top: self.toolbar_px() as f32 }
    }

    /// The tabs and the bar below them. Returns what of it has the keyboard.
    fn read_bars(&self, p: &mut Parts, w: f32) -> Option<u64> {
        let downloads = !self.downloads.is_empty();
        let row = self.tab_row();
        let right = self.right_room();
        // The address ends where the buttons begin.
        let shorter = right - if downloads { ui::BUTTON } else { 0.0 };
        let place = |zone| ui::place_of(zone, if matches!(zone, Zone::UrlBar | Zone::Star) { w - shorter } else { w }, self.ends, row, downloads);
        let strip = p.add(0, STRIP, Role::TabList, "Tabs", Rect::new(0.0, 0.0, w, ui::HEIGHT - 40.0));
        p.set(true, state::MULTIPLE);
        for (slot, (i, header)) in self.slots().enumerate().take(MOST) {
            let t = &self.tabs[i];
            if header {
                if let Some(g) = &t.group {
                    let action = match (self.store().german, g.folded) {
                        (true, true) => "Gruppe ausklappen",
                        (true, false) => "Gruppe einklappen",
                        (false, true) => "Expand group",
                        (false, false) => "Collapse group",
                    };
                    p.button(
                        strip,
                        t.number.part() + 3,
                        &format!("{action} {}", g.name),
                        place(Zone::Group(slot)),
                        true,
                    );
                }
                continue;
            }
            let (title, id) = (t.title(), t.number.part());
            let title = if title.is_empty() { "New Tab" } else { title.as_str() };
            let says = format!("{title}{}{}", if t.pinned { ", pinned" } else { "" }, match t.sound {
                ui::Sound::None => "",
                ui::Sound::On => ", plays sound",
                ui::Sound::Muted => ", muted",
                ui::Sound::Camera => ", uses the camera",
                ui::Sound::Microphone => ", uses the microphone",
                ui::Sound::Both => ", uses the camera and the microphone",
                ui::Sound::Screen => ", sees the screen",
            });
            p.add(strip, id, Role::Tab, &says, place(Zone::Tab(slot)));
            p.set(true, state::PRESSABLE | state::SELECTABLE);
            p.set(
                i == self.active || self.row.selected.contains(&t.number),
                state::SELECTED,
            );
            p.button(
                strip,
                id + 1,
                &format!("Close {title}"),
                place(Zone::CloseTab(slot)),
                true,
            );
            if t.sound != ui::Sound::None {
                let is_on = super::capture::is_capture(t.sound);
                let what = if is_on {
                    "Turn off camera, microphone and sharing of"
                } else if t.muted {
                    if self.german() {
                        "Stummschaltung aufheben"
                    } else {
                        "Unmute site"
                    }
                } else if self.german() {
                    "Website stummschalten"
                } else {
                    "Mute site"
                };
                p.button(strip, id + 2, &format!("{what} {title}"), place(Zone::Sound(slot)), true);
            }
        }
        p.button(
            strip,
            SEARCH_TABS,
            if self.store().german {
                "Tabs durchsuchen"
            } else {
                "Search tabs"
            },
            place(Zone::SearchTabs),
            true,
        );
        p.button(strip, NEW_TAB, "New Tab", place(Zone::NewTab), true);
        let history = self.tab().map(|t| (t.history.position(), &t.history));
        let can = |d| history.is_some_and(|(at, h)| h.offset(at, d).is_some());
        let bar = p.add(0, BAR, Role::ToolBar, "", Rect::new(0.0, ui::HEIGHT - 40.0, w, 40.0));
        p.button(bar, BACK, "Back", place(Zone::Back), can(-1));
        p.button(bar, FORWARD, "Forward", place(Zone::Forward), can(1));
        p.button(bar, RELOAD, if self.loading() { "Stop" } else { "Reload" }, place(Zone::Reload), true);
        p.button(bar, SITE, if self.home_store().german { "Website-Berechtigungen" } else { "Site permissions" }, place(Zone::Site), true);
        let de = self.german();
        let field = place(Zone::UrlBar);
        let width = w - right;
        let mut focus = None;
        match &self.find {
            Some(f) => {
                p.add(bar, ADDRESS, Role::SearchField, if de { "Auf Seite suchen" } else { "Find in page" }, field);
                p.set(true, state::FOCUSABLE | state::PRESSABLE | state::WRITABLE);
                p.field(&f.edit);
                focus = f.focused.then_some(ADDRESS);
                p.add(bar, STANDING, Role::Status, "", field);
                p.0.last_mut().into_iter().for_each(|n| n.live = Live::Polite);
                let says = ui::standing(&ui::FindState { edit: &f.edit, focused: f.focused, found: f.found });
                p.say(&says);
                p.button(
                    bar,
                    END_FIND,
                    if de { "Suche beenden" } else { "End search" },
                    Rect::new(field.right() - 28.0, field.y, 28.0, field.height),
                    true,
                );
            }
            None => {
                p.add(bar, ADDRESS, Role::TextField, if de { "Adresse und Suche" } else { "Address and search" }, field);
                p.set(true, state::FOCUSABLE | state::PRESSABLE | state::WRITABLE);
                p.field(&self.edit);
                focus = focus.or(self.focused.then_some(ADDRESS));
                if let Some(says) = self.refusals_aloud().filter(|_| self.bar_question().is_none()) {
                    let wide = ui::REFUSALS.min(field.width);
                    p.button(bar, REFUSALS, &says, Rect::new(field.right() - self.star_room() - wide, field.y, wide, field.height), true);
                }
                if let Some(kept) = self.star().filter(|_| self.star_room() > 0.0) {
                    p.button(bar, STAR, if kept { "Edit bookmark" } else { "Bookmark this page" }, place(Zone::Star), true);
                }
            }
        }
        if let Some(asks) = self.question_state() {
            let from = ui::question_x(width).min(field.right());
            let area = Rect::new(from, field.y, field.right() - from, field.height);
            let answer = |from: f32, to: f32| Rect::new(from, field.y + 4.0, to - from, 22.0);
            match asks {
                ui::Asks::Password(q) => {
                    let what = if q.update { "Update" } else { "Save" };
                    let group = p.add(bar, QUESTION, Role::Alert, &format!("{what} the password of {} for {}?", q.name, q.origin), area);
                    for (i, (_, label, from, to)) in ui::answers(width, q.update).into_iter().enumerate() {
                        p.button(group, ANSWERS + i as u64, label, answer(from, to), true);
                    }
                }
                ui::Asks::Address(text, german) => {
                    let group = p.add(bar, QUESTION, Role::Alert, &text, area);
                    let labels = ui::address_labels(german);
                    for (i, (yes, _, from, to)) in ui::wish_answers(width).into_iter().enumerate() {
                        p.button(group, ANSWERS + i as u64, if yes { labels.0 } else { labels.1 }, answer(from, to), !yes || ui::address_room(width) >= 100.0);
                    }
                }
                ui::Asks::Permission(q) => {
                    let group = p.add(bar, QUESTION, Role::Alert, &format!("{}{}", q.origin, q.wants), area);
                    for (i, (_, label, from, to)) in q.answers(width).into_iter().enumerate() {
                        p.button(group, ANSWERS + i as u64, label, answer(from, to), true);
                    }
                }
            }
        }
        for (i, (name, area, opens, is_open)) in self.buttons_read().into_iter().enumerate() {
            p.button(bar, EXTENSION + i as u64, &name, area, true);
            p.set(opens, state::EXPANDABLE);
            p.set(opens && is_open, state::EXPANDED);
        }
        if self.staged.visible {
            p.button(bar, MEDIA, if self.german() { "Mediensteuerung" } else { "Media controls" }, place(Zone::Media), true);
            p.set(true, state::EXPANDABLE);
        }
        if downloads {
            p.button(bar, DOWNLOADS, "Downloads", place(Zone::Downloads), true);
            p.set(true, state::EXPANDABLE);
            p.set(self.listing, state::EXPANDED);
        }
        if self.marks.on {
            let bar = p.add(0, MARKS, Role::ToolBar, "Bookmarks", Rect::new(0.0, ui::HEIGHT, w, ui::MARKS));
            for (i, m) in self.marks.shown.iter().enumerate() {
                let more = m.zone == Zone::MoreMarks;
                let (id, name) = if more { (MORE_MARKS, "More bookmarks") } else { (MARK + i as u64, m.label.as_str()) };
                p.button(bar, id, name, m.area, true);
            }
        }
        focus
    }

    /// What a script asks. Returns what of it has the keyboard.
    fn read_dialog(&self, p: &mut Parts) -> Option<u64> {
        let d = self.dialog_parts()?;
        let dialog = p.add(0, DIALOG, Role::AlertDialog, &format!("{} says", d.origin), d.all);
        p.set(true, state::MODAL);
        p.add(dialog, MESSAGE, Role::Text, d.message, d.all);
        if let Some((area, _)) = d.field {
            p.add(dialog, FIELD, Role::TextField, "Answer", area);
            p.set(true, state::FOCUSABLE | state::WRITABLE);
            p.field(&self.asked()?.edit);
        }
        if let Some((area, on)) = d.stop {
            p.add(dialog, STOP, Role::CheckBox, "Stop this page from opening dialogs", area);
            p.set(true, state::CHECKABLE | state::PRESSABLE);
            p.set(on, state::CHECKED);
        }
        if let Some(area) = d.cancel {
            p.button(dialog, CANCEL, "Cancel", area, true);
        }
        p.button(dialog, OK, "OK", d.ok, true);
        Some(if d.field.is_some() { FIELD } else { OK })
    }

    /// Where a list is, its entries with whether each can be chosen, the marked one, and the
    /// first in sight.
    #[allow(clippy::type_complexity)]
    fn list_rows(&self, list: List, w: f32) -> Option<(Rect, Vec<(String, bool)>, Option<usize>, usize)> {
        Some(match list {
            List::Menu => {
                let (area, marked) = self.menu_place()?;
                (area, self.menu()?, marked, self.menu_first())
            }
            List::Popup => {
                let s = self.shown()?;
                let options = s.live.popup.as_ref()?.options.iter().take(MOST).cloned().collect();
                (self.popup_rect()?.0, options, Some(s.live.marked.0), s.live.marked.1)
            }
            List::Suggestions => {
                let (rows, marked) = self.suggestion_rows()?;
                let height = rows.len() as f32 * ui::ROW;
                (Rect::new(ui::URL_X, self.top(), (w - self.right_room() - 8.0 - ui::URL_X).max(0.0), height), rows.into_iter().map(|r| (r, true)).collect(), marked, 0)
            }
            List::Logins => {
                let (names, place) = self.password_offer()?;
                let (top, marked) = self.offer_marked();
                // Its first line only says what this is.
                let area = Rect::new(place.x, place.y + ui::ROW, place.width, (place.height - ui::ROW).max(0.0));
                (area, names.into_iter().take(MOST).map(|n| (n.to_owned(), true)).collect(), marked, top)
            }
            List::Downloads => return None,
        })
    }

    /// Returns what of the list is marked, if the keyboard is there.
    fn read_list(&self, p: &mut Parts, list: List, w: f32) -> Option<u64> {
        if list == List::Downloads {
            self.read_downloads(p);
            return None;
        }
        let (area, rows, marked, top) = self.list_rows(list, w)?;
        let (role, entry, name) = match list {
            List::Menu => (Role::Menu, Role::MenuItem, "Context menu"),
            List::Popup => (Role::ListBox, Role::Option, "Options"),
            List::Suggestions => (Role::ListBox, Role::Option, "Suggestions"),
            List::Logins if self.shown().is_some_and(|s| s.live.address_field.is_some()) => {
                (Role::ListBox, Role::Option, if self.home_store().german { "Adressen" } else { "Addresses" })
            }
            _ => (Role::ListBox, Role::Option, "Saved passwords"),
        };
        let group = p.add(0, LIST, role, name, area);
        for (i, (label, usable)) in rows.iter().enumerate() {
            let y = area.y + (i as f32 - top as f32) * ui::ROW;
            p.add(group, ROWS + i as u64, entry, label, Rect::new(area.x, y, area.width, ui::ROW));
            // What is out of sight cannot be clicked; the entries of a page's list are chosen
            // in another way.
            let seen = list == List::Popup || i >= top && y + ui::ROW <= area.y + area.height + 1.0;
            p.set(*usable && seen, state::PRESSABLE);
            p.set(!*usable, state::DISABLED);
            p.set(entry == Role::Option, state::SELECTABLE);
            p.set(entry == Role::Option && marked == Some(i), state::SELECTED);
        }
        let marked = marked.filter(|m| *m < rows.len()).map(|m| ROWS + m as u64);
        // The keyboard stays in the field that such a list is for, until it has come to an entry.
        marked.or((list == List::Menu).then_some(LIST))
    }

    fn read_downloads(&self, p: &mut Parts) {
        let Some((x, y)) = self.list_at() else { return };
        let german = self.home_store().german;
        let (_, rows) = self.downloads.panel();
        let (width, height) = self.download_size(rows.len());
        let list = p.add(0, LIST, Role::List, "Downloads", Rect::new(x, y, width, height));
        let seen = rows.len().min(ui::LISTED);
        for (i, r) in rows.iter().enumerate().take(seen) {
            let area = Rect::new(x, y + i as f32 * ui::LIST_ROW, width, ui::LIST_ROW);
            let row = p.add(
                list,
                ROWS + i as u64,
                Role::ListItem,
                &format!("{}, {}", r.name, r.status(german)),
                area,
            );
            for (k, act) in r.acts.iter().enumerate().take(8) {
                let b = ui::act_rect(i, k, &r.acts, width);
                let area = Rect::new(x + b.x, y + b.y, b.width, b.height);
                p.button(
                    row,
                    ACTS + 8 * i as u64 + k as u64,
                    &format!("{} {}", act.localized(german), r.name),
                    area,
                    true,
                );
            }
        }
        p.button(
            list,
            FOLDER,
            if german {
                "Ordner öffnen"
            } else {
                "Open folder"
            },
            Rect::new(x, y + seen as f32 * ui::LIST_ROW, 120.0, 32.0),
            true,
        );
    }

    /// Somebody who reads the window does something with a part of it. Returns false if that
    /// has closed the last tab.
    pub fn reader_wants(&mut self, id: u64, touch: Touch, now: Instant) -> bool {
        if !self.access.on {
            return true;
        }
        self.access.due = true;
        self.access.next.get_or_insert(now);
        if let Some((which, id)) = in_pane(id) {
            if let Some(b) = self.read_pane(which, touch != Touch::Show) {
                b.reader_wants(id, touch, now);
            }
            return true;
        }
        if let Some(number) = id.checked_sub(PAGE).and_then(|n| u32::try_from(n).ok()) {
            self.touch_page(number, touch, now);
            return true;
        }
        if id == TRY_AGAIN && touch == Touch::Focus && self.crash_notice().is_some() {
            self.focus_reload();
            return true;
        }
        if let Touch::Select(anchor, caret) = touch {
            if id == FIELD {
                if let Some(a) = self.asked_mut().filter(|a| a.takes_text()) {
                    a.edit.access_select(anchor, caret);
                    self.dirty = true;
                }
            } else if id == ADDRESS && self.asked().is_none() && self.fullscreen().is_none() {
                if let Some(f) = &mut self.find {
                    f.focused = true;
                    f.edit.access_select(anchor, caret);
                } else {
                    if !self.focused {
                        self.focus_address();
                    }
                    self.edit.access_select(anchor, caret);
                }
                self.toolbar_dirty = true;
            }
            return true;
        }
        if touch != Touch::Press && !(touch == Touch::Focus && id == ADDRESS) {
            return true;
        }
        // Of the window as it is now, not as it was told.
        let mut parts = self.read_window().parts;
        let Some(at) = parts.iter().position(|n| u64::from(n.id) == id && n.is(state::PRESSABLE)) else { return true };
        let area = parts.swap_remove(at).area;
        if id >= vault::NUMBERS {
            self.close_menu();
            self.press_vault_part(id, now);
            return true;
        }
        if (TABS..PAGE).contains(&id) {
            let part = (id - TABS) % 4;
            let Some(tab) = self.tabs.iter().position(|t| t.number.part() == id - part) else { return true };
            self.close_menu();
            if std::mem::take(&mut self.focused) {
                self.sync_address();
            }
            match part {
                3 => {
                    self.fold_group(tab, now);
                    return true;
                }
                1 => return self.close_tab(tab, now),
                2 if super::capture::is_capture(self.tabs[tab].sound) => {
                    self.end_capture(tab, now);
                    return true;
                }
                2 => {
                    self.press_sound(tab, now);
                    return true;
                }
                _ => {}
            }
            self.select_tab(tab, now);
            return true;
        }
        if id >= ROWS && self.open_list() == Some(List::Popup) {
            self.choose(Some((id - ROWS) as usize));
            return true;
        }
        if id == ADDRESS && self.find.is_none() {
            if !self.focused {
                self.close_menu();
                self.focus_address();
            }
            return true;
        }
        if id == REFUSALS {
            // Also where there is no room for the count, or the address is being edited.
            self.close_menu();
            self.switch_blocker(now);
            return true;
        }
        let before = std::mem::replace(&mut self.pointer, (area[0] + area[2] / 2.0, area[1] + area[3] / 2.0));
        let open = self.pointer_pressed(Mods::default(), now);
        self.pointer_released(false, now);
        self.pointer = before;
        open
    }

    /// Somebody who reads the window writes this into a field in place of what is there, or
    /// gives a slider this value.
    pub fn reader_enters(&mut self, id: u64, text: &str, now: Instant) {
        if !self.access.on || text.len() > MOST_ENTERED {
            return;
        }
        self.access.due = true;
        self.access.next.get_or_insert(now);
        if let Some((which, id)) = in_pane(id) {
            if let Some(b) = self.read_pane(which, true) {
                b.reader_enters(id, text, now);
            }
            return;
        }
        if let Some(number) = id.checked_sub(PAGE).and_then(|n| u32::try_from(n).ok()) {
            if self.is_page_read() {
                self.leave_bars();
                self.touch(now);
                if let Some(s) = self.shown_mut() {
                    s.acting = s.page.send(Command::Enter(number, text.to_owned()));
                }
            }
            return;
        }
        match id {
            FIELD => self.enter_in_dialog(text),
            // They are not seen there.
            ADDRESS if self.fullscreen().is_some() => {}
            ADDRESS if self.find.is_some() => {
                if let Some(f) = &mut self.find {
                    f.edit.select_all();
                    f.edit.insert(text);
                    self.toolbar_dirty = true;
                    self.look_for();
                }
            }
            ADDRESS => {
                self.close_menu();
                self.focus_address();
                self.edit.insert(text);
                self.suggest();
            }
            _ => {}
        }
    }

    /// Whether the page that was read out is the one that is seen, with nothing above it.
    fn is_page_read(&self) -> bool {
        let front = self.shown().map(|s| s.page.id);
        front.is_some() && front == self.access.told && self.asked().is_none() && !self.is_covered()
    }

    /// The keyboard is no longer in what belongs to the window.
    pub(super) fn leave_bars(&mut self) {
        self.close_menu();
        self.choose(None);
        if let Some(f) = &mut self.find {
            self.toolbar_dirty |= std::mem::take(&mut f.focused);
        }
        if std::mem::take(&mut self.focused) {
            self.sync_address();
        }
    }

    fn touch_page(&mut self, number: u32, touch: Touch, now: Instant) {
        if !self.is_page_read() {
            return;
        }
        if touch != Touch::Show {
            self.leave_bars();
        }
        let presses = matches!(touch, Touch::Press | Touch::More | Touch::Less);
        if presses {
            self.touch(now);
        } else {
            self.act(now);
        }
        if let Some(s) = self.shown_mut() {
            let sent = s.page.send(Command::Touch(number, touch));
            if presses {
                s.acting = sent;
            }
        }
    }
}

impl Reading {
    /// The number, what it is, what it is called and what is in it, of all parts: first
    /// those of the window.
    pub fn all(&self) -> impl Iterator<Item = (u64, &Node)> {
        let page = self.page.iter().flat_map(|b| &b.tree.nodes).map(|n| (PAGE | u64::from(n.id), n));
        let panes = self.panes.iter().flat_map(|p| p.below.tree.nodes.iter().map(|n| (p.base | u64::from(n.id), n)));
        self.parts.iter().map(|n| (u64::from(n.id), n)).chain(page).chain(panes)
    }

    /// The first part with this role, as [`Role`] has its name, and a name or value that
    /// contains `text`.
    pub fn find(&self, role: &str, text: &str) -> Option<(u64, &Node)> {
        let fits = |n: &Node| (role == "*" || format!("{:?}", n.role).eq_ignore_ascii_case(role)) && (n.name.contains(text) || n.value.contains(text));
        self.all().find(|(_, n)| fits(n))
    }

    /// The one with the keyboard.
    pub fn focused(&self) -> Option<(u64, &Node)> {
        self.all().find(|(id, _)| *id == self.focus)
    }
}

/// How `accesskit` has it.
#[cfg(target_os = "macos")]
mod for_system {
    use lean_ipc::access::{self, state, Role as Own, Touch};
    use lean_sys::accesskit::{
        Action, ActionData, ActionRequest, Live, Node, NodeId, Rect, Role, Toggled, TreeId, TreeInfo, TreeUpdate,
    };

    use super::{Reading, PAGE, WINDOW};

    fn role(own: Own) -> Role {
        match own {
            Own::Definition => Role::Definition,
            Own::Group | Own::Superscript | Own::Subscript => Role::Group,
            Own::Text => Role::Label,
            Own::Page => Role::RootWebArea,
            Own::Heading => Role::Heading,
            Own::Link => Role::Link,
            Own::Button => Role::Button,
            Own::CheckBox => Role::CheckBox,
            Own::Switch => Role::Switch,
            Own::Radio => Role::RadioButton,
            Own::RadioGroup => Role::RadioGroup,
            Own::TextField => Role::TextInput,
            Own::PasswordField => Role::PasswordInput,
            Own::SearchField => Role::SearchInput,
            Own::TextArea => Role::MultilineTextInput,
            Own::SpinButton => Role::SpinButton,
            Own::Slider => Role::Slider,
            Own::ComboBox => Role::ComboBox,
            Own::EditableComboBox => Role::EditableComboBox,
            Own::ListBox => Role::ListBox,
            Own::Option => Role::ListBoxOption,
            Own::List => Role::List,
            Own::ListItem => Role::ListItem,
            Own::DescriptionList => Role::DescriptionList,
            Own::Term => Role::Term,
            Own::Table => Role::Table,
            Own::Grid => Role::Grid,
            Own::Row => Role::Row,
            Own::Cell => Role::Cell,
            Own::ColumnHeader => Role::ColumnHeader,
            Own::RowHeader => Role::RowHeader,
            Own::Caption => Role::Caption,
            Own::Image => Role::Image,
            Own::Figure => Role::Figure,
            Own::Canvas => Role::Canvas,
            Own::Main => Role::Main,
            Own::Navigation => Role::Navigation,
            Own::Banner => Role::Banner,
            Own::ContentInfo => Role::ContentInfo,
            Own::Complementary => Role::Complementary,
            Own::Region => Role::Region,
            Own::Search => Role::Search,
            Own::Form => Role::Form,
            Own::Article => Role::Article,
            Own::Paragraph => Role::Paragraph,
            Own::Quote => Role::Blockquote,
            Own::Code => Role::Code,
            Own::Math => Role::Math,
            Own::Dialog => Role::Dialog,
            Own::AlertDialog => Role::AlertDialog,
            Own::Alert => Role::Alert,
            Own::Status => Role::Status,
            Own::Log => Role::Log,
            Own::Timer => Role::Timer,
            Own::Note => Role::Note,
            Own::Tooltip => Role::Tooltip,
            Own::Menu => Role::Menu,
            Own::MenuBar => Role::MenuBar,
            Own::MenuItem => Role::MenuItem,
            Own::MenuItemCheckBox => Role::MenuItemCheckBox,
            Own::MenuItemRadio => Role::MenuItemRadio,
            Own::TabList => Role::TabList,
            Own::Tab => Role::Tab,
            Own::TabPanel => Role::TabPanel,
            Own::ToolBar => Role::Toolbar,
            Own::Tree => Role::Tree,
            Own::TreeItem => Role::TreeItem,
            Own::Progress => Role::ProgressIndicator,
            Own::Meter => Role::Meter,
            Own::ScrollBar => Role::ScrollBar,
            Own::Separator => Role::Splitter,
            Own::Disclosure => Role::DisclosureTriangle,
            Own::Video => Role::Video,
            Own::Audio => Role::Audio,
            Own::Frame => Role::Iframe,
            Own::Document => Role::Document,
            Own::Application => Role::Application,
            Own::Feed => Role::Feed,
            Own::TreeGrid => Role::TreeGrid,
            Own::GridCell => Role::GridCell,
            Own::RowGroup => Role::RowGroup,
            Own::Marquee => Role::Marquee,
            Own::Emphasis => Role::Emphasis,
            Own::Strong => Role::Strong,
            Own::Insertion => Role::ContentInsertion,
            Own::Deletion => Role::ContentDeletion,
            Own::Mark => Role::Mark,
            Own::Time => Role::Time,
            Own::Comment => Role::Comment,
            Own::Suggestion => Role::Suggestion,

        }
    }

    /// `area` in device pixels of the window.
    fn node(own: &access::Node, area: [f32; 4], children: Vec<NodeId>) -> Node {
        let mut n = Node::new(role(own.role));
        let is = |bits| own.is(bits);
        // Text is what is in it, not what it is called.
        if own.role == Own::Text {
            n.set_value(own.name.as_str());
        } else if !own.name.is_empty() {
            n.set_label(own.name.as_str());
        }
        if own.role == Own::Status && own.name.is_empty() && children.is_empty() {
            n.set_label(own.value.as_str());
        } else if !own.value.is_empty() {
            n.set_value(own.value.as_str());
        }
        if !own.hint.is_empty() {
            n.set_description(own.hint.as_str());
        }
        if !children.is_empty() {
            n.set_children(children);
        }
        let [x, y, w, h] = area.map(f64::from);
        n.set_bounds(Rect { x0: x, y0: y, x1: x + w.max(0.0), y1: y + h.max(0.0) });
        if let Some([now, least, most]) = own.range {
            n.set_numeric_value(f64::from(now));
            n.set_min_numeric_value(f64::from(least));
            n.set_max_numeric_value(f64::from(most));
        }
        if own.level > 0 {
            // It begins with 0 there.
            n.set_level(usize::from(own.level) - 1);
        }
        match own.live {
            access::Live::Off => {}
            access::Live::Polite => n.set_live(Live::Polite),
            access::Live::Assertive => n.set_live(Live::Assertive),
        }
        if is(state::CHECKABLE) {
            n.set_toggled(if is(state::MIXED) { Toggled::Mixed } else { is(state::CHECKED).into() });
        }
        if is(state::SELECTABLE) {
            n.set_selected(is(state::SELECTED));
        }
        if is(state::EXPANDABLE) {
            n.set_expanded(is(state::EXPANDED));
        }
        super::attributes::apply(&mut n, own);
        if is(state::SILENT) || is(state::BUSY) {
            n.set_live(Live::Off);
        }
        let flags: [(u32, fn(&mut Node)); 6] = [
            (state::DISABLED, Node::set_disabled),
            (state::REQUIRED, Node::set_required),
            (state::READ_ONLY, Node::set_read_only),
            (state::MODAL, Node::set_modal),
            (state::BUSY, Node::set_busy),
            (state::MULTIPLE, Node::set_multiselectable),
        ];
        for (bits, set) in flags {
            if is(bits) {
                set(&mut n);
            }
        }
        if is(state::PRESSABLE) {
            n.add_action(Action::Click);
        }
        if is(state::FOCUSABLE) {
            n.add_action(Action::Focus);
        }
        if is(state::WRITABLE) {
            n.add_action(Action::SetValue);
        }
        if is(state::ADJUSTABLE) {
            n.add_action(Action::Increment);
            n.add_action(Action::Decrement);
        }
        n.add_action(Action::ScrollIntoView);
        n
    }

    /// The numbers of what is in each node of a list like that of [`access::Tree`].
    fn children(nodes: &[access::Node], base: u64) -> Vec<Vec<NodeId>> {
        let mut all = vec![Vec::new(); nodes.len()];
        for (i, n) in nodes.iter().enumerate().skip(1) {
            if let Some(list) = all.get_mut(n.parent as usize).filter(|_| (n.parent as usize) < i) {
                list.push(NodeId(base | u64::from(n.id)));
            }
        }
        all
    }

    /// What is in a page, whose numbers begin with `base`, at `at` in the window (device px).
    fn page_nodes(out: &mut Vec<(NodeId, Node)>, b: &super::Below, base: u64, at: [f32; 4]) {
        let nodes = &b.tree.nodes;
        let labels = super::attributes::atomic(nodes);
        let ids: std::collections::HashSet<_> = nodes.iter().map(|n| n.id).collect();
        for (i, (own, list)) in nodes.iter().zip(children(nodes, base)).enumerate() {
            let (dx, dy) = if own.is(state::FIXED) { (0.0, 0.0) } else { b.scroll };
            let (dx, dy) = (dx + b.aside.0, dy + b.aside.1);
            let [x, y, w, h] = own.area;
            // The page itself is where it is seen.
            let area = if i == 0 { at } else { [(x - dx) * b.density + at[0], (y - dy) * b.density + at[1], w * b.density, h * b.density] };
            let mut item = node(own, area, list);
            super::attributes::relations(&mut item, own, base, &ids);
            if let Some(label) = &labels[i] {
                if !label.is_empty() {
                    item.set_label(label.as_str());
                }
            } else if i > 0 && labels.get(own.parent as usize).is_some_and(Option::is_some) && own.live == access::Live::Off {
                item.set_live(Live::Off);
            }
            super::runs::append(out, base | u64::from(own.id), own, item, b.density);
        }
    }

    impl Reading {
        /// All of it for the system.
        pub fn update(&self) -> TreeUpdate {
            let mut out: Vec<(NodeId, Node)> = Vec::new();
            let mut lists = children(&self.parts, 0);
            if let (Some(root), Some(list)) = (self.page.as_ref().and_then(|b| b.tree.nodes.first()), lists.first_mut()) {
                list.push(NodeId(PAGE | u64::from(root.id)));
            }
            for p in &self.panes {
                let list = self.parts.iter().position(|n| u64::from(n.id) == p.part).and_then(|i| lists.get_mut(i));
                if let Some((root, list)) = p.below.tree.nodes.first().zip(list) {
                    list.push(NodeId(p.base | u64::from(root.id)));
                }
            }
            for (i, (own, list)) in self.parts.iter().zip(lists).enumerate() {
                let mut n = node(own, own.area.map(|v| v * self.scale), list);
                if i == 0 {
                    n.set_role(Role::Window);
                }
                super::runs::append(&mut out, u64::from(own.id), own, n, self.scale);
            }
            if let Some(b) = &self.page {
                // It has what is below the bars.
                let [_, _, w, h] = self.parts.first().map(|window| window.area).unwrap_or_default();
                page_nodes(&mut out, b, PAGE, [0.0, self.top, w * self.scale, (h * self.scale - self.top).max(0.0)]);
            }
            for p in &self.panes {
                page_nodes(&mut out, &p.below, p.base, p.area);
            }
            // It has to be one of them, and each has to be there once: `accesskit` ends the
            // program otherwise. Trees of pages are checked for that where they arrive.
            let focus = if out.iter().any(|n| n.0 .0 == self.focus) { self.focus } else { WINDOW };
            TreeUpdate { nodes: out, tree: Some(TreeInfo::new(NodeId(WINDOW))), tree_id: TreeId::ROOT, focus: NodeId(focus) }
        }
    }

    /// What somebody wants with a part.
    #[derive(Clone, Debug, PartialEq)]
    pub enum ReaderWish {
        /// See [`Browser::reader_wants`](super::Browser::reader_wants).
        Touch(Touch),
        /// See [`Browser::reader_enters`](super::Browser::reader_enters).
        Enter(String),
    }

    /// What of a part somebody wants, if it is something that the window knows.
    pub fn wanted(request: &ActionRequest) -> Option<(u64, ReaderWish)> {
        let what = match (request.action, &request.data) {
            (Action::SetTextSelection, Some(ActionData::SetTextSelection(range))) => {
                ReaderWish::Touch(super::runs::select(request.target_node.0, range)?)
            }
            (Action::Click, _) => ReaderWish::Touch(Touch::Press),
            (Action::Focus, _) => ReaderWish::Touch(Touch::Focus),
            (Action::ScrollIntoView, _) => ReaderWish::Touch(Touch::Show),
            (Action::Increment, _) => ReaderWish::Touch(Touch::More),
            (Action::Decrement, _) => ReaderWish::Touch(Touch::Less),
            (Action::SetValue, Some(ActionData::Value(text))) => ReaderWish::Enter(text.to_string()),
            (Action::SetValue, Some(ActionData::NumericValue(value))) => ReaderWish::Enter(value.to_string()),
            _ => return None,
        };
        (request.target_tree == TreeId::ROOT).then_some((request.target_node.0, what))
    }
}

#[cfg(target_os = "macos")]
pub use for_system::{wanted, ReaderWish};
